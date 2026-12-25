//! Shell command local variable and temporary folder resolution for hard-limit rules.
//! Exact port of `src/services/smart-approval/shell-temp-paths.ts` (TS `76b70b9d1`).

use super::js_re::{WS, WS_CHARS};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellVar {
    Temp,
    Path(String),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExpandedWord {
    Temp,
    Text(String),
}

static MKTEMP_DIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^(?:\$\({WS}*mktemp{WS}+(?:-[A-Za-z]*d[A-Za-z]*(?-u:\b)[^)]*)\)|`{WS}*mktemp{WS}+-[A-Za-z]*d[A-Za-z]*(?-u:\b)[^`]*`)$"
    ))
    .unwrap()
});

static BASH_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?:^|[;&|\n(]{WS}*|(?-u:\b)export{WS}+)([A-Za-z_][A-Za-z0-9_]*)=(\$\([^)]*\)|`[^`]*`|"[^"$`]*"|'[^']*'|[^{WS_CHARS};&|"'`$()]+)"#
    ))
    .unwrap()
});

static PS_ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i-u)\$(?:env:)?([A-Za-z_][A-Za-z0-9_]*){WS}*={WS}*("(?u:[^"$`])*"|'(?u:[^'])*'|\(?{WS}*New-TemporaryFile\b(?u:[^;\n])*)"#
    ))
    .unwrap()
});

static NEW_TEMP_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)New-TemporaryFile").unwrap());

fn unquote(v: &str) -> String {
    let b = v.as_bytes();
    if b.len() >= 2 && ((b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'')) {
        v[1..v.len() - 1].to_owned()
    } else {
        v.to_owned()
    }
}

/// The command's own variables, by name (bash names are case-sensitive; PowerShell's are folded).
pub(crate) fn shell_variables(command: &str) -> HashMap<String, ShellVar> {
    let mut vars: HashMap<String, ShellVar> = HashMap::new();
    let mut set = |name: String, value: ShellVar| {
        if vars.contains_key(&name) {
            vars.insert(name, ShellVar::Unknown);
        } else {
            vars.insert(name, value);
        }
    };
    for caps in BASH_ASSIGN.captures_iter(command) {
        let name = caps[1].to_owned();
        let raw = &caps[2];
        let val = if MKTEMP_DIR.is_match(raw) {
            ShellVar::Temp
        } else if raw.starts_with('$') || raw.starts_with('`') {
            ShellVar::Unknown
        } else {
            ShellVar::Path(unquote(raw))
        };
        set(name, val);
    }
    for caps in PS_ASSIGN.captures_iter(command) {
        let name = caps[1].to_ascii_lowercase();
        let raw = &caps[2];
        let val = if NEW_TEMP_FILE.is_match(raw) {
            ShellVar::Unknown
        } else {
            ShellVar::Path(unquote(raw))
        };
        set(name, val);
    }
    vars
}

/// Lexical normalization matching Node's `path.resolve(s).replace(/\\/g, "/")`.
pub(crate) fn lexical_resolve(p: &str) -> String {
    let normalized = p.replace('\\', "/");
    let raw = Path::new(&normalized);
    let abs = if raw.is_absolute() || has_win_drive(&normalized) {
        PathBuf::from(&normalized)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(raw)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(pref) => out.push(pref.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    let s = out.to_string_lossy().replace('\\', "/");
    let s = if s.len() > 1 { s.trim_end_matches('/').to_owned() } else { s };
    // A drive's root stays `E:/`: trimmed to `E:` it reads as drive-relative (not absolute), and a delete of another
    // drive's root (`rd /s /q E:\`) then counted as a name inside the project.
    if s.len() == 2 && s.as_bytes()[1] == b':' && has_win_drive(&normalized) {
        return format!("{s}/");
    }
    s
}

pub(crate) fn is_abs_like(p: &str) -> bool {
    is_abs_like_on(p, cfg!(windows))
}

/// Whether `p` names a place outside any relative folder, by Node's rule for the platform (`path.isAbsolute`, as TS
/// judged it), plus a drive path and Git Bash's `/c/...` on either. Not Rust's `Path::is_absolute`: on Windows that
/// says `/var/lib/x` and `\Users\bob` are relative, so `rm -rf /var/lib/x` counted as a delete inside the project and
/// its destructive hard limit never fired. Every smart-approval path judgement uses this one rule.
pub(crate) fn is_abs_like_on(p: &str, windows: bool) -> bool {
    let rooted = if windows { super::node_path::win32_is_absolute(p) } else { super::node_path::posix_is_absolute(p) };
    rooted || is_git_bash_drive(p) || has_win_drive(p)
}

pub(crate) fn has_win_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

pub(crate) fn is_git_bash_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/'
}

fn normal(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    if cfg!(windows) {
        let b = s.as_bytes();
        if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
            let drive = b[1] as char;
            let rest = if b.len() > 3 { &s[3..] } else { "" };
            s = format!("{drive}:/{rest}");
        }
    }
    let resolved = lexical_resolve(&s);
    if cfg!(windows) {
        resolved.to_lowercase()
    } else {
        resolved
    }
}

fn temp_roots() -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let candidates: Vec<String> = [
        Some(std::env::temp_dir().to_string_lossy().into_owned()),
        std::env::var("TEMP").ok(),
        std::env::var("TMP").ok(),
        Some("/tmp".to_owned()),
        Some("/var/tmp".to_owned()),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect();
    for c in candidates {
        let n = normal(&c);
        if seen.insert(n.clone()) {
            roots.push(n);
        }
    }
    roots
}

/// Whether `path` (absolute) lies strictly inside a temporary folder. Absolute by the same rule as the hard limits
/// ([`is_abs_like`]): judged by Rust's rule, Git Bash's `/tmp/x` on Windows was "not absolute", so a scratch delete
/// there fell through to the outside-the-project check and was called destructive.
pub(crate) fn inside_temp(path: &str) -> bool {
    if path.is_empty() || !is_abs_like(path) {
        return false;
    }
    if path.split(['/', '\\']).any(|seg| seg == "..") {
        return false;
    }
    let p = normal(path);
    temp_roots().iter().any(|root| {
        let prefix = if root.ends_with('/') {
            root.clone()
        } else {
            format!("{root}/")
        };
        p.starts_with(&prefix) && p.len() > root.len() + 1
    })
}

/// A word with the command's own variables filled in: `"$PPM_HOME"`, `$S/out.txt`, `${S}\x`,
/// `$s\m7.csv`. `Temp` when it names a folder the command made with `mktemp -d` or something
/// inside it; `Text` otherwise; `None` when a variable in it is not known.
pub(crate) fn expand_word(word: &str, vars: &HashMap<String, ShellVar>) -> Option<ExpandedWord> {
    static REF_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)^\$(?:env:)?\{?([A-Za-z_][A-Za-z0-9_]*)\}?(.*)$").unwrap());
    if let Some(caps) = REF_RE.captures(word) {
        let name = &caps[1];
        let v = vars
            .get(name)
            .or_else(|| vars.get(&name.to_ascii_lowercase()))?;
        let rest = caps.get(2).map_or("", |m| m.as_str());
        if matches!(v, ShellVar::Unknown)
            || rest.contains('$')
            || rest.contains('`')
            || rest.contains("..")
        {
            return None;
        }
        return match v {
            ShellVar::Temp => {
                if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
                    Some(ExpandedWord::Temp)
                } else {
                    None
                }
            }
            ShellVar::Path(val) => Some(ExpandedWord::Text(format!("{val}{rest}"))),
            ShellVar::Unknown => None,
        };
    }
    if word.contains('$') || word.contains('`') {
        None
    } else {
        Some(ExpandedWord::Text(word.to_owned()))
    }
}
