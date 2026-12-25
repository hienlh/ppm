//! Commands that run another command: cmd's `if` and `start`, PowerShell's `Start-Process`, and a program named by
//! a variable (`%COMSPEC%`, `!R!`, `$env:ComSpec`). The hard limits judge the command they run.

use super::{
    hard_limit_shell::{DELETE_PROGRAMS, NESTED_SHELLS},
    shell_groups::{MARK_CLOSE, MARK_OPEN_SUBSHELL, MARK_TOO_DEEP},
    shell_words::{base_name, unwrap_in, Dialect},
};
use regex::Regex;
use std::sync::LazyLock;

/// How many `if`/`start` a cmd command may chain before it fails closed: each level may be judged two ways.
const MAX_CMD_CHAIN: usize = 6;

/// The commands a cmd simple command runs. `if <condition> <command>` and `start ["title"] [/switches] <command>` run
/// the command after them; anything else runs itself.
///
/// `if` is split by cmd's grammar (`[/i] [not] exist X | defined X | errorlevel N | cmdextversion N | A==B | A op B`;
/// `==` is gone once `=` is a blank, so `A==B` is two words). Because `if a==equ rd …` reads like `a equ <rd>` once
/// `==` is gone, the older search is judged too when it finds another command: the command from the first word that
/// names a delete program, a shell, `call`, `start` or `if`. Judging both can only add hits; past [`MAX_CMD_CHAIN`]
/// levels the command fails closed, so a chain of `if`s cannot multiply the work. `start`'s title has no fixed length
/// once a nested script's quotes are gone, so it keeps the search alone; its `/d <folder>` is where the command runs.
pub(crate) fn cmd_inner_commands(words: Vec<String>) -> Vec<Vec<String>> {
    cmd_inner(words, 0)
}

fn cmd_inner(words: Vec<String>, depth: usize) -> Vec<Vec<String>> {
    let first = words.first().map(String::as_str);
    if !matches!(first, Some("if" | "start")) {
        return vec![words];
    }
    if depth >= MAX_CMD_CHAIN {
        return vec![vec![MARK_TOO_DEEP.to_owned()]];
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    let grammar = if first == Some("if") { cmd_if_command(&words) } else { None };
    let found = cmd_first_runnable(&words);
    if let Some(after) = &grammar {
        out.extend(cmd_inner(after.clone(), depth + 1));
    }
    if let Some((cmd, folder)) = found.filter(|(cmd, _)| grammar.as_ref() != Some(cmd)) {
        let inner = cmd_inner(cmd, depth + 1);
        match folder {
            Some(dir) => {
                out.push(vec![MARK_OPEN_SUBSHELL.to_owned()]);
                out.push(vec!["cd".to_owned(), "/d".to_owned(), dir]);
                out.extend(inner);
                out.push(vec![MARK_CLOSE.to_owned()]);
            }
            None => out.extend(inner),
        }
    }
    if out.is_empty() {
        out.push(words);
    }
    out
}

fn cmd_if_command(words: &[String]) -> Option<Vec<String>> {
    static COMPARE_OP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)^(equ|neq|lss|leq|gtr|geq)$").unwrap());
    let lower = |i: usize| words.get(i).map(|w| w.to_ascii_lowercase());
    let mut i = 1usize;
    while matches!(lower(i).as_deref(), Some("/i" | "not")) {
        i += 1;
    }
    match lower(i).as_deref() {
        Some("exist" | "defined" | "errorlevel" | "cmdextversion") => i += 2,
        Some(_) => {
            let op_follows = words.get(i + 1).is_some_and(|w| COMPARE_OP.is_match(w));
            i += if op_follows { 3 } else { 2 };
        }
        None => return None,
    }
    (i < words.len()).then(|| unwrap_in(words[i..].to_vec(), Dialect::Cmd))
}

/// The command from the first word naming a delete program, a shell, `call`, `start` or `if`, and for `start` the
/// folder its `/d` names.
fn cmd_first_runnable(words: &[String]) -> Option<(Vec<String>, Option<String>)> {
    let at = words.iter().skip(1).position(|w| {
        let name = base_name(w.trim_start_matches('@'));
        DELETE_PROGRAMS.contains(name.as_str())
            || NESTED_SHELLS.is_match(&name)
            || matches!(name.as_str(), "call" | "start" | "if")
    })? + 1;
    let mut folder = None;
    if words[0] == "start" {
        let mut j = 1usize;
        while j < at {
            let w = words[j].to_ascii_lowercase();
            if (w == "/d" || w == "//d") && j + 1 < at {
                folder = Some(words[j + 1].clone());
            } else if let Some(dir) = w.strip_prefix("/d").filter(|d| !d.is_empty() && !d.starts_with('/')) {
                folder = Some(words[j][words[j].len() - dir.len()..].to_owned());
            }
            j += 1;
        }
    }
    Some((unwrap_in(words[at..].to_vec(), Dialect::Cmd), folder))
}

/// Where a started process runs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkingDir {
    /// The shell's own folder.
    Same,
    At(String),
    /// A folder the command does not spell out (`$env:USERPROFILE`, `~`).
    Unknown,
}

/// What `Start-Process` (`start`, `saps`) runs: the command line to judge, the quoting its program reads it with, and
/// where it runs. `readable` is false when the program, or a shell's or delete program's argument list, is not spelled
/// out (a variable, an array built by `@(…)`): then it cannot be judged and fails closed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StartedProcess {
    pub(crate) line: String,
    pub(crate) dialect: Dialect,
    pub(crate) working_dir: WorkingDir,
    pub(crate) readable: bool,
}

/// Reads `Start-Process [-FilePath] <file> [[-ArgumentList] <args>] [-params]` from its words. A parameter takes a
/// value only when it is one of Start-Process's own value parameters (any other, such as `-Verbose`, is a switch);
/// `-Name:value` is split. An argument list given as an array (`'/c','rd …'` or `"/c", "rd …"`) is joined with
/// blanks, as the process receives it.
pub(crate) fn started_process(args: &[String]) -> Option<StartedProcess> {
    const VALUE_PARAMS: [&str; 12] = [
        "-filepath", "-pspath", "-path", "-argumentlist", "-args", "-workingdirectory", "-verb", "-windowstyle",
        "-credential", "-redirectstandardinput", "-redirectstandardoutput", "-redirectstandarderror",
    ];
    let mut file: Option<String> = None;
    let mut arg_list: Option<String> = None;
    let mut working_dir: Option<String> = None;
    let take_list = |first: String, i: &mut usize| -> String {
        let mut value = first;
        while (value.ends_with(',') || args.get(*i + 1).is_some_and(|n| n.starts_with(','))) && *i + 1 < args.len() {
            *i += 1;
            value.push(' ');
            value.push_str(&args[*i]);
        }
        value.replace(',', " ")
    };
    let mut i = 0usize;
    while i < args.len() {
        let raw = &args[i];
        let (name, inline) = match raw.split_once(':') {
            Some((n, v)) => (n.to_ascii_lowercase(), Some(v.to_owned())),
            None => (raw.to_ascii_lowercase(), None),
        };
        // A quoted argument list may start with `-` (`'-Command …'`); a parameter name never holds a blank (its value
        // after `:` may: `-ArgumentList:'/c rd …'`).
        if name.starts_with('-') && name.len() > 1 && !name.contains(char::is_whitespace) {
            let Some(param) = VALUE_PARAMS.iter().find(|p| p.starts_with(name.as_str())) else {
                i += 1;
                continue;
            };
            let value = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    match args.get(i) {
                        Some(v) => v.clone(),
                        None => break,
                    }
                }
            };
            match *param {
                "-filepath" | "-pspath" | "-path" => file = Some(value),
                "-argumentlist" | "-args" => arg_list = Some(take_list(value, &mut i)),
                "-workingdirectory" => working_dir = Some(value),
                _ => {}
            }
            i += 1;
            continue;
        }
        if file.is_none() {
            file = Some(raw.clone());
        } else if arg_list.is_none() {
            arg_list = Some(take_list(raw.clone(), &mut i));
        }
        i += 1;
    }
    let file = file?;
    let name = base_name(&file);
    let dialect = match name.as_str() {
        "cmd" => Dialect::Cmd,
        "bash" | "sh" => Dialect::Bash,
        _ => Dialect::PowerShell,
    };
    let runs_scripts = NESTED_SHELLS.is_match(&name) || DELETE_PROGRAMS.contains(name.as_str());
    let readable = !file.contains('$') && !(runs_scripts && arg_list.as_deref().is_some_and(|l| l.contains('$')));
    let working_dir = match working_dir {
        None => WorkingDir::Same,
        Some(w) if w.contains(['$', '~', '%', '`']) => WorkingDir::Unknown,
        Some(w) => WorkingDir::At(w),
    };
    let line = match arg_list {
        Some(list) => format!("{file} {list}"),
        None => file,
    };
    Some(StartedProcess { line, dialect, working_dir, readable })
}

/// A program named by `%COMSPEC%` / `!COMSPEC!` (cmd) or `$env:ComSpec` (PowerShell) is cmd.
pub(crate) fn is_comspec(prog: &str, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Cmd => matches!(prog, "%comspec%" | "!comspec!"),
        Dialect::PowerShell => matches!(prog, "$env:comspec" | "${env:comspec}"),
        Dialect::Bash => false,
    }
}

/// A cmd program whose name holds a variable anywhere (`%R%`, `!R!`, `r%PATH:~99999%d`, `!R!d`): what it runs cannot
/// be read from the command.
pub(crate) fn is_cmd_variable_program(prog: &str) -> bool {
    prog.contains(['%', '!'])
}
#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn cmd_if_grammar_finds_the_command_after_each_condition_form() {
        let firsts = |s: &str| -> Vec<String> { cmd_inner_commands(w(s)).into_iter().map(|c| c.join(" ")).collect() };
        assert_eq!(firsts("if exist cmd rd /s /q C:\\x")[0], "rd /s /q C:\\x");
        assert_eq!(firsts("if /i not a b del x")[0], "del x");
        assert_eq!(firsts("if 1 EQU 1 rd x")[0], "rd x");
        assert_eq!(firsts("if errorlevel 1 git push --force")[0], "git push --force");
        assert_eq!(firsts("if not defined X if exist y rd x")[0], "rd x");
        assert_eq!(firsts("echo hi"), vec!["echo hi"]);
        // `start /d <folder>` runs its command there, inside a group.
        assert_eq!(firsts(r"start /d C:\Users /b cmd /c rd x"), vec![MARK_OPEN_SUBSHELL, r"cd /d C:\Users", "cmd /c rd x", MARK_CLOSE]);
    }

    /// A chain of `if`s is judged in linear work and fails closed past the limit, never 2^n commands.
    #[test]
    fn a_chain_of_ifs_stays_small_and_fails_closed_past_the_limit() {
        let chain = |n: usize| format!("{}echo x", "if 1 1 ".repeat(n));
        assert_eq!(cmd_inner_commands(w(&chain(3))), vec![vec!["echo", "x"]]);
        let deep = cmd_inner_commands(w(&chain(40)));
        assert!(deep.len() <= 2 * MAX_CMD_CHAIN, "{}", deep.len());
        assert!(deep.iter().any(|c| c == &vec![MARK_TOO_DEEP]));
        let mixed = cmd_inner_commands(w(&format!("{}echo x", "if a equ if ".repeat(40))));
        assert!(mixed.len() < 200, "{}", mixed.len());
    }

    #[test]
    fn start_process_reads_named_positional_array_colon_and_unknown_switches() {
        let sp = started_process(&w("-FilePath cmd.exe -ArgumentList /c, rd -Wait")).unwrap();
        assert_eq!((sp.line.as_str(), sp.dialect), ("cmd.exe /c  rd", Dialect::Cmd));
        let sp = started_process(&w("-Verb RunAs -WorkingDirectory C:\\ powershell -Command")).unwrap();
        assert_eq!((sp.line.as_str(), sp.dialect, sp.working_dir), ("powershell", Dialect::PowerShell, WorkingDir::At("C:\\".into())));
        assert_eq!(started_process(&w("-Wait")), None);
        let quoted = vec!["powershell".to_owned(), "-Command Remove-Item x".to_owned()];
        assert_eq!(started_process(&quoted).unwrap().line, "powershell -Command Remove-Item x");
        // `-Verbose` is a switch, not a parameter that swallows the program.
        assert_eq!(started_process(&w("-Verbose cmd /c")).unwrap().line, "cmd /c");
        // `-Name:value`.
        let sp = started_process(&w("-FilePath:cmd -ArgumentList:/c -WorkingDirectory:$env:USERPROFILE")).unwrap();
        assert_eq!((sp.line.as_str(), sp.working_dir), ("cmd /c", WorkingDir::Unknown));
        let glued = vec!["-FilePath:cmd".to_owned(), "-ArgumentList:/c rd x".to_owned()];
        assert_eq!(started_process(&glued).unwrap().line, "cmd /c rd x");
        // An argument list not spelled out (`@(…)` leaves `$()`), for a shell, cannot be judged.
        assert!(!started_process(&w("cmd -ArgumentList $()")).unwrap().readable);
        assert!(started_process(&w("notepad $file")).unwrap().readable);
        assert!(!started_process(&w("$exe x")).unwrap().readable);
    }

    #[test]
    fn variable_programs() {
        assert!(is_comspec("%comspec%", Dialect::Cmd) && is_comspec("$env:comspec", Dialect::PowerShell));
        assert!(!is_comspec("%comspec%", Dialect::Bash));
        assert!(is_cmd_variable_program("!r!") && is_cmd_variable_program("%x%"));
        assert!(is_cmd_variable_program("r%path:~99999%d") && is_cmd_variable_program("!r!d"));
        assert!(!is_cmd_variable_program("git") && !is_cmd_variable_program("rd"));
    }
}