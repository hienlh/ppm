use super::*;
#[cfg(target_os = "linux")]
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
#[cfg(any(not(target_os = "linux"), test))]
use std::{collections::BTreeMap, time::SystemTime};
#[cfg(target_os = "linux")]
use std::{
    collections::BTreeSet, mem::MaybeUninit, os::fd::OwnedFd, path::Path as FsPath, time::Instant,
};
use std::{
    sync::{mpsc, Arc, Mutex, Weak},
    time::Duration,
};

pub(crate) struct Subscription {
    _stop: mpsc::Sender<()>,
}
pub(crate) type Registry = Arc<Mutex<HashMap<String, Weak<Subscription>>>>;

fn ignored(name: &str) -> bool {
    matches!(
        name,
        ".design"
            | ".git"
            | ".gradle"
            | ".idea"
            | ".mypy_cache"
            | ".next"
            | ".nuxt"
            | ".parcel-cache"
            | ".pnpm-store"
            | ".pytest_cache"
            | ".svelte-kit"
            | ".terraform"
            | ".turbo"
            | ".venv"
            | ".yarn"
            | "__pycache__"
            | "build"
            | "coverage"
            | "dist"
            | "node_modules"
            | "out"
            | "Pods"
            | "target"
            | "vendor"
            | "venv"
            | "bun.lock"
            | "bun.lockb"
    )
}

#[cfg(target_os = "linux")]
pub(crate) async fn subscribe(s: Server, name: String) -> Result<Arc<Subscription>, Failure> {
    let watches = s.watches.clone();
    let events = s.events.clone();
    let cache = s.indexes.clone();
    in_project(s, name.clone(), String::new(), move |root, _| {
        let mut registry = watches
            .lock()
            .map_err(|_| bad("Watcher registry unavailable"))?;
        registry.retain(|_, v| v.strong_count() > 0);
        if let Some(handle) = registry.get(&name).and_then(Weak::upgrade) {
            return Ok(handle);
        }
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)
            .map_err(|e| bad(e.to_string()))?;
        let (stop, rx) = mpsc::channel();
        let handle = Arc::new(Subscription { _stop: stop });
        let project = name.clone();
        let limit = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(48000);
        let budget = (limit / 4)
            .clamp(12000, 250000)
            .saturating_div(registry.len() + 1)
            .clamp(1000, 100000);
        std::thread::Builder::new()
            .name("ppm-file-watch".into())
            .spawn(move || {
                let mut tree = Tree {
                    fd,
                    root,
                    dirs: HashMap::new(),
                    budget,
                };
                tree.cover(PathBuf::new());
                let mut buf = [MaybeUninit::uninit(); 16384];
                let mut pending = BTreeSet::new();
                let mut changed_index = false;
                let mut last = Instant::now();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(50))
                {
                    let mut reader = inotify::Reader::new(&tree.fd, &mut buf);
                    let mut changes = Vec::new();
                    while let Ok(event) = reader.next() {
                        let filename = event
                            .file_name()
                            .and_then(|s| s.to_str().ok())
                            .map(str::to_owned);
                        changes.push((event.wd(), event.events(), filename));
                        if changes.len() == 2048 && reader.is_buffer_empty() {
                            break;
                        }
                    }
                    for (wd, flags, file) in changes {
                        if flags.contains(ReadFlags::IGNORED) {
                            tree.dirs.remove(&wd);
                            continue;
                        }
                        let Some(parent) = tree.dirs.get(&wd) else {
                            continue;
                        };
                        let Some(file) = file else { continue };
                        let path = parent.join(&file);
                        if ignored(&file) || !tree.root.visible(&path) {
                            continue;
                        }
                        let added = flags.intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO);
                        let removed = flags.intersects(ReadFlags::DELETE | ReadFlags::MOVED_FROM);
                        if flags.contains(ReadFlags::ISDIR) {
                            if removed {
                                tree.uncover(&path);
                            }
                            if added {
                                tree.cover(path.clone());
                            }
                        }
                        pending.insert(path);
                        changed_index |= added || removed || file == ".gitignore";
                    }
                    if last.elapsed() >= Duration::from_millis(500) {
                        for path in std::mem::take(&mut pending) {
                            let _ = events.send(
                                json!({"type":"file:changed","projectName":project,"path":path})
                                    .to_string(),
                            );
                        }
                        if changed_index {
                            cache.invalidate(&project);
                            let _ = events.send(
                                json!({"type":"files:index-changed","projectName":project})
                                    .to_string(),
                            );
                            changed_index = false;
                        }
                        last = Instant::now();
                    }
                }
            })
            .map_err(|e| bad(e.to_string()))?;
        registry.insert(name, Arc::downgrade(&handle));
        Ok(handle)
    })
    .await
}

#[cfg(target_os = "linux")]
struct Tree {
    fd: OwnedFd,
    root: Project,
    dirs: HashMap<i32, PathBuf>,
    budget: usize,
}
#[cfg(target_os = "linux")]
impl Tree {
    fn cover(&mut self, path: PathBuf) {
        let mut pending = vec![path];
        while let Some(path) = pending.pop() {
            if self.dirs.len() >= self.budget {
                return;
            }
            let Ok(dir) = self.root.directory(&path.to_string_lossy()) else {
                continue;
            };
            let descriptor = descriptor_path(&dir);
            let flags = WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::MODIFY
                | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO
                | WatchFlags::ATTRIB;
            let Ok(wd) = inotify::add_watch(&self.fd, &descriptor, flags) else {
                continue;
            };
            if self.dirs.insert(wd, path.clone()).as_ref() == Some(&path) {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(descriptor) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let child = path.join(&name);
                    if self.root.visible(&child)
                        && !ignored(&name.to_string_lossy())
                        && entry.file_type().is_ok_and(|k| k.is_dir())
                    {
                        pending.push(child);
                    }
                }
            }
        }
    }
    fn uncover(&mut self, path: &FsPath) {
        self.dirs.retain(|wd, child| {
            if child.starts_with(path) {
                let _ = inotify::remove_watch(&self.fd, *wd);
                false
            } else {
                true
            }
        });
    }
}

// ---- Non-Linux polling watcher (macOS, other Unix, Windows)

#[cfg(any(not(target_os = "linux"), test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotEntry {
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
}

#[cfg(any(not(target_os = "linux"), test))]
type Snapshot = BTreeMap<String, SnapshotEntry>;

#[cfg(any(not(target_os = "linux"), test))]
fn diff_snapshots(prev: &Snapshot, next: &Snapshot) -> (Vec<String>, bool) {
    let mut changed = Vec::new();
    let mut changed_index = false;
    for (path, old_entry) in prev {
        match next.get(path) {
            None => {
                changed.push(path.clone());
                changed_index = true;
            }
            Some(new_entry) if new_entry != old_entry => {
                changed.push(path.clone());
                if old_entry.is_dir != new_entry.is_dir
                    || path.rsplit('/').next() == Some(".gitignore")
                {
                    changed_index = true;
                }
            }
            Some(_) => {}
        }
    }
    for path in next.keys() {
        if !prev.contains_key(path) {
            changed.push(path.clone());
            changed_index = true;
        }
    }
    changed.sort();
    (changed, changed_index)
}

#[cfg(any(not(target_os = "linux"), test))]
fn capture_snapshot(root: &Project, budget: usize) -> Snapshot {
    use crate::platform::{openat_dir_nofollow, openat_file_nofollow, read_dir_entries_at, DirEntryKind};

    let mut snapshot = Snapshot::new();
    let Ok(root_dir) = root.directory("") else {
        return snapshot;
    };
    let mut pending = vec![(PathBuf::new(), root_dir)];
    while let Some((rel, dir)) = pending.pop() {
        if snapshot.len() >= budget {
            break;
        }
        let Ok(entries) = read_dir_entries_at(&dir) else {
            continue;
        };
        for (name, kind) in entries {
            if snapshot.len() >= budget {
                break;
            }
            let child = rel.join(&name);
            if ignored(&name) || !root.visible(&child) {
                continue;
            }
            let key = child
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            match kind {
                DirEntryKind::Dir => {
                    let Ok(sub) = openat_dir_nofollow(&dir, &name) else {
                        continue;
                    };
                    let meta = sub.metadata().ok();
                    snapshot.insert(
                        key,
                        SnapshotEntry {
                            is_dir: true,
                            len: meta.as_ref().map_or(0, |m| m.len()),
                            modified: meta.and_then(|m| m.modified().ok()),
                        },
                    );
                    pending.push((child, sub));
                }
                DirEntryKind::File => {
                    let meta = openat_file_nofollow(&dir, &name)
                        .ok()
                        .and_then(|f| f.metadata().ok());
                    snapshot.insert(
                        key,
                        SnapshotEntry {
                            is_dir: false,
                            len: meta.as_ref().map_or(0, |m| m.len()),
                            modified: meta.and_then(|m| m.modified().ok()),
                        },
                    );
                }
                DirEntryKind::Symlink | DirEntryKind::Other => {
                    snapshot.insert(
                        key,
                        SnapshotEntry {
                            is_dir: false,
                            len: 0,
                            modified: None,
                        },
                    );
                }
            }
        }
    }
    snapshot
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn subscribe(s: Server, name: String) -> Result<Arc<Subscription>, Failure> {
    const POLL_INTERVAL: Duration = Duration::from_millis(500);
    const MAX_SNAPSHOT_ENTRIES: usize = 50_000;

    let watches = s.watches.clone();
    let events = s.events.clone();
    let cache = s.indexes.clone();
    in_project(s, name.clone(), String::new(), move |root, _| {
        let mut registry = watches
            .lock()
            .map_err(|_| bad("Watcher registry unavailable"))?;
        registry.retain(|_, v| v.strong_count() > 0);
        if let Some(handle) = registry.get(&name).and_then(Weak::upgrade) {
            return Ok(handle);
        }
        let (stop, rx) = mpsc::channel();
        let handle = Arc::new(Subscription { _stop: stop });
        let project = name.clone();
        std::thread::Builder::new()
            .name("ppm-file-watch".into())
            .spawn(move || {
                let mut prev = capture_snapshot(&root, MAX_SNAPSHOT_ENTRIES);
                while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(POLL_INTERVAL) {
                    let next = capture_snapshot(&root, MAX_SNAPSHOT_ENTRIES);
                    let (changed, changed_index) = diff_snapshots(&prev, &next);
                    for path in changed {
                        let _ = events.send(
                            json!({"type":"file:changed","projectName":project,"path":path})
                                .to_string(),
                        );
                    }
                    if changed_index {
                        cache.invalidate(&project);
                        let _ = events.send(
                            json!({"type":"files:index-changed","projectName":project}).to_string(),
                        );
                    }
                    prev = next;
                }
            })
            .map_err(|e| bad(e.to_string()))?;
        registry.insert(name, Arc::downgrade(&handle));
        Ok(handle)
    })
    .await
}

#[cfg(test)]
mod xplat_tests {
    use super::*;

    #[test]
    fn poll_snapshot_diff_detects_add_modify_delete_and_gitignore() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(20);
        let mut prev = Snapshot::new();
        prev.insert(
            "a.txt".into(),
            SnapshotEntry { is_dir: false, len: 5, modified: Some(t0) },
        );
        prev.insert(
            "gone.txt".into(),
            SnapshotEntry { is_dir: false, len: 3, modified: Some(t0) },
        );
        prev.insert(
            "sub/.gitignore".into(),
            SnapshotEntry { is_dir: false, len: 1, modified: Some(t0) },
        );

        let mut next = prev.clone();
        next.remove("gone.txt");
        next.insert(
            "new.txt".into(),
            SnapshotEntry { is_dir: false, len: 9, modified: Some(t1) },
        );
        next.get_mut("a.txt").unwrap().modified = Some(t1);
        let (changed, idx) = diff_snapshots(&prev, &next);
        assert_eq!(changed, vec!["a.txt", "gone.txt", "new.txt"]);
        assert!(idx);

        // Pure content modification of a regular file does not invalidate the index.
        let mut only_edit = next.clone();
        only_edit.get_mut("a.txt").unwrap().len = 99;
        let (changed2, idx2) = diff_snapshots(&next, &only_edit);
        assert_eq!(changed2, vec!["a.txt"]);
        assert!(!idx2);

        // Editing .gitignore invalidates the index.
        let mut gitignore_edit = only_edit.clone();
        gitignore_edit.get_mut("sub/.gitignore").unwrap().len = 12;
        let (changed3, idx3) = diff_snapshots(&only_edit, &gitignore_edit);
        assert_eq!(changed3, vec!["sub/.gitignore"]);
        assert!(idx3);
    }

    #[test]
    fn poll_snapshot_does_not_traverse_symlinked_outside_decoy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let proj = tmp.path().join("proj");
        let outside = tmp.path().join("outside_decoy");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(proj.join("keep.txt"), "ok").unwrap();
        std::fs::write(outside.join("secret.txt"), "DECOY").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, proj.join("link_out")).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, proj.join("link_out")).unwrap();

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj, &ppm_home, "proj", guard).unwrap().confined();
        let snap = capture_snapshot(&root, 1000);
        assert!(snap.contains_key("keep.txt"));
        assert!(snap.contains_key("link_out"));
        assert!(
            !snap.contains_key("link_out/secret.txt"),
            "snapshot poller must never traverse symlinks into outside directories"
        );
    }
}
