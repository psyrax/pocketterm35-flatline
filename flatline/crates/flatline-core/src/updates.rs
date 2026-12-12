//! The Updates app: what `apt-get -s` says an upgrade would do, the state of the upgrade unit, and
//! whether a newer kernel waits for a restart. Spec: vault Flatline/SPEC-actualizaciones-servicios.md.

/// The simulation of exactly what flatline-helper's apt-upgrade runs (no root needed).
pub const SIMULATE_ARGS: &[&str] = &["-s", "-o", "Debug::NoLocking=1", "--with-new-pkgs", "upgrade"];
pub const UNIT: &str = "flatline-apt-upgrade.service";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    /// None for a package the upgrade installs new (a kernel, a new dependency).
    pub old: Option<String>,
    pub new: String,
}

/// The `Inst` lines of `apt-get -s`: `Inst name [old] (new origin [arch])` or `Inst name (new ...)`.
pub fn parse_simulation(text: &str) -> Vec<Package> {
    text.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("Inst ")?;
            let (name, rest) = rest.split_once(' ')?;
            let (old, rest) = match rest.strip_prefix('[') {
                Some(r) => {
                    let (o, r) = r.split_once("] ")?;
                    (Some(o.to_owned()), r)
                }
                None => (None, rest),
            };
            let new = rest.strip_prefix('(')?.split(' ').next()?.to_owned();
            Some(Package { name: name.to_owned(), old, new })
        })
        .collect()
}

/// Where the upgrade unit is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// Never ran since boot, or cleared.
    None,
    Running,
    /// Finished: exit code 0 is success.
    Finished(i32),
    /// The unit failed; the exit code, if the process got to run.
    Failed(i32),
}

/// `systemctl show UNIT -p ActiveState -p SubState -p ExecMainStatus -p Result`.
pub fn parse_run(show: &str) -> Run {
    let get = |k: &str| show.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or("").trim().to_owned();
    let code = get("ExecMainStatus").parse().unwrap_or(0);
    match (get("ActiveState").as_str(), get("SubState").as_str()) {
        ("active", "exited") => Run::Finished(code),
        ("failed", _) => Run::Failed(code),
        ("active" | "activating" | "deactivating" | "reloading", _) => Run::Running,
        _ => Run::None,
    }
}

/// Split "6.18.65+rpt-rpi-2712" into its version numbers and its flavor ("rpi-2712").
fn kernel_parts(release: &str) -> Option<(Vec<u32>, &str)> {
    let (version, flavor) = release.split_once('-')?;
    let nums = version.split(['+', '~']).next()?.split('.').map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>()?;
    Some((nums, flavor))
}

/// A module tree newer than the running kernel, of the same flavor: the upgrade brought a kernel
/// that only a restart starts.
pub fn newer_kernel(running: &str, installed: &[String]) -> Option<String> {
    let (now, flavor) = kernel_parts(running)?;
    installed
        .iter()
        .filter_map(|r| kernel_parts(r).filter(|(v, f)| *f == flavor && *v > now).map(|(v, _)| (v, r)))
        .max()
        .map(|(_, r)| r.clone())
}

pub const MOCK_SIMULATION: &str = "NOTE: This is only a simulation!
Reading package lists...
The following packages will be upgraded:
  libc-bin libc6 linux-image-rpi-2712 openssl
Inst libc6 [2.41-12+rpt1+deb13u5] (2.41-12+rpt2+deb13u6 Raspberry Pi Foundation:stable [arm64])
Conf libc6 (2.41-12+rpt2+deb13u6 Raspberry Pi Foundation:stable [arm64])
Inst libc-bin [2.41-12+rpt1+deb13u5] (2.41-12+rpt2+deb13u6 Raspberry Pi Foundation:stable [arm64])
Inst linux-image-6.18.70+rpt-rpi-2712 (1:6.18.70-1+rpt1 Raspberry Pi Foundation:stable [arm64])
Inst linux-image-rpi-2712 [1:6.18.65-1+rpt1] (1:6.18.70-1+rpt1 Raspberry Pi Foundation:stable [arm64]) []
Inst openssl [3.5.10-1~deb13u1] (3.5.10-1~deb13u1+rpt1 Raspberry Pi Foundation:stable [arm64])
4 upgraded, 1 newly installed, 0 to remove and 0 not upgraded.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_simulation() {
        let p = parse_simulation(MOCK_SIMULATION);
        assert_eq!(p.len(), 5, "Conf lines are not packages");
        assert_eq!(p[0], Package { name: "libc6".into(), old: Some("2.41-12+rpt1+deb13u5".into()), new: "2.41-12+rpt2+deb13u6".into() });
        assert_eq!(p[2], Package { name: "linux-image-6.18.70+rpt-rpi-2712".into(), old: None, new: "1:6.18.70-1+rpt1".into() });
        assert_eq!(p[3].new, "1:6.18.70-1+rpt1", "trailing [] after the parenthesis");
        assert!(parse_simulation("0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.").is_empty());
    }

    #[test]
    fn reads_the_unit_state() {
        let show = |a: &str, s: &str, c: &str| format!("ActiveState={a}\nSubState={s}\nExecMainStatus={c}\nResult=success\n");
        assert_eq!(parse_run(&show("inactive", "dead", "0")), Run::None);
        assert_eq!(parse_run(&show("active", "running", "0")), Run::Running);
        assert_eq!(parse_run(&show("active", "exited", "0")), Run::Finished(0));
        assert_eq!(parse_run(&show("active", "exited", "100")), Run::Finished(100));
        assert_eq!(parse_run(&show("failed", "failed", "100")), Run::Failed(100));
        assert_eq!(parse_run(""), Run::None);
    }

    #[test]
    fn finds_a_newer_kernel_of_the_same_flavor() {
        let installed = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let running = "6.18.65+rpt-rpi-2712";
        assert_eq!(newer_kernel(running, &installed(&["6.18.65+rpt-rpi-2712", "6.18.65+rpt-rpi-v8"])), None);
        assert_eq!(newer_kernel(running, &installed(&["6.18.65+rpt-rpi-2712", "6.18.70+rpt-rpi-v8"])), None, "other flavor");
        assert_eq!(newer_kernel(running, &installed(&["6.18.65+rpt-rpi-2712", "6.18.70+rpt-rpi-2712"])), Some("6.18.70+rpt-rpi-2712".into()));
        assert_eq!(newer_kernel(running, &installed(&["6.18.9+rpt-rpi-2712"])), None, "numeric, not text order");
        assert_eq!(newer_kernel(running, &installed(&["6.19.1+rpt-rpi-2712", "6.18.70+rpt-rpi-2712"])), Some("6.19.1+rpt-rpi-2712".into()));
        assert_eq!(newer_kernel("weird", &installed(&["6.19.1+rpt-rpi-2712"])), None);
    }
}
