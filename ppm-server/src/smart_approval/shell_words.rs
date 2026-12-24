//! Shell command splitter for hard-limit rules.
//! Exact port of `src/services/smart-approval/shell-words.ts` (TS `76b70b9d1`).

use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

static WRAPPERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "sudo", "env", "time", "nohup", "nice", "exec", "command", "npx", "bunx", "pnpx", "doas",
        "stdbuf",
    ])
});

static ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());

/// Which shell's quoting a command string follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// `'` and `"` quote; `\` escapes (inside `"` only before `$`, `` ` ``, `"`, `\` and a newline).
    Bash,
    /// `'` and `"` quote; `\` is a path separator, never an escape.
    PowerShell,
    /// cmd.exe: only `"` quotes and `'` is an ordinary character; `^` outside quotes escapes the next
    /// character and is dropped; `\` is a path separator.
    Cmd,
}

/// Splits a command string into simple commands and their words, honoring quotes and (for bash)
/// backslash escapes, and dropping wrappers/leading env assignments.
pub(crate) fn simple_commands(command: &str, powershell: bool) -> Vec<Vec<String>> {
    simple_commands_in(command, if powershell { Dialect::PowerShell } else { Dialect::Bash })
}

/// [`simple_commands`] for a given shell's quoting. cmd gets its own: split by bash's or PowerShell's
/// rules, `cmd /c "echo Don't & rd /s /q C:\x"` opened a quote at `'` that cmd never sees, hiding the
/// delete behind it, and `r^d` / `C^:\x` hid the program or the drive.
pub(crate) fn simple_commands_in(command: &str, dialect: Dialect) -> Vec<Vec<String>> {
    let escapes = dialect == Dialect::Bash;
    let cmd = dialect == Dialect::Cmd;
    let chars: Vec<char> = command.chars().collect();
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;

    let end_word = |words: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
        }
        *in_word = false;
    };
    let end_command = |out: &mut Vec<Vec<String>>,
                       words: &mut Vec<String>,
                       word: &mut String,
                       in_word: &mut bool| {
        end_word(words, word, in_word);
        if !words.is_empty() {
            let unwrapped = unwrap(std::mem::take(words));
            if !unwrapped.is_empty() {
                out.push(unwrapped);
            }
        }
    };

    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if escapes
                && ch == '\\'
                && q == '"'
                && matches!(chars.get(i + 1), Some('$' | '`' | '"' | '\\' | '\n'))
            {
                // Inside "...", bash drops `\` only before `$`, `` ` ``, `"`, `\` and a newline; anywhere else it
                // stays, so `rm -rf "C:\Users\bob"` deletes `C:\Users\bob`, not `C:Usersbob`.
                i += 1;
                if chars[i] != '\n' {
                    word.push(chars[i]);
                }
            } else {
                word.push(ch);
            }
            i += 1;
            continue;
        }
        if ch == '"' || (ch == '\'' && !cmd) {
            quote = Some(ch);
            in_word = true;
            i += 1;
            continue;
        }
        if cmd && ch == '^' {
            // `^x` is `x`; `^` before a newline joins the lines; a trailing `^` is dropped.
            if let Some(&next) = chars.get(i + 1) {
                if next != '\n' && next != '\r' {
                    word.push(next);
                    in_word = true;
                }
            }
            i += 2;
            continue;
        }
        if escapes && ch == '\\' && i + 1 < chars.len() {
            i += 1;
            word.push(chars[i]);
            in_word = true;
            i += 1;
            continue;
        }
        if matches!(ch, ';' | '|' | '&' | '\n' | '\r' | '(' | ')') {
            end_command(&mut out, &mut words, &mut word, &mut in_word);
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            end_word(&mut words, &mut word, &mut in_word);
            i += 1;
            continue;
        }
        word.push(ch);
        in_word = true;
        i += 1;
    }
    end_command(&mut out, &mut words, &mut word, &mut in_word);
    out
}

fn unwrap(words: Vec<String>) -> Vec<String> {
    let mut i = 0usize;
    while i < words.len() {
        let w = &words[i];
        if ASSIGNMENT.is_match(w) {
            i += 1;
            continue;
        }
        if WRAPPERS.contains(base_name(w).as_str()) {
            i += 1;
            while i < words.len() && words[i].starts_with('-') {
                let takes_val = matches!(words[i].as_str(), "-u" | "-n" | "-g");
                i += if takes_val { 2 } else { 1 };
            }
            continue;
        }
        break;
    }
    words
        .into_iter()
        .skip(i)
        .enumerate()
        .map(|(n, w)| if n == 0 { base_name(&w) } else { w })
        .collect()
}

/// `/usr/bin/rm` and `C:\tools\gh.exe` are `rm` and `gh`.
pub(crate) fn base_name(word: &str) -> String {
    let last = word.rsplit(['/', '\\']).next().unwrap_or(word);
    // `/\.(exe|cmd|bat|ps1)$/i` folds ASCII only (no `u` flag), and the whole name is lowered after.
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if last.len() >= ext.len()
            && last.is_char_boundary(last.len() - ext.len())
            && last[last.len() - ext.len()..].eq_ignore_ascii_case(ext)
        {
            return last[..last.len() - ext.len()].to_lowercase();
        }
    }
    last.to_lowercase()
}
