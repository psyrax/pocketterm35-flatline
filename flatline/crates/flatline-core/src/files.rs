//! The Files tile: list a folder, copy, move, rename, create and delete, and USB drives through
//! udisks2. Everything runs as the logged-in account; nothing goes through flatline-helper.
//!
//! Rules: nothing is ever overwritten (a taken name becomes "name (2).ext"), symbolic links are
//! copied and deleted as links and never followed, and a failed copy leaves no partial item behind.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::os::unix::fs::OpenOptionsExt;
use std::time::SystemTime;

/// One row of a folder listing.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Name as shown (lossy for names that are not UTF-8).
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_link: bool,
    /// File size in bytes (0 for folders).
    pub size: u64,
    /// Number of entries for a readable folder.
    pub items: Option<usize>,
    pub modified: Option<SystemTime>,
}

/// The folder's entries: folders first, then files, each by name ignoring case.
/// Hidden names (starting with '.') only with `show_hidden`.
pub fn list(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = item.path();
        let lmeta = fs::symlink_metadata(&path)?;
        let is_link = lmeta.file_type().is_symlink();
        // A link to a folder is shown as a folder (it can be opened); copy and delete still treat
        // it as a link.
        let meta = if is_link { fs::metadata(&path).unwrap_or(lmeta) } else { lmeta };
        let is_dir = meta.is_dir();
        let items = if is_dir { fs::read_dir(&path).ok().map(|r| r.count()) } else { None };
        out.push(Entry {
            name,
            is_dir,
            is_link,
            size: if is_dir { 0 } else { meta.len() },
            items,
            modified: meta.modified().ok(),
            path,
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// A name the user typed for a new or renamed item.
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.trim().is_empty() {
        return Err("the name is empty".into());
    }
    if name == "." || name == ".." {
        return Err("that name is reserved".into());
    }
    if name.contains('/') || name.contains('\0') {
        return Err("a name cannot contain /".into());
    }
    if name.len() > 255 {
        return Err("the name is too long".into());
    }
    Ok(())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `dir/name`, or the first free "stem (n).ext" if that is taken.
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !exists(&first) {
        return first;
    }
    // "photo.jpg" -> "photo (2).jpg"; ".bashrc" and "folder" get the number at the end.
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !exists(p))
        .expect("some number is free")
}

/// Items under `path`, itself included; links are not followed.
pub fn count(path: &Path) -> usize {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return 1;
    }
    1 + fs::read_dir(path).map(|r| r.filter_map(Result::ok).map(|e| count(&e.path())).sum()).unwrap_or(0)
}

/// True when `inner` is `outer` or lies inside it (after resolving both).
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    match (fs::canonicalize(inner), fs::canonicalize(outer)) {
        (Ok(i), Ok(o)) => i.starts_with(o),
        _ => false,
    }
}

fn err_at(path: &Path, e: io::Error) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    format!("{name}: {e}")
}

fn copy_tree(src: &Path, dest: &Path, done: &mut usize, progress: &mut dyn FnMut(usize)) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|e| err_at(src, e))?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = fs::read_link(src).map_err(|e| err_at(src, e))?;
        std::os::unix::fs::symlink(target, dest).map_err(|e| err_at(dest, e))?;
    } else if kind.is_dir() {
        fs::create_dir(dest).map_err(|e| err_at(dest, e))?;
        for item in fs::read_dir(src).map_err(|e| err_at(src, e))? {
            let item = item.map_err(|e| err_at(src, e))?;
            copy_tree(&item.path(), &dest.join(item.file_name()), done, progress)?;
        }
    } else if kind.is_file() {
        copy_file(src, dest, &meta)?;
    } else {
        return Err(format!("{}: not a regular file, folder or link", src.display()));
    }
    *done += 1;
    progress(*done);
    Ok(())
}

/// Copy one file into a name that must not exist yet. create_new (O_CREAT|O_EXCL) never follows
/// a link and never replaces anything that appeared at `dest` since the name was chosen.
fn copy_file(src: &Path, dest: &Path, meta: &fs::Metadata) -> Result<(), String> {
    let mut from = fs::File::open(src).map_err(|e| err_at(src, e))?;
    let mut to = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest).map_err(|e| err_at(dest, e))?;
    io::copy(&mut from, &mut to).map_err(|e| err_at(src, e))?;
    to.set_permissions(meta.permissions()).map_err(|e| err_at(dest, e))?;
    to.sync_all().map_err(|e| err_at(dest, e))
}

/// Rename without replacing an existing `to` (Linux: renameat2 RENAME_NOREPLACE). Elsewhere (the
/// desktop build used for development) it checks first, which leaves a small race.
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let f = CString::new(from.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let t = CString::new(to.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: two valid NUL-terminated paths, relative to the current directory.
        let r = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
        if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
    #[cfg(not(target_os = "linux"))]
    {
        if exists(to) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fs::rename(from, to)
    }
}

/// Retry with the next free name when the chosen one was taken in the meantime.
fn with_free_name<T>(dir: &Path, name: &str, mut f: impl FnMut(&Path) -> Result<T, (io::ErrorKind, String)>) -> Result<T, String> {
    for _ in 0..8 {
        let dest = free_name(dir, name);
        match f(&dest) {
            Err((io::ErrorKind::AlreadyExists, _)) => continue,
            other => return other.map_err(|(_, e)| e),
        }
    }
    Err(format!("{name}: no free name"))
}

fn remove_any(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Copy `src` into the folder `dest_dir` under a free name. `progress` gets the items copied so
/// far (out of `count(src)`). On failure the partial copy is removed and the source is untouched.
pub fn copy_into(src: &Path, dest_dir: &Path, progress: &mut dyn FnMut(usize)) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("nothing to copy")?.to_string_lossy().into_owned();
    if fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false) && is_within(dest_dir, src) {
        return Err("cannot paste a folder inside itself".into());
    }
    let meta = fs::symlink_metadata(src).map_err(|e| err_at(src, e))?;
    let kind = meta.file_type();
    with_free_name(dest_dir, &name, |dest| {
        // Claim the name atomically (create_dir / create_new / symlink all fail on an existing
        // name, links included), so a failure only ever removes what this copy created.
        let mut done = 0;
        let result = if kind.is_dir() {
            fs::create_dir(dest).map_err(|e| (e.kind(), err_at(dest, e)))?;
            let children = fs::read_dir(src).map_err(|e| err_at(src, e));
            children.and_then(|items| {
                for item in items {
                    let item = item.map_err(|e| err_at(src, e))?;
                    copy_tree(&item.path(), &dest.join(item.file_name()), &mut done, progress)?;
                }
                Ok(())
            })
        } else if kind.is_symlink() {
            let target = fs::read_link(src).map_err(|e| (e.kind(), err_at(src, e)))?;
            std::os::unix::fs::symlink(target, dest).map_err(|e| (e.kind(), err_at(dest, e)))?;
            Ok(())
        } else if kind.is_file() {
            let mut from = fs::File::open(src).map_err(|e| (e.kind(), err_at(src, e)))?;
            let mut to = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest).map_err(|e| (e.kind(), err_at(dest, e)))?;
            io::copy(&mut from, &mut to)
                .and_then(|_| to.set_permissions(meta.permissions()))
                .and_then(|_| to.sync_all())
                .map_err(|e| err_at(dest, e))
        } else {
            return Err((io::ErrorKind::Other, format!("{}: not a regular file, folder or link", src.display())));
        };
        match result {
            Ok(()) => {
                progress(done + 1);
                Ok(dest.to_path_buf())
            }
            Err(e) => {
                let _ = remove_any(dest);
                Err((io::ErrorKind::Other, e))
            }
        }
    })
}

/// Move `src` into `dest_dir` under a free name: a rename on the same disk, otherwise a copy
/// followed by deleting the source (only once the copy is complete).
pub fn move_into(src: &Path, dest_dir: &Path, progress: &mut dyn FnMut(usize)) -> Result<PathBuf, String> {
    if src.parent().is_some_and(|p| is_within(p, dest_dir) && is_within(dest_dir, p)) {
        return Ok(src.to_path_buf()); // already there
    }
    if fs::symlink_metadata(src).map(|m| m.is_dir()).unwrap_or(false) && is_within(dest_dir, src) {
        return Err("cannot move a folder inside itself".into());
    }
    let name = src.file_name().ok_or("nothing to move")?.to_string_lossy().into_owned();
    let renamed = with_free_name(dest_dir, &name, |dest| match rename_noreplace(src, dest) {
        Ok(()) => Ok(Some(dest.to_path_buf())),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => Ok(None),
        Err(e) => Err((e.kind(), err_at(src, e))),
    })?;
    if let Some(dest) = renamed {
        return Ok(dest);
    }
    let dest = copy_into(src, dest_dir, progress)?;
    remove_any(src).map_err(|e| format!("copied, but the original could not be deleted: {}", err_at(src, e)))?;
    Ok(dest)
}

/// Rename in place; refuses a name that is taken.
pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, String> {
    valid_name(new_name)?;
    let dest = path.with_file_name(new_name);
    if dest == path {
        return Ok(dest);
    }
    match rename_noreplace(path, &dest) {
        Ok(()) => Ok(dest),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(format!("{new_name} already exists")),
        Err(e) => Err(err_at(path, e)),
    }
}

pub fn make_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    valid_name(name)?;
    let dest = dir.join(name);
    if exists(&dest) {
        return Err(format!("{name} already exists"));
    }
    fs::create_dir(&dest).map_err(|e| err_at(&dest, e))?;
    Ok(dest)
}

/// Delete a file, link or whole folder (links are removed, never followed).
pub fn remove(path: &Path) -> Result<(), String> {
    remove_any(path).map_err(|e| err_at(path, e))
}

/// "0 B", "980 B", "1.4 KB", "23 MB", "1.2 GB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

/// A USB drive partition with a filesystem, as udisks2 sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    /// udisks2 block object path, used to mount and eject.
    pub object: String,
    pub label: String,
    pub size: u64,
    /// Filesystem type as udisks2 names it: "exfat", "ntfs", "btrfs", "vfat"...
    pub fstype: String,
    pub mount: Option<PathBuf>,
}

pub use udisks::{drives, eject, mount};

mod udisks {
    use super::Drive;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const UDISKS: &str = "org.freedesktop.UDisks2";
    const ROOT: &str = "/org/freedesktop/UDisks2";
    const BLOCK: &str = "org.freedesktop.UDisks2.Block";
    const FS: &str = "org.freedesktop.UDisks2.Filesystem";
    const DRIVE: &str = "org.freedesktop.UDisks2.Drive";

    type Props = HashMap<String, OwnedValue>;
    type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

    fn err(e: impl std::fmt::Display) -> String {
        e.to_string()
    }

    fn bus() -> Result<Connection, String> {
        Connection::system().map_err(|e| format!("cannot reach the system D-Bus: {e}"))
    }

    fn get<T: TryFrom<OwnedValue>>(p: &Props, key: &str) -> Option<T> {
        p.get(key)?.try_clone().ok()?.try_into().ok()
    }

    fn objects(bus: &Connection) -> Result<Objects, String> {
        let om = Proxy::new(bus, UDISKS, ROOT, "org.freedesktop.DBus.ObjectManager").map_err(err)?;
        om.call("GetManagedObjects", &()).map_err(|e| format!("udisks2 is not available: {e}"))
    }

    fn mount_points(p: &Props) -> Vec<PathBuf> {
        paths(get(p, "MountPoints").unwrap_or_default())
    }

    /// udisks2 mount points are NUL-terminated byte strings.
    fn paths(raw: Vec<Vec<u8>>) -> Vec<PathBuf> {
        raw.into_iter()
            .map(|mut b| {
                while b.last() == Some(&0) {
                    b.pop();
                }
                PathBuf::from(String::from_utf8_lossy(&b).into_owned())
            })
            .collect()
    }

    /// Partitions with a filesystem on USB or removable drives, by label.
    pub fn drives() -> Result<Vec<Drive>, String> {
        let bus = bus()?;
        let objs = objects(&bus)?;
        let mut out = Vec::new();
        for (path, ifaces) in &objs {
            let (Some(block), Some(fs)) = (ifaces.get(BLOCK), ifaces.get(FS)) else { continue };
            if get::<bool>(block, "HintIgnore").unwrap_or(false) || get::<bool>(block, "HintSystem").unwrap_or(true) {
                continue;
            }
            let Some(drive) = get::<OwnedObjectPath>(block, "Drive") else { continue };
            let Some(d) = objs.get(&drive).and_then(|i| i.get(DRIVE)) else { continue };
            let usb = get::<String>(d, "ConnectionBus").is_some_and(|b| b == "usb");
            if !usb && !get::<bool>(d, "Removable").unwrap_or(false) {
                continue;
            }
            let size = get::<u64>(block, "Size").unwrap_or(0);
            let label = get::<String>(block, "IdLabel").filter(|l| !l.is_empty()).unwrap_or_else(|| {
                let model = get::<String>(d, "Model").unwrap_or_default();
                if model.is_empty() { format!("USB {}", super::human_size(size)) } else { model }
            });
            let fstype = get::<String>(block, "IdType").unwrap_or_default();
            out.push(Drive { object: path.to_string(), label, size, fstype, mount: mount_points(fs).into_iter().next() });
        }
        out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()).then_with(|| a.object.cmp(&b.object)));
        Ok(out)
    }

    fn no_options() -> HashMap<&'static str, Value<'static>> {
        HashMap::new()
    }

    /// Mount (or return the existing mount point). If a normal mount fails (an NTFS volume
    /// Windows left dirty, a journaled HFS+), try once more read-only. Returns (path, read_only).
    pub fn mount(object: &str) -> Result<(PathBuf, bool), String> {
        let bus = bus()?;
        let fs = Proxy::new(&bus, UDISKS, object.to_owned(), FS).map_err(err)?;
        let points: Vec<Vec<u8>> = fs.get_property("MountPoints").map_err(err)?;
        if let Some(first) = paths(points).into_iter().next() {
            return Ok((first, false));
        }
        match fs.call::<_, _, String>("Mount", &(no_options(),)) {
            Ok(at) => Ok((PathBuf::from(at), false)),
            Err(first) => {
                let ro = HashMap::from([("options", Value::from("ro"))]);
                fs.call::<_, _, String>("Mount", &(ro,))
                    .map(|at| (PathBuf::from(at), true))
                    .map_err(|e| format!("cannot mount: {first}; read-only also failed: {e}"))
            }
        }
    }

    /// Unmount every filesystem of the drive, then power it off so it can be pulled out.
    pub fn eject(object: &str) -> Result<(), String> {
        let bus = bus()?;
        let objs = objects(&bus)?;
        let path = OwnedObjectPath::try_from(object.to_owned()).map_err(err)?;
        let drive = objs
            .get(&path)
            .and_then(|i| i.get(BLOCK))
            .and_then(|b| get::<OwnedObjectPath>(b, "Drive"))
            .ok_or("this drive is gone")?;
        for (p, ifaces) in &objs {
            let (Some(block), Some(fs)) = (ifaces.get(BLOCK), ifaces.get(FS)) else { continue };
            if get::<OwnedObjectPath>(block, "Drive").as_ref() != Some(&drive) || mount_points(fs).is_empty() {
                continue;
            }
            Proxy::new(&bus, UDISKS, p.as_str().to_owned(), FS)
                .map_err(err)?
                .call::<_, _, ()>("Unmount", &(no_options(),))
                .map_err(|e| format!("cannot unmount (is a file open?): {e}"))?;
        }
        let d = Proxy::new(&bus, UDISKS, drive.as_str().to_owned(), DRIVE).map_err(err)?;
        let can_power_off: bool = d.get_property("CanPowerOff").unwrap_or(false);
        if can_power_off {
            d.call::<_, _, ()>("PowerOff", &(no_options(),)).map_err(|e| format!("unmounted, but could not power off: {e}"))?;
        } else {
            let _ = d.call::<_, _, ()>("Eject", &(no_options(),));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("flatline-files-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn lists_folders_first_ignoring_case_and_hides_dotfiles() {
        let d = tmp("list");
        fs::write(d.join("b.txt"), "12345").unwrap();
        fs::write(d.join("A.txt"), "").unwrap();
        fs::write(d.join(".hidden"), "").unwrap();
        fs::create_dir(d.join("zeta")).unwrap();
        fs::write(d.join("zeta/x"), "").unwrap();
        fs::create_dir(d.join("Alpha")).unwrap();
        let v = list(&d, false).unwrap();
        assert_eq!(names(&v), ["Alpha", "zeta", "A.txt", "b.txt"]);
        assert_eq!(v[1].items, Some(1));
        assert_eq!(v[3].size, 5);
        assert_eq!(names(&list(&d, true).unwrap())[2], ".hidden");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn free_names_never_overwrite() {
        let d = tmp("free");
        assert_eq!(free_name(&d, "a.jpg"), d.join("a.jpg"));
        fs::write(d.join("a.jpg"), "").unwrap();
        fs::write(d.join("a (2).jpg"), "").unwrap();
        assert_eq!(free_name(&d, "a.jpg"), d.join("a (3).jpg"));
        fs::create_dir(d.join("dir")).unwrap();
        assert_eq!(free_name(&d, "dir"), d.join("dir (2)"));
        fs::write(d.join(".rc"), "").unwrap();
        assert_eq!(free_name(&d, ".rc"), d.join(".rc (2)"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn copies_nested_folders_and_links_as_links() {
        let d = tmp("copy");
        fs::create_dir_all(d.join("src/inner")).unwrap();
        fs::write(d.join("src/inner/f"), "data").unwrap();
        symlink("/etc/hostname", d.join("src/link")).unwrap();
        fs::create_dir(d.join("dest")).unwrap();
        let mut seen = 0;
        let out = copy_into(&d.join("src"), &d.join("dest"), &mut |n| seen = n).unwrap();
        assert_eq!(out, d.join("dest/src"));
        assert_eq!(fs::read_to_string(out.join("inner/f")).unwrap(), "data");
        assert!(fs::symlink_metadata(out.join("link")).unwrap().file_type().is_symlink());
        assert_eq!(seen, count(&d.join("src")));
        assert_eq!(seen, 4);
        // a second paste gets a new name
        assert_eq!(copy_into(&d.join("src"), &d.join("dest"), &mut |_| {}).unwrap(), d.join("dest/src (2)"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refuses_a_folder_inside_itself() {
        let d = tmp("self");
        fs::create_dir_all(d.join("a/b")).unwrap();
        assert!(copy_into(&d.join("a"), &d.join("a/b"), &mut |_| {}).is_err());
        assert!(copy_into(&d.join("a"), &d.join("a"), &mut |_| {}).is_err());
        assert!(move_into(&d.join("a"), &d.join("a/b"), &mut |_| {}).is_err());
        assert!(d.join("a/b").is_dir());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let d = tmp("fail");
        fs::create_dir_all(d.join("src")).unwrap();
        fs::write(d.join("src/ok"), "x").unwrap();
        // a FIFO is neither file, folder nor link: the copy stops there
        let fifo = d.join("src/zz-fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        fs::create_dir(d.join("dest")).unwrap();
        assert!(copy_into(&d.join("src"), &d.join("dest"), &mut |_| {}).is_err());
        assert_eq!(fs::read_dir(d.join("dest")).unwrap().count(), 0, "partial copy removed");
        assert!(d.join("src/ok").exists(), "source untouched");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn moves_rename_and_keep_taken_names() {
        let d = tmp("move");
        fs::create_dir_all(d.join("to")).unwrap();
        fs::write(d.join("f.txt"), "1").unwrap();
        fs::write(d.join("to/f.txt"), "old").unwrap();
        let out = move_into(&d.join("f.txt"), &d.join("to"), &mut |_| {}).unwrap();
        assert_eq!(out, d.join("to/f (2).txt"));
        assert!(!d.join("f.txt").exists());
        assert_eq!(fs::read_to_string(d.join("to/f.txt")).unwrap(), "old");
        // moving into the folder it is already in changes nothing
        assert_eq!(move_into(&out, &d.join("to"), &mut |_| {}).unwrap(), out);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rename_make_dir_and_remove() {
        let d = tmp("ops");
        fs::write(d.join("a"), "").unwrap();
        fs::write(d.join("b"), "").unwrap();
        assert!(rename(&d.join("a"), "b").is_err(), "taken");
        assert!(rename(&d.join("a"), "x/y").is_err());
        assert!(rename(&d.join("a"), "..").is_err());
        assert!(rename(&d.join("a"), " ").is_err());
        assert_eq!(rename(&d.join("a"), "c").unwrap(), d.join("c"));
        assert!(make_dir(&d, "c").is_err());
        let n = make_dir(&d, "new").unwrap();
        fs::write(n.join("deep"), "").unwrap();
        // removing a link to a folder removes the link, not the folder
        symlink(&n, d.join("ln")).unwrap();
        remove(&d.join("ln")).unwrap();
        assert!(n.join("deep").exists());
        remove(&n).unwrap();
        assert!(!n.exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn copies_keep_the_source_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("mode");
        fs::write(d.join("secret"), "x").unwrap();
        fs::set_permissions(d.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(d.join("script"), "x").unwrap();
        fs::set_permissions(d.join("script"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir(d.join("to")).unwrap();
        for (name, mode) in [("secret", 0o600), ("script", 0o755)] {
            let out = copy_into(&d.join(name), &d.join("to"), &mut |_| {}).unwrap();
            assert_eq!(fs::metadata(out).unwrap().permissions().mode() & 0o777, mode, "{name}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1500), "1.5 KB");
        assert_eq!(human_size(23 * 1024 * 1024), "23 MB");
        assert_eq!(human_size(1288490188), "1.2 GB");
    }
}
