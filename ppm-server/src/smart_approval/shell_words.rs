//! Shell command splitter for hard-limit rules.
//! Exact port of `src/services/smart-approval/shell-words.ts` (TS `76b70b9d1`).

use super::shell_groups::{
    ansi_c_end, find_backtick_close, find_close, here_string_end, heredoc_at, is_marker, skip_heredoc, BLOCK_WORD, MARK_UNREADABLE, GROUP_WORD, MARK_CLOSE, MARK_OPEN_INLINE, MARK_OPEN_SUBSHELL,
    MARK_TOO_DEEP, MAX_GROUP_DEPTH,
};
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

static WRAPPERS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "sudo", "env", "time", "nohup", "nice", "exec", "command", "npx", "bunx", "pnpx", "doas",
        "stdbuf", "wsl", "conhost", "timeout", "busybox", "setsid", "ionice", "taskset", "chrt", "flock",
        "builtin",
    ])
});

/// What a wrapper accepts before the command it runs: options that take a value, options that take none, and how
/// many operands come first (`timeout 5 cmd`, `flock /tmp/l cmd`, `taskset 0x1 cmd`, `chrt 10 cmd`). Any other option
/// is not read: the command fails closed.
struct WrapperShape {
    values: &'static [&'static str],
    flags: &'static [&'static str],
    operands: usize,
}

fn shape(values: &'static [&'static str], flags: &'static [&'static str], operands: usize) -> WrapperShape {
    WrapperShape { values, flags, operands }
}

fn wrapper_shape(wrapper: &str) -> WrapperShape {
    match wrapper {
        "sudo" => shape(&["-u", "-g"], &["-E", "-H", "-n", "-S", "-k", "-b"], 0),
        "doas" => shape(&["-u"], &["-n", "-s"], 0),
        "env" => shape(&["-u", "--unset", "-C", "--chdir", "-S", "--split-string"], &["-i", "-0", "--ignore-environment"], 0),
        "time" => shape(&[], &["-p"], 0),
        "nice" => shape(&["-n", "--adjustment"], &[], 0),
        "nohup" | "setsid" | "builtin" | "busybox" | "conhost" => shape(&[], &[], 0),
        "exec" => shape(&["-a"], &["-c", "-l"], 0),
        "command" => shape(&[], &["-p"], 0),
        "npx" | "bunx" | "pnpx" => shape(&[], &["--yes", "-y", "--no", "--quiet", "-q"], 0),
        "stdbuf" => shape(&["-i", "-o", "-e"], &[], 0),
        "timeout" => shape(&["-s", "-k", "--signal", "--kill-after"], &["--preserve-status", "--foreground", "-v", "--verbose"], 1),
        "flock" => shape(&["-w", "-E", "--timeout", "--conflict-exit-code"], &["-s", "-x", "-n", "-o", "--shared", "--exclusive", "--nonblock"], 1),
        "taskset" | "chrt" => shape(&[], &[], 1),
        "ionice" => shape(&["-c", "-n", "-t"], &[], 0),
        "wsl" => shape(&["-d", "--distribution", "-u", "--user", "--cd", "--shell-type"], &["-e", "--exec"], 0),
        _ => shape(&[], &[], 0),
    }
}

static ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());

static PS_ASSIGN_OP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([-+*/%]|\?\?)?=$").unwrap());
/// A PowerShell variable, typed or not (`$r`, `[string]$r`), as an assignment's left side.
static PS_VAR_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\[[^\]]+\])*\$[\w:{}.]+$").unwrap());
static PS_GLUED_VAR_ASSIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\[[^\]]+\])*\$[\w:{}.]+=(.*)$").unwrap());
/// A hashtable entry glued to its value (`key=value`, `'a-b'=value`, `1=value`): any key.
static PS_GLUED_KEY_ASSIGN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^=\s]+=(.*)$").unwrap());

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
    split_into(&chars, dialect, Mode { hashtable: false, raw: false }, 0, &mut out);
    out
}

/// [`split_commands`] with each command's words as written: no wrapper, assignment or keyword dropped and the program
/// not reduced to its base name.
pub(crate) fn split_commands_raw(command: &str, dialect: Dialect) -> Vec<Vec<String>> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    split_into(&chars, dialect, Mode { hashtable: false, raw: true }, 0, &mut out);
    out
}

/// How a text is split. `hashtable`: the text is a PowerShell hashtable's body, whose `key = value` entries run the
/// command on the right. `raw`: words are kept as written ([`split_commands_raw`]).
#[derive(Clone, Copy)]
struct Mode {
    hashtable: bool,
    raw: bool,
}

/// Splits `chars` into `out`. `depth`: how many groups deep this text is.
///
/// Syntax it is not sure of is not read further: it leaves [`MARK_UNREADABLE`] so the command fails closed.
fn split_into(chars: &[char], dialect: Dialect, mode: Mode, depth: usize, out: &mut Vec<Vec<String>>) {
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
    // A comment, and what ends it (`\n` for `#`, `>` for PowerShell's `<# … #>`). Inside one, quotes, groups and `<<`
    // are plain characters, but `; | & ( )` and line ends still cut commands: a comment hides nothing.
    let mut comment: Option<char> = None;
    // Bash `${` and `$[` still open: `<<` inside them is no heredoc.
    let mut expansion = 0usize;
    // Bash heredocs opened on the current line: (delimiter, strip tabs, quoted).
    let mut heredocs: Vec<(String, bool, bool)> = Vec::new();

    let unreadable = |out: &mut Vec<Vec<String>>| out.push(vec![MARK_UNREADABLE.to_owned()]);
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
        if words.is_empty() {
            return;
        }
        if mode.raw {
            out.push(std::mem::take(words));
            return;
        }
        let (unwrapped, folder, unknown) = unwrap_with(std::mem::take(words), dialect, mode.hashtable);
        if unknown {
            unreadable(out);
        }
        if unwrapped.is_empty() {
            return;
        }
        match folder {
            // `env -C dir cmd` and `wsl --cd dir cmd` run the command in `dir`: a `cd` for it alone.
            Some(dir) => {
                out.push(vec![MARK_OPEN_SUBSHELL.to_owned()]);
                out.push(vec!["cd".to_owned(), dir]);
                out.push(unwrapped);
                out.push(vec![MARK_CLOSE.to_owned()]);
            }
            None => out.push(unwrapped),
        }
    };
    // The commands of the group `chars[from..to]`, between markers. A bash subshell's folder changes stay inside it.
    let group = |out: &mut Vec<Vec<String>>, from: usize, to: usize, subshell: bool, table: bool| {
        out.push(vec![if subshell { MARK_OPEN_SUBSHELL } else { MARK_OPEN_INLINE }.to_owned()]);
        split_into(&chars[from..to], dialect, Mode { hashtable: table, raw: mode.raw }, depth + 1, out);
        out.push(vec![MARK_CLOSE.to_owned()]);
    };
    // `${ … }` holding a blank, a quote or `#` is not read (`${x:- #}`, `${x:- <<EOF}`).
    let odd_braced = |from: usize| -> bool {
        let end = (from..chars.len()).find(|&k| chars[k] == '}').unwrap_or(chars.len());
        chars[from..end].iter().any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '#' | '`'))
    };

    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(end) = comment {
            if end == '>' && ch == '#' && chars.get(i + 1) == Some(&'>') {
                // The comment's words stand alone: they never join the command after it.
                end_command(out, &mut words, &mut word, &mut in_word);
                comment = None;
                i += 2;
                continue;
            }
            if end == '\n' && ch == '\n' {
                comment = None;
            } else {
                if matches!(ch, ';' | '|' | '&' | '(' | ')' | '\r' | '\n') {
                    end_command(out, &mut words, &mut word, &mut in_word);
                } else if ch.is_whitespace() {
                    end_word(&mut words, &mut word, &mut in_word);
                } else {
                    word.push(ch);
                    in_word = true;
                }
                i += 1;
                continue;
            }
        }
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
        if !cmd && !in_word && ch == '#' {
            // The comment's words stand alone: they never join the command before it.
            end_command(out, &mut words, &mut word, &mut in_word);
            comment = Some('\n');
            word.push(ch);
            in_word = true;
            i += 1;
            continue;
        }
        if ps && !in_word && ch == '<' && chars.get(i + 1) == Some(&'#') {
            end_command(out, &mut words, &mut word, &mut in_word);
            comment = Some('>');
            i += 2;
            continue;
        }
        if ps && !in_word && ch == '@' && matches!(chars.get(i + 1), Some('"' | '\'')) {
            if let Some(end) = here_string_end(chars, i) {
                // A here-string is one word. An expandable one that runs `$( … )` is not read.
                if chars[i + 1] == '"' && (i + 2..end).any(|k| chars[k] == '$' && chars.get(k + 1) == Some(&'(')) {
                    unreadable(out);
                }
                word.push_str(GROUP_WORD);
                in_word = true;
                i = end;
                continue;
            }
        }
        if escapes && ch == '$' && chars.get(i + 1) == Some(&'\'') {
            // Bash's `$'…'`: read only when it holds no escape; with one (`$'\x2f'`) it is unknown.
            let end = ansi_c_end(chars, i + 1);
            let body = &chars[(i + 2).min(end)..end.saturating_sub(1).max((i + 2).min(end))];
            if body.contains(&'\\') {
                word.push_str(GROUP_WORD);
            } else {
                word.extend(body.iter());
            }
            in_word = true;
            i = end;
            continue;
        }
        if escapes && ch == '$' && matches!(chars.get(i + 1), Some('{' | '[')) {
            if chars[i + 1] == '{' && odd_braced(i + 2) {
                unreadable(out);
            }
            expansion += 1;
            word.push(ch);
            word.push(chars[i + 1]);
            in_word = true;
            i += 2;
            continue;
        }
        if escapes && matches!(ch, '}' | ']') && expansion > 0 {
            expansion -= 1;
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
            if let Some(start) = heredoc_at(chars, i) {
                if expansion > 0 || !start.plain {
                    // `<<` inside `${ }`/`$[ ]`, or a delimiter that is not a plain word: not read as a heredoc.
                    unreadable(out);
                    word.push(ch);
                    in_word = true;
                    i += 1;
                    continue;
                }
                end_word(&mut words, &mut word, &mut in_word);
                heredocs.push((start.delim, start.strip, start.quoted));
                i = start.next;
                continue;
            }
            if ch == '\n' && !heredocs.is_empty() {
                end_command(out, &mut words, &mut word, &mut in_word);
                for (delim, strip, quoted) in std::mem::take(&mut heredocs) {
                    let (end, found) = skip_heredoc(chars, i, &delim, strip);
                    // An unquoted body runs `$( … )` and backticks; a body never closed hides the rest.
                    let runs = !quoted && chars[(i + 1).min(end)..end].iter().any(|c| matches!(c, '$' | '`'));
                    if runs || !found {
                        unreadable(out);
                    }
                    i = end;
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
            // `\` and a line end join the lines (`r\⏎m` is `rm`).
            match chars[i + 1] {
                '\n' => i += 2,
                '\r' if chars.get(i + 2) == Some(&'\n') => i += 3,
                next => {
                    word.push(next);
                    in_word = true;
                    i += 2;
                }
            }
            continue;
        }
        if ps && ch == '{' && word.ends_with('$') {
            // `${env:X}` stays one word; holding a blank, a quote or `#` it is not read.
            if odd_braced(i + 1) {
                unreadable(out);
            }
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
        if ps && ch == '&' && words.is_empty() && !in_word && chars.get(i + 1) != Some(&'&') {
            // PowerShell's call operator: `& <program>` runs what follows; kept so a program it cannot read is seen.
            words.push("&".to_owned());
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
            let table = ps && ch == '{' && prefix == Some('@');
            group(out, i + 1, end, escapes, table);
            // A bash subshell or a PowerShell block where a program would stand runs on its own; a value there
            // (`$(…)`, PowerShell's `( … )`) is the program, unknown.
            let block = ch == '{' || (escapes && prefix.is_none());
            if !(at_program && block) {
                word.push_str(if ps && ch == '{' && !table { BLOCK_WORD } else { GROUP_WORD });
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
    unwrap_with(words, dialect, false).0
}

/// What PowerShell's `&` or `.` run when the next word is not a plain name (a variable, `$(…)`): kept as the
/// program `&`, which the hard limits cannot read.
pub(crate) const PS_UNREAD_CALL: &str = "&";

/// [`unwrap_in`], and the folder a wrapper runs the command in (`env -C dir`, `env --chdir=dir`, `wsl --cd dir`).
/// `hashtable`: the words are an entry of a PowerShell hashtable, where any `key = value` runs the command on the
/// right. Outside one, a bare name before `=` is a program (`cmd = /c …` runs cmd).
fn unwrap_with(mut words: Vec<String>, dialect: Dialect, hashtable: bool) -> (Vec<String>, Option<String>, bool) {
    let mut folder: Option<String> = None;
    let mut unknown = false;
    let mut i = 0usize;
    while i < words.len() {
        if dialect == Dialect::PowerShell && matches!(words[i].as_str(), "&" | ".") {
            // `& 'C:\x\tool.exe' …` runs that file; `& { … }` runs a block whose commands are judged; `& $x …` and
            // `& (…)` run something not spelled out.
            match words.get(i + 1).map(String::as_str) {
                Some(BLOCK_WORD) => {
                    i += 2;
                    continue;
                }
                Some(next) if next.contains('$') => {
                    words[i] = PS_UNREAD_CALL.to_owned();
                    break;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }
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
            let target = |w: &str| hashtable || PS_VAR_TARGET.is_match(w);
            if target(&words[i]) && words.get(i + 1).is_some_and(|w| PS_ASSIGN_OP.is_match(w)) {
                i += 2;
                continue;
            }
            let glued = if hashtable { &*PS_GLUED_KEY_ASSIGN } else { &*PS_GLUED_VAR_ASSIGN };
            if let Some(rhs) = glued.captures(&words[i]).and_then(|c| c.iter().last().flatten()).map(|m| m.as_str().to_owned()) {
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
                "try" | "finally" | "else" | "elseif" | "do" | "catch" | "return" | "throw"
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
            let wrapper = base_name(w);
            let shape = wrapper_shape(&wrapper);
            let (value_options, operands) = (shape.values, shape.operands);
            i += 1;
            while i < words.len() && words[i].starts_with('-') && words[i] != "--" {
                let option = words[i].clone();
                let (name, glued) = match option.split_once('=') {
                    Some((n, v)) if n.starts_with("--") => (n.to_owned(), Some(v.to_owned())),
                    _ => (option.clone(), None),
                };
                let takes_val = value_options.contains(&name.as_str());
                if !takes_val && !shape.flags.contains(&name.as_str()) {
                    // An option this wrapper is not known to take (`env -S'…'`, `env -C/`, `sudo -D dir`): not read.
                    unknown = true;
                }
                let value = if takes_val && glued.is_none() { words.get(i + 1).cloned() } else { glued };
                if matches!(name.as_str(), "-C" | "--chdir" | "--cd") {
                    folder = value.clone();
                }
                if matches!(name.as_str(), "-S" | "--split-string") {
                    // `env -S 'rm -rf x'` splits its value into the command and its arguments.
                    if let Some(v) = value {
                        let at = if glued_value(&option) { i + 1 } else { i + 2 };
                        let split: Vec<String> = v.split_whitespace().map(str::to_owned).collect();
                        let tail: Vec<String> = words.drain(at.min(words.len())..).collect();
                        words.truncate(i);
                        words.extend(split);
                        words.extend(tail);
                        break;
                    }
                }
                i += if takes_val && !glued_value(&option) { 2 } else { 1 };
            }
            if words.get(i).is_some_and(|w| w == "--") {
                i += 1;
            }
            i += operands.min(words.len().saturating_sub(i));
            // An option after the operands (`flock /tmp/l -c '…'`) is not read either.
            if words.get(i).is_some_and(|w| w.starts_with('-')) {
                unknown = true;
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
    let words = rest.into_iter().enumerate().map(|(n, w)| if n == 0 { base_name(&w) } else { w }).collect();
    (words, folder, unknown)
}

/// `--opt=value` carries its value in the same word.
fn glued_value(option: &str) -> bool {
    option.starts_with("--") && option.contains('=')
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
