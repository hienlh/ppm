use super::*;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use std::{
    collections::BTreeSet,
    mem::MaybeUninit,
    os::fd::OwnedFd,
    path::Path as FsPath,
    sync::{mpsc, Arc, Mutex, Weak},
    time::{Duration, Instant},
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

struct Tree {
    fd: OwnedFd,
    root: Project,
    dirs: HashMap<i32, PathBuf>,
    budget: usize,
}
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
