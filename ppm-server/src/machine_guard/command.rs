//! A shell command line taken apart into the simple commands it runs, each with the directory it runs in.
//!
//! The guard reads what a command *does*, not what it looks like: wrappers that run another command are opened
//! (`cmd /c`, `powershell -Command` and `-EncodedCommand`, `bash -c`, `wsl`, `env`, `sudo`, `rustup run`,
//! `Invoke-Expression`, `Start-Process`), leading variable assignments are dropped (`CARGO_TARGET_DIR=… cargo …`), and a
//! `cd` earlier in the line moves the directory of the commands after it. A command hidden in a way this does not open
//! (a script file, a string built at run time) is not seen: the guard stops mistakes, it is not a sandbox.
use crate::memory_guard::heavy_gate::command_segments_quoted;
use std::path::{Path, PathBuf};

/// How deep wrappers are opened (`cmd /c "powershell -c \"bash -c …\""`).
const MAX_DEPTH: usize = 6;

/// One simple command: its words (program first, wrappers removed) and the directory it runs in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Simple {
    pub words: Vec<String>,
    pub dir: PathBuf,
    /// The variable assignments written in front of it (`DB=~/.ppm/ppm.db sqlite3 …`): their values are paths too.
    pub assigns: Vec<String>,
    /// Words of its line that were written wholly in quotes and never bare: a POSIX shell expands no glob in them.
    pub quoted: Vec<String>,
    /// Its quotes do not stop a wildcard: it runs in PowerShell (the PowerShell tool, or a `powershell -Command` wrapper),
    /// whose cmdlets expand wildcards in a quoted path too (`Get-Content '<folder>/ppm.d*'`), or in `cmd`, whose
    /// commands expand them themselves (`copy "<folder>\ppm.d*" x`).
    pub quotes_keep_globs: bool,
}

impl Simple {
    /// Whether a `*` or `[` in `word` is text because of its quotes: it was written wholly in quotes with nothing the
    /// shell still expands (and nowhere bare in the same line), in a shell whose quotes stop a wildcard.
    pub(crate) fn is_quoted(&self, word: &str) -> bool {
        !self.quotes_keep_globs && self.quoted.iter().any(|q| q == word)
    }
}

/// A program's own name: last path part, lowercased, without `.exe`/`.cmd`/`.bat`/`.ps1` or group parentheses.
pub(crate) fn program_name(word: &str) -> String {
    let lower = word.to_ascii_lowercase();
    let lower = lower.trim_start_matches(['(', '{']).trim_end_matches([')', '}']);
    let base = lower.rsplit(['/', '\\']).next().unwrap_or("");
    for ext in [".exe", ".cmd", ".bat", ".ps1", ".com"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    base.to_owned()
}

/// `NAME=value` (shell) or `$env:NAME=value` (PowerShell) written in front of a command.
fn is_assignment(word: &str) -> bool {
    if crate::ascii_prefix::starts_with_ignore_ascii_case(word, "$env:") && word.len() > 5 && word.contains('=') {
        return true;
    }
    let Some((name, _)) = word.split_once('=') else { return false };
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Every simple command `command` runs, in order, starting in `cwd`.
#[cfg(test)]
pub(crate) fn simple_commands(command: &str, cwd: &Path, home: Option<&Path>) -> Vec<Simple> {
    simple_commands_in(command, cwd, home, false)
}

/// `simple_commands` of a line written for PowerShell when `powershell` (the PowerShell tool's command): its quotes do
/// not stop a wildcard.
pub(crate) fn simple_commands_in(command: &str, cwd: &Path, home: Option<&Path>, powershell: bool) -> Vec<Simple> {
    let mut out = Vec::new();
    let mut dir = cwd.to_path_buf();
    expand(command, &mut dir, home, 0, powershell, &mut out);
    out
}

fn expand(command: &str, dir: &mut PathBuf, home: Option<&Path>, depth: usize, ps: bool, out: &mut Vec<Simple>) {
    if depth > MAX_DEPTH {
        return;
    }
    for segment in command_segments_quoted(command) {
        // A text both quoted and bare somewhere in the line counts as bare: the bare one may be a glob.
        let mut quoted: Vec<String> = Vec::new();
        for (word, is_quoted) in &segment {
            if *is_quoted && !segment.iter().any(|(w, q)| !q && w == word) && !quoted.contains(word) {
                quoted.push(word.clone());
            }
        }
        // `a & b` in cmd and a lone `&` in PowerShell's call operator: both separate or prefix commands.
        let mut current: Vec<String> = Vec::new();
        for (word, _) in segment {
            if word == "&" {
                if !current.is_empty() {
                    one(std::mem::take(&mut current), &quoted, dir, home, depth, ps, out);
                }
                continue;
            }
            current.push(word);
        }
        if !current.is_empty() {
            one(current, &quoted, dir, home, depth, ps, out);
        }
    }
}

/// The words after the flag that takes the script (`-c`, `/c`, `-Command`), joined back into a line.
fn rest_after(words: &[String], is_flag: impl Fn(&str) -> bool) -> Option<String> {
    let at = words.iter().position(|w| is_flag(w))?;
    let rest = &words[at + 1..];
    line_of(rest)
}

/// Words that make up a script: one quoted word is the whole script (`cmd /c "cd x && cargo build"`), several are
/// joined back into a line.
fn line_of(rest: &[String]) -> Option<String> {
    match rest {
        [] => None,
        [one] => Some(one.clone()),
        _ => Some(join_words(rest)),
    }
}

/// Words joined back into one line; a word with a space in it is quoted again so it stays one word.
pub(crate) fn join_words(words: &[String]) -> String {
    words
        .iter()
        .map(|w| if w.contains(char::is_whitespace) && !w.contains('"') { format!("\"{w}\"") } else { w.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// PowerShell's `-EncodedCommand`: base64 of UTF-16LE text.
fn decode_encoded_command(b64: &str) -> Option<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16(&units).ok()
}

#[allow(clippy::too_many_arguments)]
fn one(mut words: Vec<String>, quoted: &[String], dir: &mut PathBuf, home: Option<&Path>, depth: usize, ps: bool, out: &mut Vec<Simple>) {
    // A group's parentheses or braces stuck to the first and last word.
    if let Some(first) = words.first_mut() {
        *first = first.trim_start_matches(['(', '{']).to_owned();
    }
    if let Some(last) = words.last_mut() {
        *last = last.trim_end_matches([')', '}']).to_owned();
    }
    words.retain(|w| !w.is_empty());
    let mut assigns = Vec::new();
    loop {
        while words.first().is_some_and(|w| is_assignment(w) || w == "." || w == "!") {
            let first = words.remove(0);
            // `X=$(mktemp -d) cargo …`: the substitution's own words belong to the assignment.
            if first.contains("$(") && !first.contains(')') {
                while !words.is_empty() {
                    let part = words.remove(0);
                    if part.contains(')') {
                        break;
                    }
                }
            }
            assigns.push(first);
        }
        let Some(first) = words.first() else { return };
        let program = program_name(first);
        match program.as_str() {
            "env" => {
                words.remove(0);
                while let Some(w) = words.first() {
                    if w == "-u" || w == "--unset" {
                        words.drain(..2.min(words.len()));
                    } else if w.starts_with('-') || is_assignment(w) {
                        words.remove(0);
                    } else {
                        break;
                    }
                }
            }
            "sudo" | "doas" | "nice" | "nohup" | "time" | "exec" | "command" | "call" | "builtin" | "stdbuf" | "start" => {
                words.remove(0);
                while words.first().is_some_and(|w| w.starts_with('-') || (program == "start" && w.starts_with('/'))) {
                    words.remove(0);
                }
            }
            "timeout" | "gtimeout" => {
                words.remove(0);
                while words.first().is_some_and(|w| w.starts_with('-')) {
                    words.remove(0);
                }
                if !words.is_empty() {
                    words.remove(0); // the duration
                }
            }
            "rustup" if words.get(1).is_some_and(|w| w == "run") && words.len() > 3 => {
                words.drain(..3); // `rustup run <toolchain>`
            }
            "cmd" => {
                if let Some(line) = rest_after(&words, |w| matches!(w.to_ascii_lowercase().as_str(), "/c" | "/k" | "/r")) {
                    expand(&line, dir, home, depth + 1, true, out);
                }
                return;
            }
            "powershell" | "pwsh" => {
                if let Some(at) = words.iter().position(|w| {
                    let l = w.to_ascii_lowercase();
                    l == "-e" || l == "-ec" || (l.len() > 3 && "-encodedcommand".starts_with(&l))
                }) {
                    if let Some(text) = words.get(at + 1).and_then(|b| decode_encoded_command(b)) {
                        expand(&text, dir, home, depth + 1, true, out);
                    }
                    return;
                }
                let line = rest_after(&words, |w| {
                    let l = w.to_ascii_lowercase();
                    l == "-c" || (l.len() > 2 && "-command".starts_with(&l))
                })
                .or_else(|| {
                    // `powershell cargo check`: no flag, the rest is the command.
                    let rest: Vec<String> = words[1..].iter().skip_while(|w| w.starts_with('-')).cloned().collect();
                    line_of(&rest)
                });
                if let Some(line) = line {
                    expand(&line, dir, home, depth + 1, true, out);
                }
                return;
            }
            "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => {
                // `-c`, `-lc`, `-ic`, `-xc`: any short flag group holding `c`.
                if let Some(line) = words.iter().position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c')).and_then(|at| words.get(at + 1).cloned()) {
                    expand(&line, dir, home, depth + 1, false, out);
                }
                return;
            }
            "wsl" => {
                let rest: Vec<String> = words[1..]
                    .iter()
                    .skip_while(|w| w.starts_with('-') && w.as_str() != "--")
                    .skip_while(|w| w.as_str() == "--")
                    .cloned()
                    .collect();
                if let Some(line) = line_of(&rest) {
                    expand(&line, dir, home, depth + 1, false, out);
                }
                return;
            }
            "invoke-expression" | "iex" => {
                let rest: Vec<String> = words[1..].iter().filter(|w| !w.eq_ignore_ascii_case("-command")).cloned().collect();
                if !rest.is_empty() {
                    expand(&rest.join(" "), dir, home, depth + 1, true, out);
                }
                return;
            }
            "start-process" | "saps" => {
                let value = |names: &[&str]| -> Option<String> {
                    let at = words.iter().position(|w| names.iter().any(|n| w.eq_ignore_ascii_case(n)))?;
                    words.get(at + 1).cloned()
                };
                let positional: Vec<String> = {
                    let mut list = Vec::new();
                    let mut i = 1;
                    while i < words.len() {
                        if words[i].starts_with('-') {
                            i += 2;
                        } else {
                            list.push(words[i].clone());
                            i += 1;
                        }
                    }
                    list
                };
                let file = value(&["-filepath", "-path"]).or_else(|| positional.first().cloned());
                let args = value(&["-argumentlist", "-args"]).or_else(|| positional.get(1).cloned());
                let mut start_dir = dir.clone();
                if let Some(wd) = value(&["-workingdirectory"]) {
                    start_dir = super::paths::join(dir, &wd, home);
                }
                if let Some(file) = file {
                    let line = format!("{} {}", join_words(&[file]), args.unwrap_or_default());
                    expand(&line, &mut start_dir, home, depth + 1, ps, out);
                }
                return;
            }
            "cd" | "chdir" | "pushd" | "set-location" | "sl" | "push-location" => {
                let target = words[1..]
                    .iter()
                    .find(|w| !w.starts_with('-') && !w.eq_ignore_ascii_case("/d"))
                    .cloned();
                *dir = match target {
                    Some(t) => super::paths::join(dir, &t, home),
                    None => home.map(Path::to_path_buf).unwrap_or_else(|| dir.clone()),
                };
                return;
            }
            _ => {
                out.push(Simple { words, dir: dir.clone(), assigns, quoted: quoted.to_vec(), quotes_keep_globs: ps });
                return;
            }
        }
        if words.is_empty() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accented letters, emoji and CJK straddling byte 5 of a word (`$env:` is 5 bytes) must not panic the guard.
    #[test]
    fn a_word_with_a_multibyte_character_across_byte_five_is_no_assignment() {
        assert!(!is_assignment("abcdế"));
        assert!(!is_assignment("tiếng"));
        assert!(!is_assignment("ab😀cd"));
        assert!(!is_assignment("abc中文"));
        assert!(!is_assignment("lệnh=1"));
        assert!(is_assignment("$ENV:X=1"));
        assert!(is_assignment("$env:CARGO_TARGET_DIR=D:\\t"));
        assert!(!is_assignment("$env:"));
        assert_eq!(programs("echo abcdế tiếng Việt"), ["echo abcdế tiếng Việt"]);
        assert_eq!(programs("cd /w && cargo check -- \"đường dẫn ế\" 😀"), ["cargo check -- đường dẫn ế 😀"]);
        assert_eq!(programs("ế😀中文=1 cargo check"), ["ế😀中文=1 cargo check"]);
    }

    fn programs(command: &str) -> Vec<String> {
        simple_commands(command, Path::new("/w"), Some(Path::new("/home/u"))).into_iter().map(|s| s.words.join(" ")).collect()
    }

    #[test]
    fn wrappers_are_opened_and_assignments_dropped() {
        assert_eq!(programs("CARGO_TARGET_DIR=/t RUST_MIN_STACK=1 cargo check"), ["cargo check"]);
        assert_eq!(programs("env -u X A=1 cargo test"), ["cargo test"]);
        assert_eq!(programs("cmd /c \"cd x && cargo build\""), ["cargo build"]);
        assert_eq!(programs("cmd.exe /C cargo clippy"), ["cargo clippy"]);
        assert_eq!(programs("powershell -NoProfile -Command \"cargo check\""), ["cargo check"]);
        assert_eq!(programs("bash -lc 'sudo nice cargo +1.100.1 test'"), ["cargo +1.100.1 test"]);
        assert_eq!(programs("& 'C:\\Users\\u\\.cargo\\bin\\cargo.exe' check"), ["C:\\Users\\u\\.cargo\\bin\\cargo.exe check"]);
        assert_eq!(programs("rustup run stable cargo check"), ["cargo check"]);
        assert_eq!(programs("Start-Process cargo -ArgumentList 'check -q'"), ["cargo check -q"]);
        assert_eq!(programs("iex 'cargo check'"), ["cargo check"]);
        assert_eq!(programs("timeout 60 cargo test"), ["cargo test"]);
    }

    #[test]
    fn an_encoded_powershell_command_is_decoded() {
        use base64::Engine;
        let utf16: Vec<u8> = "cargo check".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode(utf16);
        assert_eq!(programs(&format!("powershell -enc {b64}")), ["cargo check"]);
        assert_eq!(programs(&format!("pwsh -EncodedCommand {b64}")), ["cargo check"]);
    }

    #[test]
    fn a_cd_moves_the_commands_after_it() {
        let all = simple_commands("cd ppm-server && cargo check; cd; ls", Path::new("/w"), Some(Path::new("/home/u")));
        assert_eq!(all[0].dir, PathBuf::from("/w/ppm-server"));
        assert_eq!(all[1].dir, PathBuf::from("/home/u"));
        let ps = simple_commands("Set-Location -Path D:\\x\\ppm-server; cargo test", Path::new("C:/w"), None);
        assert_eq!(super::super::paths::norm(&ps[0].dir), "d:/x/ppm-server");
        let cmd = simple_commands("cd /d D:\\y & cargo test", Path::new("C:/w"), None);
        assert_eq!(super::super::paths::norm(&cmd[0].dir), "d:/y");
    }
}
