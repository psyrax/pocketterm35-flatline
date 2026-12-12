//! The Disks app: block devices from lsblk (no root), and the meaning of what the helper's
//! read-only disk operations return (smartctl JSON, dd's summary, a filesystem check).
//! Spec: vault Flatline/SPEC-discos.md.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Part {
    /// Kernel name, e.g. "sda1" (what the helper takes).
    pub name: String,
    pub size: u64,
    pub fstype: String,
    pub label: String,
    pub mounts: Vec<String>,
    pub used: Option<u64>,
    pub fssize: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Disk {
    pub name: String,
    pub size: u64,
    pub model: String,
    /// "usb", "nvme", "mmc", "sata"...
    pub tran: String,
    pub removable: bool,
    pub parts: Vec<Part>,
}

/// The lsblk call the Disks app makes.
pub const LSBLK_ARGS: [&str; 4] = ["-J", "-b", "-o", "NAME,TYPE,SIZE,MODEL,VENDOR,TRAN,RM,FSTYPE,LABEL,MOUNTPOINTS,FSUSED,FSSIZE"];

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).map(|x| x.trim().to_owned()).unwrap_or_default()
}

fn n(v: &Value, k: &str) -> Option<u64> {
    let x = v.get(k)?;
    x.as_u64().or_else(|| x.as_str()?.parse().ok())
}

fn part_of(v: &Value) -> Part {
    Part {
        name: s(v, "name"),
        size: n(v, "size").unwrap_or(0),
        fstype: s(v, "fstype"),
        label: s(v, "label"),
        mounts: v.get("mountpoints").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(),
        used: n(v, "fsused"),
        fssize: n(v, "fssize"),
    }
}

/// Real disks from `lsblk` JSON: no loop, zram or ram devices. A disk formatted without a
/// partition table shows itself as its only partition.
pub fn parse_lsblk(json: &str) -> Result<Vec<Disk>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("lsblk: {e}"))?;
    let mut out = Vec::new();
    for d in v.get("blockdevices").and_then(Value::as_array).into_iter().flatten() {
        let name = s(d, "name");
        if s(d, "type") != "disk" || name.starts_with("zram") || name.starts_with("ram") {
            continue;
        }
        let model = [s(d, "vendor"), s(d, "model")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" ");
        let mut parts: Vec<Part> = d.get("children").and_then(Value::as_array).into_iter().flatten().filter(|c| s(c, "type") == "part").map(part_of).collect();
        if parts.is_empty() && !s(d, "fstype").is_empty() {
            parts.push(part_of(d));
        }
        out.push(Disk {
            name,
            size: n(d, "size").unwrap_or(0),
            model,
            tran: s(d, "tran"),
            removable: d.get("rm").and_then(Value::as_bool).unwrap_or(false),
            parts,
        });
    }
    Ok(out)
}

/// What SMART says, ready to show: key, value, and whether the value is bad.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Health {
    /// None: SMART could not be read (the reason is in `note`).
    pub passed: Option<bool>,
    pub note: String,
    pub lines: Vec<(String, String, bool)>,
}

/// ATA attributes worth showing, and whether any raw count above zero is a warning.
const ATA_ATTRS: [(u64, &str, bool); 7] = [
    (5, "Reallocated sectors", true),
    (187, "Reported uncorrectable", true),
    (188, "Command timeouts", false),
    (197, "Pending sectors", true),
    (198, "Offline uncorrectable", true),
    (199, "CRC errors (cable)", false),
    (231, "Life left (SSD)", false),
];

pub fn parse_smart(json: &str) -> Health {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return Health { note: "smartctl gave no readable answer".into(), ..Default::default() };
    };
    let mut h = Health::default();
    let messages: Vec<String> = v.pointer("/smartctl/messages").and_then(Value::as_array).into_iter().flatten().map(|m| s(m, "string")).collect();
    h.passed = v.pointer("/smart_status/passed").and_then(Value::as_bool);
    let mut add = |k: &str, val: String, bad: bool| h.lines.push((k.to_owned(), val, bad));
    let model = s(&v, "model_name");
    if !model.is_empty() {
        add("Model", model, false);
    }
    if let Some(fw) = v.get("firmware_version").and_then(Value::as_str) {
        add("Firmware", fw.to_owned(), false);
    }
    if let Some(t) = v.pointer("/temperature/current").and_then(Value::as_u64) {
        add("Temperature", format!("{t} °C"), t >= 60);
    }
    if let Some(hrs) = v.pointer("/power_on_time/hours").and_then(Value::as_u64) {
        add("Powered on", format!("{hrs} h ({:.1} years)", hrs as f64 / 8766.0), false);
    }
    if let Some(c) = v.get("power_cycle_count").and_then(Value::as_u64) {
        add("Power cycles", c.to_string(), false);
    }
    if let Some(nv) = v.get("nvme_smart_health_information_log") {
        let g = |k: &str| nv.get(k).and_then(Value::as_u64);
        if let Some(w) = g("critical_warning") {
            add("Critical warning", if w == 0 { "none".into() } else { format!("0x{w:02x}") }, w != 0);
        }
        if let Some(p) = g("percentage_used") {
            add("Life used", format!("{p} %"), p >= 90);
        }
        if let (Some(a), Some(t)) = (g("available_spare"), g("available_spare_threshold")) {
            add("Spare", format!("{a} % (threshold {t} %)"), a <= t);
        }
        if let Some(m) = g("media_errors") {
            add("Media errors", m.to_string(), m > 0);
        }
        if let Some(e) = g("num_err_log_entries") {
            add("Error log entries", e.to_string(), false);
        }
    }
    let table = v.pointer("/ata_smart_attributes/table").and_then(Value::as_array);
    for (id, label, warn) in ATA_ATTRS {
        let Some(a) = table.into_iter().flatten().find(|a| a.get("id").and_then(Value::as_u64) == Some(id)) else { continue };
        let failed = !s(a, "when_failed").is_empty();
        if id == 231 {
            if let Some(val) = a.get("value").and_then(Value::as_u64) {
                add(label, format!("{val} %"), failed || val <= 10);
            }
            continue;
        }
        let raw = a.pointer("/raw/value").and_then(Value::as_u64).unwrap_or(0);
        add(label, raw.to_string(), failed || (warn && raw > 0));
    }
    if h.passed.is_none() {
        h.note = if messages.iter().any(|m| m.contains("Unknown USB bridge") || m.contains("Unable to detect device type") || m.contains("-d ")) {
            "SMART is not available for this device or through this USB adapter".into()
        } else if let Some(m) = messages.first() {
            m.clone()
        } else {
            "SMART is not available for this device".into()
        };
    }
    h
}

/// "91.0 MB/s" from dd's last line ("268435456 bytes (268 MB, 256 MiB) copied, 2.95 s, 91.0 MB/s").
pub fn parse_dd(text: &str) -> Option<String> {
    let line = text.lines().rev().find(|l| l.contains(" copied, "))?;
    Some(line.rsplit(", ").next()?.trim().to_owned())
}

/// The helper's fs-check answer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FsCheck {
    pub clean: bool,
    pub exit: i64,
    pub tool: String,
    pub output: String,
}

pub fn parse_fs_check(json: &str) -> Result<FsCheck, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("fs-check: {e}"))?;
    Ok(FsCheck {
        clean: v.get("clean").and_then(Value::as_bool).unwrap_or(false),
        exit: v.get("exit").and_then(Value::as_i64).unwrap_or(-1),
        tool: s(&v, "tool"),
        output: s(&v, "output"),
    })
}

/// Fixed data for --mock: the SD card and a USB SSD with exFAT and NTFS partitions.
pub const MOCK_LSBLK: &str = r#"{"blockdevices":[
 {"name":"loop0","type":"loop","size":2147483648,"fstype":"swap"},
 {"name":"mmcblk0","type":"disk","size":31954305024,"model":null,"vendor":null,"tran":"mmc","rm":false,"fstype":null,"children":[
  {"name":"mmcblk0p1","type":"part","size":536870912,"fstype":"vfat","label":"bootfs","mountpoints":["/boot/firmware"],"fsused":77062656,"fssize":528592896},
  {"name":"mmcblk0p2","type":"part","size":31409045504,"fstype":"ext4","label":"rootfs","mountpoints":["/"],"fsused":6019682304,"fssize":30859448320}]},
 {"name":"sda","type":"disk","size":500107862016,"model":"SSD 870 EVO 500GB","vendor":"Samsung ","tran":"usb","rm":false,"fstype":null,"children":[
  {"name":"sda1","type":"part","size":268435456000,"fstype":"exfat","label":"FIELDKIT","mountpoints":[null],"fsused":null,"fssize":null},
  {"name":"sda2","type":"part","size":231672406016,"fstype":"ntfs","label":"Backup","mountpoints":[null],"fsused":null,"fssize":null}]},
 {"name":"zram0","type":"disk","size":2147483648,"fstype":"swap","mountpoints":["[SWAP]"]}
]}"#;

/// --mock SMART answer: an ATA SSD seen through a USB bridge, with 8 reallocated sectors.
pub const MOCK_SMART: &str = r#"{"smartctl":{"exit_status":0,"messages":[]},"model_name":"Samsung SSD 870 EVO 500GB","firmware_version":"SVT02B6Q",
 "smart_status":{"passed":true},"temperature":{"current":34},"power_on_time":{"hours":12873},"power_cycle_count":1462,
 "ata_smart_attributes":{"table":[{"id":5,"name":"Reallocated_Sector_Ct","value":99,"raw":{"value":8},"when_failed":""},
  {"id":187,"name":"Reported_Uncorrect","value":100,"raw":{"value":0},"when_failed":""},
  {"id":197,"name":"Current_Pending_Sector","value":100,"raw":{"value":0},"when_failed":""},
  {"id":199,"name":"UDMA_CRC_Error_Count","value":100,"raw":{"value":0},"when_failed":""}]}}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsblk_keeps_real_disks_and_their_partitions() {
        let d = parse_lsblk(MOCK_LSBLK).unwrap();
        assert_eq!(d.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["mmcblk0", "sda"]);
        assert_eq!(d[1].model, "Samsung SSD 870 EVO 500GB");
        assert_eq!(d[1].tran, "usb");
        assert_eq!(d[1].parts.len(), 2);
        assert_eq!(d[1].parts[1].fstype, "ntfs");
        assert!(d[1].parts[0].mounts.is_empty(), "null mount points are dropped");
        assert_eq!(d[0].parts[1].mounts, ["/"]);
        assert_eq!(d[0].parts[1].used, Some(6019682304));
    }

    #[test]
    fn a_disk_without_partition_table_is_its_own_partition() {
        let j = r#"{"blockdevices":[{"name":"sdb","type":"disk","size":"16000000000","tran":"usb","rm":true,"fstype":"vfat","label":"STICK","mountpoints":[]}]}"#;
        let d = parse_lsblk(j).unwrap();
        assert_eq!(d[0].size, 16000000000);
        assert!(d[0].removable);
        assert_eq!(d[0].parts.len(), 1);
        assert_eq!((d[0].parts[0].name.as_str(), d[0].parts[0].fstype.as_str()), ("sdb", "vfat"));
        assert!(parse_lsblk("nope").is_err());
    }

    #[test]
    fn smart_ata_flags_bad_counters() {
        let h = parse_smart(MOCK_SMART);
        assert_eq!(h.passed, Some(true));
        let get = |k: &str| h.lines.iter().find(|l| l.0 == k).cloned();
        assert_eq!(get("Reallocated sectors"), Some(("Reallocated sectors".into(), "8".into(), true)));
        assert_eq!(get("Pending sectors").map(|l| l.2), Some(false));
        assert_eq!(get("Temperature").map(|l| l.1), Some("34 °C".into()));
        assert!(get("Powered on").unwrap().1.starts_with("12873 h"));
        assert!(h.note.is_empty());
    }

    #[test]
    fn smart_nvme_and_unavailable() {
        let nvme = r#"{"smart_status":{"passed":false},"model_name":"WD Blue SN570",
          "nvme_smart_health_information_log":{"critical_warning":4,"temperature":41,"available_spare":3,"available_spare_threshold":10,"percentage_used":97,"media_errors":12,"num_err_log_entries":40},
          "temperature":{"current":41}}"#;
        let h = parse_smart(nvme);
        assert_eq!(h.passed, Some(false));
        let bad: Vec<&str> = h.lines.iter().filter(|l| l.2).map(|l| l.0.as_str()).collect();
        assert_eq!(bad, ["Critical warning", "Life used", "Spare", "Media errors"]);
        // what the SD card really answers (2026-12-12)
        let sd = r#"{"smartctl":{"messages":[{"string":"/dev/mmcblk0: Unable to detect device type","severity":"error"}],"exit_status":1}}"#;
        let h = parse_smart(sd);
        assert_eq!(h.passed, None);
        assert!(h.note.contains("not available"));
        assert_eq!(parse_smart("").passed, None);
    }

    #[test]
    fn dd_speed_and_fs_check() {
        assert_eq!(parse_dd("64+0 records in\n64+0 records out\n268435456 bytes (268 MB, 256 MiB) copied, 2.9501 s, 91.0 MB/s\n").as_deref(), Some("91.0 MB/s"));
        assert_eq!(parse_dd("dd: error reading '/dev/sdz': Input/output error"), None);
        let c = parse_fs_check(r#"{"clean":false,"exit":4,"tool":"e2fsck -fn","output":"Free blocks count wrong"}"#).unwrap();
        assert!(!c.clean);
        assert_eq!(c.exit, 4);
    }
}
