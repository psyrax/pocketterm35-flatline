//! The Files tile: browse the account's home and USB drives, copy / cut / paste, rename, new
//! folder, delete (confirmed), mount and eject. Disk work runs on its own thread; the screen
//! only shows progress and the result. Operations live in flatline_core::files.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Datelike, Local};
use flatline_core::files::{self as fsops, Entry};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{FileAction, FileRow, HomeWindow};

/// A tab: the home folder or one USB partition (mounted when first entered).
#[derive(Clone)]
struct Root {
    label: String,
    path: Option<PathBuf>,
    /// udisks2 object, for mount and eject; None for home.
    object: Option<String>,
}

enum Pending {
    None,
    Delete(PathBuf),
    Rename(PathBuf),
    NewFolder,
}

struct State {
    roots: Vec<Root>,
    root: usize,
    dir: PathBuf,
    hidden: bool,
    entries: Vec<Entry>,
    /// What Copy / Cut picked, and whether it is a cut.
    clip: Option<(PathBuf, bool)>,
    pending: Pending,
    busy: bool,
    /// --mock: a folder that plays the part of a USB drive.
    mock_usb: Option<PathBuf>,
}

type Shared = Arc<Mutex<State>>;

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// --mock: a small home and a "USB drive" under the temp folder, made fresh each run.
fn mock_tree() -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("flatline-files-mock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (home, usb) = (base.join("home"), base.join("usb"));
    for d in ["Music/Synthwave", "Videos", "Documents", "Downloads"] {
        let _ = std::fs::create_dir_all(home.join(d));
    }
    let write = |p: PathBuf, n: usize| {
        let _ = std::fs::write(p, vec![b'x'; n]);
    };
    write(home.join("Music/Synthwave/night drive.mp3"), 4_400_000);
    write(home.join("Music/Synthwave/neon rain.mp3"), 3_900_000);
    write(home.join("Videos/demo.mkv"), 48_000_000);
    write(home.join("Documents/todo.txt"), 320);
    write(home.join("photo.jpg"), 1_250_000);
    write(home.join(".profile"), 807);
    let _ = std::fs::create_dir_all(usb.join("backup"));
    write(usb.join("readme.txt"), 1_024);
    (home, usb)
}

fn roots(st: &State) -> Vec<Root> {
    let home = Root { label: "Home".into(), path: Some(st.roots.first().and_then(|r| r.path.clone()).unwrap_or_else(home_dir)), object: None };
    let mut out = vec![home];
    if let Some(usb) = &st.mock_usb {
        out.push(Root { label: "USB STICK · exfat".into(), path: Some(usb.clone()), object: Some("mock".into()) });
        return out;
    }
    match fsops::drives() {
        Ok(drives) => out.extend(drives.into_iter().map(|d| {
            let label = if d.fstype.is_empty() { d.label } else { format!("{} · {}", d.label, d.fstype) };
            // keep the read-only mark of a drive this screen mounted read-only
            let label = match st.roots.iter().find(|r| r.object.as_deref() == Some(d.object.as_str())) {
                Some(old) if old.label.ends_with(" (ro)") && d.mount.is_some() => format!("{label} (ro)"),
                _ => label,
            };
            Root { label, path: d.mount, object: Some(d.object) }
        })),
        Err(e) => eprintln!("flatline-home: files: {e}"),
    }
    out
}

/// "1 item" / "N items", translated.
fn items(w: &HomeWindow, n: usize) -> SharedString {
    if n == 1 { w.invoke_say("one-item".into(), "".into()) } else { w.invoke_say("items".into(), n.to_string().into()) }
}

fn when(t: Option<std::time::SystemTime>) -> String {
    let Some(t) = t else { return String::new() };
    let t: DateTime<Local> = t.into();
    if t.year() == Local::now().year() { t.format("%d %b %H:%M").to_string() } else { t.format("%d %b %Y").to_string() }
}

fn rows(w: &HomeWindow, entries: &[Entry]) -> Vec<FileRow> {
    entries
        .iter()
        .map(|e| FileRow {
            name: e.name.clone().into(),
            info: if e.is_dir {
                e.items.map(|n| items(w, n)).unwrap_or_default()
            } else {
                fsops::human_size(e.size).into()
            },
            date: when(e.modified).into(),
            kind: if e.is_link && !e.is_dir { "link" } else if e.is_dir { "dir" } else { "file" }.into(),
        })
        .collect()
}

fn shown_path(st: &State) -> String {
    let root = &st.roots[st.root];
    let base = root.path.clone().unwrap_or_default();
    let rel = st.dir.strip_prefix(&base).map(|p| p.display().to_string()).unwrap_or_default();
    let head = if root.object.is_none() { "~".to_owned() } else { format!("{}:", root.label) };
    if rel.is_empty() { format!("{head}/") } else { format!("{head}/{rel}") }
}

fn status(w: &HomeWindow, text: impl Into<SharedString>, error: bool) {
    w.set_files_status(text.into());
    w.set_files_status_is_error(error);
}

/// Read the current folder and show it; `select` puts the focus on that path if present.
fn load(w: &HomeWindow, st: &mut State, select: Option<&Path>) {
    match fsops::list(&st.dir, st.hidden) {
        Ok(entries) => st.entries = entries,
        Err(e) => {
            // A drive pulled out without ejecting, or a folder deleted behind our back.
            let msg = format!("{}: {e}", st.dir.display());
            st.root = 0;
            st.dir = st.roots[0].path.clone().unwrap_or_else(home_dir);
            st.entries = fsops::list(&st.dir, st.hidden).unwrap_or_default();
            status(w, msg, true);
        }
    }
    let labels: Vec<SharedString> = st.roots.iter().map(|r| r.label.clone().into()).collect();
    w.set_files_roots(ModelRc::new(VecModel::from(labels)));
    w.set_files_root_index(st.root as i32);
    w.set_files_path(shown_path(st).into());
    w.set_files_show_hidden(st.hidden);
    w.set_files_rows(ModelRc::new(VecModel::from(rows(w, &st.entries))));
    let idx = select.and_then(|p| st.entries.iter().position(|e| e.path == p));
    let max = st.entries.len().saturating_sub(1) as i32;
    w.set_files_current(idx.map(|i| i as i32).unwrap_or_else(|| w.get_files_current().clamp(0, max)));
    w.set_files_clipboard(
        st.clip
            .as_ref()
            .map(|(p, cut)| format!("{} {}", if *cut { "cut" } else { "copy" }, p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
            .unwrap_or_default()
            .into(),
    );
}

fn entry_at(st: &State, i: i32) -> Option<Entry> {
    usize::try_from(i).ok().and_then(|i| st.entries.get(i)).cloned()
}

/// Run `job` off the UI thread; `done` runs back on it with the result.
fn background<T: Send + 'static>(
    weak: &Weak<HomeWindow>,
    shared: &Shared,
    job: impl FnOnce(&dyn Fn(String)) -> T + Send + 'static,
    done: impl FnOnce(&HomeWindow, &mut State, T) + Send + 'static,
) {
    {
        let mut st = shared.lock().unwrap();
        if st.busy {
            return;
        }
        st.busy = true;
    }
    let (weak, shared) = (weak.clone(), shared.clone());
    std::thread::spawn(move || {
        let progress_weak = weak.clone();
        let progress = move |text: String| {
            let _ = progress_weak.upgrade_in_event_loop(move |w| status(&w, text, false));
        };
        let result = job(&progress);
        let _ = weak.upgrade_in_event_loop(move |w| {
            let mut st = shared.lock().unwrap();
            st.busy = false;
            done(&w, &mut st, result);
        });
    });
}

fn open_root(w: &HomeWindow, weak: &Weak<HomeWindow>, shared: &Shared, index: usize) {
    let (object, path) = {
        let st = shared.lock().unwrap();
        let Some(r) = st.roots.get(index) else { return };
        (r.object.clone(), r.path.clone())
    };
    if let Some(path) = path {
        let mut st = shared.lock().unwrap();
        st.root = index;
        st.dir = path;
        w.set_files_current(0);
        load(w, &mut st, None);
        return;
    }
    let Some(object) = object else { return };
    status(w, w.invoke_say("mounting".into(), "".into()), false);
    background(
        weak,
        shared,
        move |_| fsops::mount(&object),
        move |w, st, result| match result {
            Ok((path, read_only)) => {
                st.roots[index].path = Some(path.clone());
                if read_only {
                    st.roots[index].label.push_str(" (ro)");
                }
                st.root = index;
                st.dir = path;
                w.set_files_current(0);
                status(w, if read_only { w.invoke_say("mounted-ro".into(), "".into()) } else { "".into() }, false);
                load(w, st, None);
            }
            Err(e) => status(w, e, true),
        },
    );
}

fn menu(w: &HomeWindow, st: &State, i: i32) {
    let mut items: Vec<(&str, &str)> = Vec::new();
    if entry_at(st, i).is_some() {
        items.extend([("copy", "Copy"), ("cut", "Cut")]);
    }
    if st.clip.is_some() {
        items.push(("paste", "Paste here"));
    }
    if entry_at(st, i).is_some() {
        items.push(("rename", "Rename"));
    }
    items.push(("mkdir", "New folder"));
    if entry_at(st, i).is_some() {
        items.push(("delete", "Delete"));
    }
    if st.roots[st.root].object.is_some() {
        items.push(("eject", "Eject drive"));
    }
    let model: Vec<FileAction> = items.into_iter().map(|(id, label)| FileAction { id: id.into(), label: w.invoke_say(label.into(), "".into()) }).collect();
    w.set_files_menu(ModelRc::new(VecModel::from(model)));
    w.invoke_files_show_mode("menu".into());
}

pub fn wire(window: &HomeWindow, mock: bool) {
    let weak = window.as_weak();
    let (home, mock_usb) = if mock {
        let (h, u) = mock_tree();
        (h, Some(u))
    } else {
        (home_dir(), None)
    };
    let shared: Shared = Arc::new(Mutex::new(State {
        roots: vec![Root { label: "Home".into(), path: Some(home.clone()), object: None }],
        root: 0,
        dir: home,
        hidden: false,
        entries: Vec::new(),
        clip: None,
        pending: Pending::None,
        busy: false,
        mock_usb,
    }));

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        crate::on_screen(move |name| {
            if name != "files" {
                return;
            }
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            st.roots = roots(&st);
            if st.root >= st.roots.len() || st.roots[st.root].path.is_none() {
                st.root = 0;
                st.dir = st.roots[0].path.clone().unwrap_or_else(home_dir);
            }
            w.set_files_mode("list".into());
            if !st.busy {
                status(&w, "", false);
            }
            load(&w, &mut st, None);
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_open(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            let Some(e) = entry_at(&st, i) else { return };
            if e.is_dir {
                st.dir = e.path;
                w.set_files_current(0);
                load(&w, &mut st, None);
            } else {
                status(&w, format!("{}  {}", e.name, fsops::human_size(e.size)), false);
            }
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_up(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            let top = st.roots[st.root].path.clone().unwrap_or_default();
            if st.dir == top || !st.dir.starts_with(&top) {
                drop(st);
                w.invoke_open_screen("home".into());
                return;
            }
            let child = st.dir.clone();
            st.dir = child.parent().map(Path::to_path_buf).unwrap_or(top);
            load(&w, &mut st, Some(&child));
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_switch_root(move |delta| {
            let Some(w) = weak.upgrade() else { return };
            let index = {
                let mut st = shared.lock().unwrap();
                if st.busy {
                    return;
                }
                st.roots = roots(&st);
                let n = st.roots.len() as i32;
                (st.root as i32 + delta).rem_euclid(n) as usize
            };
            open_root(&w, &weak, &shared, index);
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_toggle_hidden(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            st.hidden = !st.hidden;
            load(&w, &mut st, None);
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_open_menu(move |i| {
            let Some(w) = weak.upgrade() else { return };
            let st = shared.lock().unwrap();
            if st.busy {
                return;
            }
            menu(&w, &st, i);
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_action(move |id, i| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            let entry = entry_at(&st, i);
            match (id.as_str(), entry) {
                ("copy", Some(e)) | ("cut", Some(e)) => {
                    st.clip = Some((e.path, id == "cut"));
                    status(&w, "", false);
                    load(&w, &mut st, None);
                }
                ("paste", _) => {
                    let Some((src, cut)) = st.clip.clone() else { return };
                    let dir = st.dir.clone();
                    let total = fsops::count(&src);
                    drop(st);
                    background(
                        &weak,
                        &shared,
                        move |progress| {
                            let mut tick = |n: usize| progress(format!("{} {n}/{total}", if cut { "Moving" } else { "Copying" }));
                            if cut { fsops::move_into(&src, &dir, &mut tick) } else { fsops::copy_into(&src, &dir, &mut tick) }
                        },
                        move |w, st, result| match result {
                            Ok(dest) => {
                                if cut {
                                    st.clip = None;
                                }
                                let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                status(w, w.invoke_say(if cut { "moved" } else { "pasted" }.into(), name.into()), false);
                                load(w, st, Some(&dest));
                            }
                            Err(e) => {
                                status(w, e, true);
                                load(w, st, None);
                            }
                        },
                    );
                }
                ("rename", Some(e)) => {
                    st.pending = Pending::Rename(e.path);
                    w.set_files_name_title(w.invoke_say("Rename".into(), "".into()));
                    w.set_files_name_text(e.name.into());
                    w.invoke_files_show_mode("name".into());
                }
                ("mkdir", _) => {
                    st.pending = Pending::NewFolder;
                    w.set_files_name_title(w.invoke_say("New folder".into(), "".into()));
                    w.set_files_name_text("".into());
                    w.invoke_files_show_mode("name".into());
                }
                ("delete", Some(e)) => {
                    let n = fsops::count(&e.path);
                    let text = if e.is_dir && !e.is_link {
                        format!("{}\n{}", w.invoke_say("delete-folder".into(), e.name.clone().into()), items(&w, n - 1)).into()
                    } else {
                        w.invoke_say("delete-file".into(), e.name.clone().into())
                    };
                    st.pending = Pending::Delete(e.path);
                    w.set_files_confirm_text(text);
                    w.invoke_files_show_mode("confirm".into());
                }
                ("eject", _) => {
                    let Some(object) = st.roots[st.root].object.clone() else { return };
                    let label = st.roots[st.root].label.clone();
                    let mock = st.mock_usb.is_some();
                    drop(st);
                    status(&w, w.invoke_say("ejecting".into(), label.clone().into()), false);
                    background(
                        &weak,
                        &shared,
                        move |_| if mock { Ok(()) } else { fsops::eject(&object) },
                        move |w, st, result| match result {
                            Ok(()) => {
                                st.root = 0;
                                st.dir = st.roots[0].path.clone().unwrap_or_else(home_dir);
                                if st.mock_usb.is_none() {
                                    st.roots = roots(st);
                                }
                                status(w, w.invoke_say("ejected".into(), label.into()), false);
                                load(w, st, None);
                            }
                            Err(e) => status(w, e, true),
                        },
                    );
                }
                _ => {}
            }
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_confirmed(move || {
            let mut st = shared.lock().unwrap();
            let Pending::Delete(path) = std::mem::replace(&mut st.pending, Pending::None) else { return };
            if st.clip.as_ref().is_some_and(|(c, _)| c.starts_with(&path)) {
                st.clip = None;
            }
            drop(st);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            background(
                &weak,
                &shared,
                move |_| fsops::remove(&path),
                move |w, st, result| {
                    match result {
                        Ok(()) => status(w, w.invoke_say("deleted".into(), name.into()), false),
                        Err(e) => status(w, e, true),
                    }
                    load(w, st, None);
                },
            );
        });
    }

    {
        let (weak, shared) = (weak.clone(), shared.clone());
        window.on_files_named(move |name| {
            let Some(w) = weak.upgrade() else { return };
            let mut st = shared.lock().unwrap();
            let result = match std::mem::replace(&mut st.pending, Pending::None) {
                Pending::Rename(path) => fsops::rename(&path, &name),
                Pending::NewFolder => fsops::make_dir(&st.dir.clone(), &name),
                _ => return,
            };
            match result {
                Ok(dest) => {
                    status(&w, "", false);
                    load(&w, &mut st, Some(&dest));
                }
                Err(e) => {
                    status(&w, e, true);
                    load(&w, &mut st, None);
                }
            }
        });
    }
}
