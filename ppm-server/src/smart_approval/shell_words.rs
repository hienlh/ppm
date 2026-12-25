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

/// What a PowerShell assignment's left side looks like: a variable, or a hashtable key.
static PS_ASSIGN_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\$[\w:{}.]+|[A-Za-z_]\w*)$").unwrap());
static PS_ASSIGN_OP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([-+*/%]|\?\?)?=$").unwrap());
static PS_GLUED_ASSIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\$[\w:{}.]+|[A-Za-z_]\w*)=(.*)$").unwrap());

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
    let ps = dialect == Dialect::PowerShell;
    // PowerShell `{` opened inside the current word (`${env:X}`, `@{a=1}`) and not yet closed.
    let mut word_braces = 0usize;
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
            let unwrapped = unwrap_in(std::mem::take(words), dialect);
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
            } else if ps && q == '"' && ch == '`' && i + 1 < chars.len() {
                // Inside "...", PowerShell's backtick escapes the next character.
                i += 1;
                word.push(chars[i]);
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
        if ps && ch == '`' {
            // PowerShell's escape: `` Re`move-Item `` is `Remove-Item`; a backtick before a line end continues the line.
            match chars.get(i + 1) {
                Some('\r') => i += if chars.get(i + 2) == Some(&'\n') { 3 } else { 2 },
                Some('\n') => i += 2,
                Some(&next) => {
                    word.push(next);
                    in_word = true;
                    i += 2;
                }
                None => i += 1,
            }
            continue;
        }
        if escapes && ch == '\\' && i + 1 < chars.len() {
            i += 1;
            word.push(chars[i]);
            in_word = true;
            i += 1;
            continue;
        }
        if ps && ch == '{' {
            // A script block's `{` starts the commands inside it (`if (…) { Remove-Item … }`,
            // `ForEach-Object { … }`, `try { … }`); so does a hashtable's `@{`, whose values run commands
            // (`@{ x = Remove-Item … }`). `${…}` stays one word.
            if word.ends_with('$') {
                word.push(ch);
                word_braces += 1;
            } else {
                if word.ends_with('@') {
                    word.pop();
                    in_word = !word.is_empty();
                }
                end_command(&mut out, &mut words, &mut word, &mut in_word);
                word_braces = 0;
            }
            i += 1;
            continue;
        }
        if ps && ch == '}' {
            if word_braces > 0 {
                word.push(ch);
                word_braces -= 1;
            } else {
                end_command(&mut out, &mut words, &mut word, &mut in_word);
            }
            i += 1;
            continue;
        }
        if cmd && matches!(ch, ',' | ';' | '=') {
            // cmd reads `,` `;` `=` outside quotes as blanks: `rd,/s,/q,C:\x` is `rd /s /q C:\x`.
            end_word(&mut words, &mut word, &mut in_word);
            i += 1;
            continue;
        }
        if matches!(ch, ';' | '|' | '&' | '\n' | '\r' | '(' | ')') {
            end_command(&mut out, &mut words, &mut word, &mut in_word);
            word_braces = 0;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            end_word(&mut words, &mut word, &mut in_word);
            word_braces = 0;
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

/// Bash words that open or continue a compound command; the command they lead to is the next word, so
/// `if [ -d /opt/app ]; then rm -rf /opt/app; fi` judges `rm -rf /opt/app`.
const BASH_KEYWORDS: [&str; 9] = ["then", "do", "else", "elif", "if", "while", "until", "!", "{"];

/// Drops what leads up to a simple command's program (env assignments, wrappers such as `sudo`, bash's
/// `then`/`do`/…, PowerShell's `try`/`catch`/`else`/…, cmd's `@`, `call`, `do` and `else`) and reduces the
/// program to its base name. For cmd,
/// `rd/s/q` is `rd /s /q`: cmd ends a command's name at `/`.
pub(crate) fn unwrap_in(mut words: Vec<String>, dialect: Dialect) -> Vec<String> {
    let mut i = 0usize;
    while i < words.len() {
        if dialect == Dialect::Cmd {
            // `@` only hides the command's echo.
            let bare = words[i].trim_start_matches('@').to_owned();
            if bare.len() != words[i].len() {
                if bare.is_empty() {
                    i += 1;
                    continue;
                }
                words[i] = bare;
            }
            if matches!(words[i].to_ascii_lowercase().as_str(), "call" | "do" | "else") {
                i += 1;
                continue;
            }
        }
        if dialect == Dialect::Bash && words[i] == "function" {
            // `function f { rm …; }`: the name, then `{`, lead to the body.
            i += 2;
            continue;
        }
        if dialect == Dialect::PowerShell {
            // `$r = Remove-Item …` and a hashtable entry `x = Remove-Item …` run the command on the right.
            if PS_ASSIGN_TARGET.is_match(&words[i]) && words.get(i + 1).is_some_and(|w| PS_ASSIGN_OP.is_match(w)) {
                i += 2;
                continue;
            }
            if let Some(rhs) = PS_GLUED_ASSIGN.captures(&words[i]).map(|c| c[1].to_owned()) {
                if rhs.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    words[i] = rhs;
                } else {
                    i += 1;
                }
                continue;
            }
        }
        if dialect == Dialect::Bash && BASH_KEYWORDS.contains(&words[i].as_str()) {
            i += 1;
            continue;
        }
        if dialect == Dialect::PowerShell
            && matches!(
                words[i].to_ascii_lowercase().as_str(),
                "try" | "finally" | "else" | "elseif" | "do" | "catch"
            )
        {
            i += 1;
            continue;
        }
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
    let mut rest: Vec<String> = words.into_iter().skip(i).collect();
    if dialect == Dialect::Cmd {
        split_cmd_name_switches(&mut rest);
    }
    rest.into_iter()
        .enumerate()
        .map(|(n, w)| if n == 0 { base_name(&w) } else { w })
        .collect()
}

/// cmd ends a command's name at `/`: `rd/s/q x` is `rd /s /q x`. Only a plain name is split, so a program
/// path such as `C:/tools/x.exe` or `./x` is left whole.
fn split_cmd_name_switches(words: &mut Vec<String>) {
    let Some(first) = words.first() else {
        return;
    };
    let Some(slash) = first.find('/') else {
        return;
    };
    let name = &first[..slash];
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !plain {
        return;
    }
    let mut parts: Vec<String> = vec![name.to_owned()];
    parts.extend(first[slash + 1..].split('/').filter(|s| !s.is_empty()).map(|s| format!("/{s}")));
    let _ = words.splice(0..1, parts);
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
