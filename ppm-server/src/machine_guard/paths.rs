//! Paths as a command writes them, made comparable: `~`, `$HOME`, `$env:USERPROFILE`, `%USERPROFILE%` and PPM's own
//! data-folder variables expanded, Git Bash's `/c/…` read as `c:/…`, separators and case made one, `..` folded.
//! Compared as text: a guard that has to answer before the command runs never touches the disk for this.
use std::path::{Path, PathBuf};

/// Variables that name the user's home folder.
const HOME_VARS: &[&str] = &["HOME", "USERPROFILE"];
/// Variables a live PPM sets in every chat's environment to its own data folder.
pub(crate) const PPM_HOME_VARS: &[&str] = &["PPM_RS_HOME", "PPM_HOME", "PPM_LIVE_HOME"];

/// A path as comparable text: forward slashes, lowercase, `.` and `..` folded, no trailing slash.
pub(crate) fn norm(path: &Path) -> String {
    norm_str(&path.to_string_lossy())
}

/// Git Bash and MSYS spell `C:\x` as `/c/x`: that spelling as a drive path, when `text` (normalized) is one.
pub(crate) fn git_bash_drive(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    (bytes.len() >= 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && (bytes.len() == 2 || bytes[2] == b'/'))
        .then(|| format!("{}:{}", &text[1..2], &text[2..]))
}

pub(crate) fn norm_str(raw: &str) -> String {
    let mut text = raw.replace('\\', "/").to_lowercase();
    // On Windows a `/c/x` is always a drive path (elsewhere `/w/x` is just a folder).
    if cfg!(windows) {
        if let Some(drive) = git_bash_drive(&text) {
            text = drive;
        }
    }
    let (prefix, rest) = match text.find(':') {
        Some(1) => (text[..2].to_owned(), text[2..].to_owned()),
        _ => (String::new(), text.clone()),
    };
    let absolute = rest.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            p => parts.push(p),
        }
    }
    let joined = parts.join("/");
    if absolute || !prefix.is_empty() {
        format!("{prefix}/{joined}")
    } else {
        joined
    }
}

fn is_absolute(text: &str) -> bool {
    let t = text.replace('\\', "/");
    t.starts_with('/') || (t.len() >= 2 && t.as_bytes()[1] == b':' && t.as_bytes()[0].is_ascii_alphabetic())
}

/// `target` resolved against `dir` the way `cd` does (`~` and home variables expanded); unknown variables are left in.
pub(crate) fn join(dir: &Path, target: &str, home: Option<&Path>) -> PathBuf {
    let expanded = expand(target, home, None).unwrap_or_else(|| target.to_owned());
    if is_absolute(&expanded) {
        PathBuf::from(norm_str(&expanded))
    } else {
        PathBuf::from(norm_str(&format!("{}/{}", dir.to_string_lossy(), expanded)))
    }
}

/// `raw` with the variables this guard knows expanded. `None` when it holds a variable it cannot know (a scratch
/// `$PPM_HOME` the command set itself, `$TMP`): such a path is not judged.
pub(crate) fn expand(raw: &str, home: Option<&Path>, ppm_data: Option<&Path>) -> Option<String> {
    let mut text = raw.to_owned();
    if let Some(home) = home.map(|h| h.to_string_lossy().into_owned()) {
        if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
            text = format!("{home}{}", &text[1..]);
        }
        for var in HOME_VARS {
            text = replace_var(&text, var, &home);
        }
    }
    if let Some(data) = ppm_data.map(|d| d.to_string_lossy().into_owned()) {
        for var in PPM_HOME_VARS {
            text = replace_var(&text, var, &data);
        }
    }
    // Anything still looking like a variable is unknown.
    let unknown = text.contains('$') || text.matches('%').count() >= 2 || text.starts_with('~');
    (!unknown).then_some(text)
}

/// Replaces `$VAR`, `${VAR}`, `$env:VAR` and `%VAR%` (any case) with `value`.
fn replace_var(text: &str, var: &str, value: &str) -> String {
    let mut out = text.to_owned();
    for form in [format!("${{{var}}}"), format!("$env:{var}"), format!("%{var}%"), format!("${var}")] {
        loop {
            let lower = out.to_lowercase();
            let Some(at) = lower.find(&form.to_lowercase()) else { break };
            let end = at + form.len();
            // `$HOMEPATH` is not `$HOME`: the name must end where the form ends.
            if form.starts_with('$') && !form.ends_with('}') {
                if out[end..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    break;
                }
            }
            out.replace_range(at..end, value);
        }
    }
    out
}

/// The path-like pieces of one word: split at the characters no path holds here, a SQLite `file:` URI unwrapped.
pub(crate) fn candidates(word: &str) -> Vec<String> {
    word.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ';' | '|' | '<' | '>' | '(' | ')' | ',' | '='))
        .filter(|p| !p.is_empty())
        .map(|p| {
            let p = p.trim_end_matches(['.', ':']);
            match p.strip_prefix("file:") {
                Some(uri) => {
                    let uri = uri.split('?').next().unwrap_or("");
                    let uri = uri.trim_start_matches("///").trim_start_matches("//");
                    // `file:///C:/x` keeps its drive, `file:///home/x` its leading slash.
                    if uri.as_bytes().get(1) == Some(&b':') { uri.to_owned() } else if p.starts_with("file:/") { format!("/{uri}") } else { uri.to_owned() }
                }
                None => p.to_owned(),
            }
        })
        .filter(|p| !p.is_empty())
        .collect()
}

/// Resolves a candidate against `dir`, or `None` when it holds a variable this guard cannot know.
pub(crate) fn resolve(candidate: &str, dir: &Path, home: Option<&Path>, ppm_data: Option<&Path>) -> Option<String> {
    let expanded = expand(candidate, home, ppm_data)?;
    Some(if is_absolute(&expanded) {
        norm_str(&expanded)
    } else {
        norm_str(&format!("{}/{}", dir.to_string_lossy(), expanded))
    })
}

/// `path` is `root` or lies under it (both normalized).
pub(crate) fn within(path: &str, root: &str) -> bool {
    !root.is_empty() && (path == root || path.starts_with(&format!("{root}/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_compare_across_spellings() {
        assert_eq!(norm_str("C:\\Users\\PC\\.ppm\\ppm.db"), "c:/users/pc/.ppm/ppm.db");
        assert_eq!(git_bash_drive(&norm_str("/c/Users/PC/./x/../.ppm/ppm.db")).unwrap(), "c:/users/pc/.ppm/ppm.db");
        assert_eq!(git_bash_drive("/work/x"), None);
        assert_eq!(norm_str("/home/u/a/../.ppm-rs/"), "/home/u/.ppm-rs");
        assert!(within("c:/users/pc/.ppm/ppm.db", "c:/users/pc/.ppm"));
        assert!(!within("c:/users/pc/.ppm-rs/x", "c:/users/pc/.ppm"));
    }

    #[test]
    fn known_variables_expand_and_unknown_ones_are_not_judged() {
        let home = Some(Path::new("C:/Users/PC"));
        let data = Some(Path::new("C:/Users/PC/.ppm-rs"));
        assert_eq!(expand("~/.ppm/ppm.db", home, data).unwrap(), "C:/Users/PC/.ppm/ppm.db");
        assert_eq!(expand("$env:USERPROFILE\\.ppm\\ppm.db", home, data).unwrap(), "C:/Users/PC\\.ppm\\ppm.db");
        assert_eq!(expand("%USERPROFILE%\\.ppm", home, data).unwrap(), "C:/Users/PC\\.ppm");
        assert_eq!(expand("${HOME}/.ppm", home, data).unwrap(), "C:/Users/PC/.ppm");
        assert_eq!(expand("$PPM_RS_HOME/ppm-rs.db", home, data).unwrap(), "C:/Users/PC/.ppm-rs/ppm-rs.db");
        assert_eq!(expand("$HOMEPATH/x", home, data), None, "$HOMEPATH is not $HOME");
        assert_eq!(expand("$TMP/ppm.db", home, data), None);
    }

    #[test]
    fn a_word_gives_its_path_like_pieces() {
        assert_eq!(candidates("--db=~/.ppm/ppm.db"), ["--db", "~/.ppm/ppm.db"]);
        assert_eq!(candidates("file:///C:/Users/PC/.ppm/ppm.db?mode=ro"), ["C:/Users/PC/.ppm/ppm.db", "ro"]);
        assert_eq!(candidates("sqlite3.connect(r'C:\\x\\ppm.db')"), ["sqlite3.connect", "r", "C:\\x\\ppm.db"]);
    }
}
