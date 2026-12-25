//! Where a path word in a shell command points, given the folder the shell is in.
//!
//! Windows has three path shapes Node's `isAbsolute` alone gets wrong for a hard limit:
//! - rooted without a drive (`\x`, `/x`): on the drive of the shell's folder, not of PPM's server;
//! - drive-relative (`C:..`, `C:`, `C:src`): under that drive's current folder, which is the shell's folder when the
//!   drive is the same and unknown otherwise;
//! - Git Bash's `/c/…`: drive C, but only in bash (PowerShell and cmd read it as rooted on the current drive).

use regex::Regex;
use std::sync::LazyLock;

use super::{
    shell_temp_paths::{is_abs_like_on, lexical_resolve},
    shell_words::Dialect,
};

/// [`anchor_on`] for the platform PPM runs on.
pub(crate) fn anchor(base: Option<&str>, target: &str, dialect: Dialect) -> Option<String> {
    anchor_on(base, target, dialect, cfg!(windows))
}

/// The absolute, lexically resolved place `target` names when the shell is in `base`, with `/` separators; `None`
/// when it cannot be known (no known folder, or a drive-relative path on another drive). Callers treat `None` as
/// "not inside the project".
pub(crate) fn anchor_on(base: Option<&str>, target: &str, dialect: Dialect, windows: bool) -> Option<String> {
    // PowerShell provider paths (`HKCU:\Software`, `FileSystem::C:\x`, a `New-PSDrive` named `Proj:`) are not files
    // under the shell's folder: unknown.
    static PROVIDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w.\\-]{2,}::?").unwrap());
    if dialect == Dialect::PowerShell && PROVIDER.is_match(target) {
        return None;
    }
    let t = target.replace('\\', "/");
    if windows && dialect == Dialect::Bash {
        if let Some(drive_path) = git_bash_drive_path(&t) {
            return Some(lexical_resolve(&drive_path));
        }
    }
    if let Some((drive, rest)) = drive_relative(&t) {
        let b = base?;
        let base_drive = drive_of(b)?;
        if !base_drive.eq_ignore_ascii_case(&drive) {
            return None;
        }
        return Some(join(b, rest));
    }
    if windows && t.starts_with('/') && !t.starts_with("//") {
        let b = base?.replace('\\', "/");
        if let Some(d) = drive_of(&b) {
            return Some(lexical_resolve(&format!("{d}:{t}")));
        }
        if b.starts_with("//") {
            // A share's root is not followed: unknown.
            return None;
        }
        return Some(lexical_resolve(&t));
    }
    if is_abs_like_on(&t, windows) {
        return Some(lexical_resolve(&t));
    }
    Some(join(base?, &t))
}

/// `C:..`, `C:` and `C:src`: a drive letter and colon not followed by a separator.
pub(crate) fn is_drive_relative(p: &str) -> bool {
    drive_relative(p).is_some()
}

fn drive_relative(p: &str) -> Option<(char, &str)> {
    let b = p.as_bytes();
    let drive_colon = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if !drive_colon || matches!(b.get(2), Some(b'/' | b'\\')) {
        return None;
    }
    Some((b[0] as char, &p[2..]))
}

/// The drive letter of an absolute drive path (`C:/x`, `C:`), if it has one.
pub(crate) fn drive_of(p: &str) -> Option<char> {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then_some(b[0] as char)
}

/// Git Bash's `/c` and `/c/rest` as `C:/` and `C:/rest`.
fn git_bash_drive_path(p: &str) -> Option<String> {
    let b = p.as_bytes();
    if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        let rest = if b.len() > 3 { &p[3..] } else { "" };
        return Some(format!("{}:/{rest}", (b[1] as char).to_ascii_uppercase()));
    }
    None
}

fn join(base: &str, rel: &str) -> String {
    let base_norm = base.replace('\\', "/");
    lexical_resolve(&format!("{}/{}", base_norm.trim_end_matches('/'), rel))
}
