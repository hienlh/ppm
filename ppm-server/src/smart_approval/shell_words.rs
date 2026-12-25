//! Shell command splitter for hard-limit rules.
//! Exact port of `src/services/smart-approval/shell-words.ts` (TS `76b70b9d1`).

use super::shell_groups::{
    find_backtick_close, find_close, heredoc_at, is_marker, skip_heredoc, GROUP_WORD, MARK_CLOSE, MARK_OPEN_INLINE, MARK_OPEN_SUBSHELL,
    MARK_TOO_DEEP, MAX_GROUP_DEPTH,
};
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

static WRAPPERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "sudo", "env", "time", "nohup", "nice", "exec", "command", "npx", "bunx", "pnpx", "doas",
        "stdbuf", "wsl", "conhost",
    ])
});

static ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());

/// What a PowerShell assignment's left side looks like: a variable, or a hashtable key.
static PS_ASSIGN_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\$[\w:{}.]+|[A-Za-z_]\w*)$").unwrap());
static PS_ASSIGN_OP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([-+*/%]|\?\?)?=$").unwrap());
/// A PowerShell variable as an assignment's left side, outside a hashtable.
static PS_VAR_TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\$[\w:{}.]+$").unwrap());
static PS_GLUED_VAR_ASSIGN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\$[\w:{}.]+=(.*)$").unwrap());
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
    split_commands(command, dialect).into_iter().filter(|c| !is_marker(c)).collect()
}

/// [`simple_commands_in`] with the group markers of [`super::shell_groups`] kept, for the hard limits.
pub(crate) fn split_commands(command: &str, dialect: Dialect) -> Vec<Vec<String>> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    split_into(&chars, dialect, false, 0, &mut out);
    out
}

/// Splits `chars` into `out`. `hashtable`: the text is a PowerShell hashtable's body, whose `key = value` entries run
/// the command on the right. `depth`: how many groups deep this text is.
fn split_into(chars: &[char], dialect: Dialect, hashtable: bool, depth: usize, out: &mut Vec<Vec<String>>) {
    if depth > MAX_GROUP_DEPTH {
        out.push(vec![MARK_TOO_DEEP.to_owned()]);
        return;
    }
    let escapes = dialect == Dialect::Bash;
    let cmd = dialect == Dialect::Cmd;
    let ps = dialect == Dialect::PowerShell;
    // PowerShell `{` opened inside the current word (`${env:X}`) and not yet closed.
    let mut word_braces = 0usize;
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    // Bash heredocs opened on the current line; their bodies follow the line and are text, not commands.
    let mut heredocs: Vec<(String, bool)> = Vec::new();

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
            let unwrapped = unwrap_with(std::mem::take(words), dialect, hashtable);
            if !unwrapped.is_empty() {
                out.push(unwrapped);
            }
        }
    };
    // The commands of the group `chars[from..to]`, between markers. A bash subshell's folder changes stay inside it.
    let group = |out: &mut Vec<Vec<String>>, from: usize, to: usize, subshell: bool, table: bool| {
        out.push(vec![if subshell { MARK_OPEN_SUBSHELL } else { MARK_OPEN_INLINE }.to_owned()]);
        split_into(&chars[from..to], dialect, table, depth + 1, out);
        out.push(vec![MARK_CLOSE.to_owned()]);
    };

    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if q == '"' && !cmd && ((ch == '$' && chars.get(i + 1) == Some(&'(')) || (escapes && ch == '`')) {
                // `"…$(cmd)…"` and bash's `"…`cmd`…"` run the command inside the quotes.
                let (open, close) = if ch == '$' {
                    (i + 1, find_close(chars, i + 1, dialect))
                } else {
                    (i, find_backtick_close(chars, i))
                };
                let end = close.unwrap_or(chars.len());
                group(out, open + 1, end, escapes, false);
                word.push_str(GROUP_WORD);
                i = end + 1;
                continue;
            }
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
        if escapes {
            if let Some((delim, strip, next)) = heredoc_at(chars, i) {
                end_word(&mut words, &mut word, &mut in_word);
                heredocs.push((delim, strip));
                i = next;
                continue;
            }
            if ch == '\n' && !heredocs.is_empty() {
                end_command(out, &mut words, &mut word, &mut in_word);
                for (delim, strip) in std::mem::take(&mut heredocs) {
                    i = skip_heredoc(chars, i, &delim, strip);
                }
                continue;
            }
        }
        if escapes && ch == '`' {
            // Bash's `` `cmd` ``: the command runs, and its output stands where it was.
            let end = find_backtick_close(chars, i).unwrap_or(chars.len());
            group(out, i + 1, end, true, false);
            word.push_str(GROUP_WORD);
            in_word = true;
            i = end + 1;
            continue;
        }
        if escapes && ch == '\\' && i + 1 < chars.len() {
            i += 1;
            word.push(chars[i]);
            in_word = true;
            i += 1;
            continue;
        }
        if ps && ch == '{' && word.ends_with('$') {
            // `${env:X}` stays one word.
            word.push(ch);
            word_braces += 1;
            i += 1;
            continue;
        }
        if ps && ch == '}' && word_braces > 0 {
            word.push(ch);
            word_braces -= 1;
            i += 1;
            continue;
        }
        if !cmd && (ch == '(' || (ps && ch == '{')) {
            // A group: PowerShell's script block `{ … }`, hashtable `@{ … }`, `( … )`, `@( … )`, `$( … )`; bash's
            // subshell `( … )`, `$( … )`, `<( … )`. Its commands are judged; it stands as one unknown word.
            let prefix = word.chars().last().filter(|c| matches!(c, '@' | '$' | '<' | '>'));
            if prefix.is_some() {
                word.pop();
                in_word = !word.is_empty();
            }
            let at_program = words.is_empty() && !in_word;
            let end = find_close(chars, i, dialect).unwrap_or(chars.len());
            let inner_blank = chars[i + 1..end].iter().all(|c| c.is_whitespace());
            if escapes && ch == '(' && prefix.is_none() && inner_blank {
                // Bash's `f()` of a function definition.
                end_command(out, &mut words, &mut word, &mut in_word);
                i = end + 1;
                continue;
            }
            group(out, i + 1, end, escapes, ps && ch == '{' && prefix == Some('@'));
            // A bash subshell or a PowerShell block where a program would stand runs on its own; a value there
            // (`$(…)`, PowerShell's `( … )`) is the program, unknown.
            let block = ch == '{' || (escapes && prefix.is_none());
            if !(at_program && block) {
                word.push_str(GROUP_WORD);
                in_word = true;
            }
            i = end + 1;
            continue;
        }
        if cmd && matches!(ch, ',' | ';' | '=') {
            // cmd reads `,` `;` `=` outside quotes as blanks: `rd,/s,/q,C:\x` is `rd /s /q C:\x`.
            end_word(&mut words, &mut word, &mut in_word);
            i += 1;
            continue;
        }
        if matches!(ch, ';' | '|' | '&' | '\n' | '\r' | '(' | ')') || (ps && ch == '}') {
            end_command(out, &mut words, &mut word, &mut in_word);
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
    end_command(out, &mut words, &mut word, &mut in_word);
}

/// Bash words that open or continue a compound command; the command they lead to is the next word, so
/// `if [ -d /opt/app ]; then rm -rf /opt/app; fi` judges `rm -rf /opt/app`.
const BASH_KEYWORDS: [&str; 9] = ["then", "do", "else", "elif", "if", "while", "until", "!", "{"];

/// Drops what leads up to a simple command's program (env assignments, wrappers such as `sudo`, bash's
/// `then`/`do`/…, PowerShell's `try`/`catch`/`else`/…, cmd's `@`, `call`, `do` and `else`) and reduces the
/// program to its base name. For cmd,
/// `rd/s/q` is `rd /s /q`: cmd ends a command's name at `/`.
pub(crate) fn unwrap_in(words: Vec<String>, dialect: Dialect) -> Vec<String> {
    unwrap_with(words, dialect, false)
}

/// [`unwrap_in`]; `hashtable`: the words are an entry of a PowerShell hashtable, where a bare `key = value` runs the
/// command on the right. Outside one, a bare name before `=` is a program (`cmd = /c …` runs cmd).
fn unwrap_with(mut words: Vec<String>, dialect: Dialect, hashtable: bool) -> Vec<String> {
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
            let target = |w: &str| if hashtable { PS_ASSIGN_TARGET.is_match(w) } else { PS_VAR_TARGET.is_match(w) };
            if target(&words[i]) && words.get(i + 1).is_some_and(|w| PS_ASSIGN_OP.is_match(w)) {
                i += 2;
                continue;
            }
            let glued = if hashtable { &*PS_GLUED_ASSIGN } else { &*PS_GLUED_VAR_ASSIGN };
            if let Some(rhs) = glued.captures(&words[i]).map(|c| c[1].to_owned()) {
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
            // `wsl` takes a distribution, a user or a folder before the Linux command it runs.
            let wsl = base_name(w) == "wsl";
            i += 1;
            while i < words.len() && words[i].starts_with('-') {
                let takes_val = matches!(words[i].as_str(), "-u" | "-n" | "-g")
                    || (wsl && matches!(words[i].as_str(), "-d" | "--distribution" | "--user" | "--cd"));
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
    if dialect != Dialect::Bash {
        // cmd and PowerShell run `cd..` and `cd\x` as `cd ..` and `cd \x`.
        split_glued_cd(&mut rest);
    }
    rest.into_iter()
        .enumerate()
        .map(|(n, w)| if n == 0 { base_name(&w) } else { w })
        .collect()
}

fn split_glued_cd(words: &mut Vec<String>) {
    let Some(first) = words.first() else {
        return;
    };
    let lower = first.to_ascii_lowercase();
    for name in ["chdir", "cd"] {
        if let Some(tail) = lower.strip_prefix(name) {
            if tail.starts_with(['.', '\\', '/']) {
                let rest = first[name.len()..].to_owned();
                let _ = words.splice(0..1, [name.to_owned(), rest]);
            }
            return;
        }
    }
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
