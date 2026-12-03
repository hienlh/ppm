//! Node's `path.resolve` and `path.isAbsolute`, both flavours, as Bun runs them (`lib/path.js`).
//! The judge cache keys an edit on the resolved path, so it has to resolve exactly as TS does:
//! a relative root against the process's folder, and on Windows drive-relative paths (`C:notes.txt`)
//! and UNC roots. Every character these look at is ASCII, so byte offsets are character offsets.

fn is_sep_win(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

/// `normalizeString(path, allowAboveRoot, separator, isPathSeparator)`.
fn normalize_string(path: &str, allow_above_root: bool, sep: char, is_sep: fn(u8) -> bool) -> String {
    let bytes = path.as_bytes();
    let mut res = String::new();
    let mut last_segment_length = 0usize;
    let mut last_slash: isize = -1;
    let mut dots: i32 = 0;
    let mut code = 0u8;
    let mut i = 0usize;
    while i <= bytes.len() {
        if i < bytes.len() {
            code = bytes[i];
        } else if is_sep(code) {
            break;
        } else {
            code = b'/';
        }
        if is_sep(code) {
            if last_slash == i as isize - 1 || dots == 1 {
                // A repeated separator or `.`.
            } else if dots == 2 {
                let ends_in_dotdot = res.len() >= 2 && last_segment_length == 2 && res.ends_with("..");
                if !ends_in_dotdot {
                    if res.len() > 2 {
                        match res.rfind(sep) {
                            None => {
                                res.clear();
                                last_segment_length = 0;
                            }
                            Some(idx) => {
                                res.truncate(idx);
                                let prev = res.rfind(sep).map_or(-1, |j| j as isize);
                                last_segment_length = (res.len() as isize - 1 - prev) as usize;
                            }
                        }
                        last_slash = i as isize;
                        dots = 0;
                        i += 1;
                        continue;
                    } else if !res.is_empty() {
                        res.clear();
                        last_segment_length = 0;
                        last_slash = i as isize;
                        dots = 0;
                        i += 1;
                        continue;
                    }
                }
                if allow_above_root {
                    if res.is_empty() {
                        res.push_str("..");
                    } else {
                        res.push(sep);
                        res.push_str("..");
                    }
                    last_segment_length = 2;
                }
            } else {
                let segment = &path[(last_slash + 1) as usize..i];
                if !res.is_empty() {
                    res.push(sep);
                }
                res.push_str(segment);
                last_segment_length = i - (last_slash + 1) as usize;
            }
            last_slash = i as isize;
            dots = 0;
        } else if code == b'.' && dots != -1 {
            dots += 1;
        } else {
            dots = -1;
        }
        i += 1;
    }
    res
}

pub(crate) fn posix_is_absolute(p: &str) -> bool {
    p.starts_with('/')
}

/// `path.posix.resolve(...args)` with `cwd` as `process.cwd()`.
pub(crate) fn posix_resolve(args: &[&str], cwd: &str) -> String {
    let mut resolved = String::new();
    let mut absolute = false;
    for path in args.iter().rev().copied().chain(std::iter::once(cwd)) {
        if absolute {
            break;
        }
        if path.is_empty() {
            continue;
        }
        resolved = format!("{path}/{resolved}");
        absolute = path.starts_with('/');
    }
    let tail = normalize_string(&resolved, !absolute, '/', |b| b == b'/');
    if absolute {
        format!("/{tail}")
    } else if tail.is_empty() {
        ".".into()
    } else {
        tail
    }
}

pub(crate) fn win32_is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    match b.first() {
        None => false,
        Some(&c) if is_sep_win(c) => true,
        Some(&c) => c.is_ascii_alphabetic() && b.len() > 2 && b[1] == b':' && is_sep_win(b[2]),
    }
}

/// `path.win32.resolve(...args)`: `cwd` is `process.cwd()`, `drive_cwd(d)` is `process.env["=d"]`.
pub(crate) fn win32_resolve(args: &[&str], cwd: &str, drive_cwd: &dyn Fn(&str) -> Option<String>) -> String {
    let mut resolved_device = String::new();
    let mut resolved_tail = String::new();
    let mut resolved_absolute = false;
    let mut i = args.len() as isize - 1;
    while i >= -1 {
        let path: String = if i >= 0 {
            let p = args[i as usize];
            if p.is_empty() {
                i -= 1;
                continue;
            }
            p.to_owned()
        } else if resolved_device.is_empty() {
            cwd.to_owned()
        } else {
            // The drive's own current folder, else its root.
            let p = drive_cwd(&resolved_device).unwrap_or_else(|| cwd.to_owned());
            let pb = p.as_bytes();
            if p.get(..2).map(str::to_ascii_lowercase) != Some(resolved_device.to_ascii_lowercase())
                && pb.get(2) == Some(&b'\\')
            {
                format!("{resolved_device}\\")
            } else {
                p
            }
        };
        let b = path.as_bytes();
        let len = b.len();
        let mut root_end = 0usize;
        let mut device = String::new();
        let mut is_absolute = false;
        let code = b[0];
        if len == 1 {
            if is_sep_win(code) {
                root_end = 1;
                is_absolute = true;
            }
        } else if is_sep_win(code) {
            is_absolute = true;
            if is_sep_win(b[1]) {
                let mut j = 2;
                let mut last = j;
                while j < len && !is_sep_win(b[j]) {
                    j += 1;
                }
                if j < len && j != last {
                    let first_part = &path[last..j];
                    last = j;
                    while j < len && is_sep_win(b[j]) {
                        j += 1;
                    }
                    if j < len && j != last {
                        last = j;
                        while j < len && !is_sep_win(b[j]) {
                            j += 1;
                        }
                        if j == len || j != last {
                            device = format!("\\\\{first_part}\\{}", &path[last..j]);
                            root_end = j;
                        }
                    }
                }
            } else {
                root_end = 1;
            }
        } else if code.is_ascii_alphabetic() && b[1] == b':' {
            device = path[..2].to_owned();
            root_end = 2;
            if len > 2 && is_sep_win(b[2]) {
                is_absolute = true;
                root_end = 3;
            }
        }
        if !device.is_empty() {
            if !resolved_device.is_empty() {
                if device.to_ascii_lowercase() != resolved_device.to_ascii_lowercase() {
                    i -= 1;
                    continue;
                }
            } else {
                resolved_device = device;
            }
        }
        if resolved_absolute {
            if !resolved_device.is_empty() {
                break;
            }
        } else {
            resolved_tail = format!("{}\\{resolved_tail}", &path[root_end..]);
            resolved_absolute = is_absolute;
            if is_absolute && !resolved_device.is_empty() {
                break;
            }
        }
        i -= 1;
    }
    let tail = normalize_string(&resolved_tail, !resolved_absolute, '\\', is_sep_win);
    if resolved_absolute {
        format!("{resolved_device}\\{tail}")
    } else {
        let out = format!("{resolved_device}{tail}");
        if out.is_empty() { ".".into() } else { out }
    }
}

/// `path.isAbsolute` of the platform PPM runs on.
pub(crate) fn is_absolute(p: &str) -> bool {
    if cfg!(windows) { win32_is_absolute(p) } else { posix_is_absolute(p) }
}

/// `path.resolve(root, p)` of the platform PPM runs on, against this process's folder.
pub(crate) fn resolve(root: &str, p: &str) -> String {
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".into());
    if cfg!(windows) {
        win32_resolve(&[root, p], &cwd, &|drive| std::env::var(format!("={drive}")).ok())
    } else {
        posix_resolve(&[root, p], &cwd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values printed by Node 24.22 `path.win32` / `path.posix` (Bun 1.3.11 answers the same).
    #[test]
    fn resolves_as_node_does() {
    for (root, p, want) in [
        ("C:\\repo", "C:notes.txt", "C:\\repo\\notes.txt"),
        ("C:\\repo", "..\\x", "C:\\x"),
        ("C:\\repo", "\\x", "C:\\x"),
        ("\\\\srv\\share\\a", "b", "\\\\srv\\share\\a\\b"),
        ("C:/repo/", "./a/../b", "C:\\repo\\b"),
        ("C:\\repo", "c:x\\..\\..\\..\\y", "c:\\y"),
        ("c:\\Repo", "C:\\other\\f", "C:\\other\\f"),
        ("\\\\srv\\share", "..\\..\\z", "\\\\srv\\share\\z"),
        ("C:\\", "a/b/", "C:\\a\\b"),
        ("C:\\repo", "\\\\?\\C:\\x", "\\\\?\\C:\\x"),
        ("\\\\srv", "x", "\\srv\\x"),
        ("C:\\r", "\\\\srv\\share", "\\\\srv\\share\\"),
        ("C:\\r\\é", "..\\ü\\.\\f", "C:\\r\\ü\\f"),
        ("C:\\r", "a\\..\\..\\..\\b", "C:\\b"),
        ("C:\\r", "...\\.\\..x", "C:\\r\\...\\..x"),
        ("C:\\r", "a/b/../../..", "C:\\"),
    ] {
        // Node printed these on Linux, where `process.cwd()` names no drive.
        assert_eq!(win32_resolve(&[root, p], "/cwd", &|_| None), want, "{root} + {p}");
    }
    // A rooted path with no drive takes the drive of the current folder.
    assert_eq!(win32_resolve(&["\\\\srv", "x"], "C:\\cwd", &|_| None), "C:\\srv\\x");
    for (root, p, want) in [
        ("/r", "../../x", "/x"),
        ("/r/", "./a//b/", "/r/a/b"),
        ("/", ".", "/"),
        ("/r", "a/.../b", "/r/a/.../b"),
        ("/r", "..a/b..", "/r/..a/b.."),
        ("/r/é", "../ü/./f", "/r/ü/f"),
        ("/r", "a/b/../../..", "/"),
        ("/", "../../..", "/"),
    ] {
        assert_eq!(posix_resolve(&[root, p], "/cwd"), want, "{root} + {p}");
    }
    assert_eq!(posix_resolve(&["repo", "src/main.rs"], "/cwd/x"), "/cwd/x/repo/src/main.rs");
    assert_eq!(posix_resolve(&["", "src/main.rs"], "/cwd/x"), "/cwd/x/src/main.rs");
    assert_eq!(posix_resolve(&["../up", "f"], "/cwd/x"), "/cwd/up/f");
    assert_eq!(win32_is_absolute("C:notes"), false);
    assert_eq!(win32_is_absolute("C:\\x"), true);
    assert_eq!(win32_is_absolute("\\x"), true);
    assert_eq!(win32_is_absolute("x"), false);
    assert_eq!(win32_is_absolute("//x"), true);
    assert_eq!(win32_is_absolute(""), false);
    assert_eq!(win32_is_absolute("c:/"), true);
        // A path on another drive with no folder of its own: that drive's current folder, else its root.
        assert_eq!(win32_resolve(&["C:\\repo", "D:notes"], "C:\\cwd", &|_| None), "D:\\notes");
        assert_eq!(win32_resolve(&["C:\\repo", "D:notes"], "C:\\cwd", &|_| Some("D:\\work".into())), "D:\\work\\notes");
        assert_eq!(win32_resolve(&["C:\\repo", "D:notes"], "/tmp", &|_| None), "D:\\tmp\\notes");
    }
}
