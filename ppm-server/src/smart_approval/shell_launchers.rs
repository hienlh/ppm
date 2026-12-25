//! Commands that run another command: cmd's `if` and `start`, PowerShell's `Start-Process`, and a program named by
//! a variable (`%COMSPEC%`, `!R!`, `$env:ComSpec`). The hard limits judge the command they run.

use super::{
    hard_limit_shell::{DELETE_PROGRAMS, NESTED_SHELLS},
    shell_words::{base_name, unwrap_in, Dialect},
};
use regex::Regex;
use std::sync::LazyLock;

/// The commands a cmd simple command runs. `if <condition> <command>` and `start ["title"] [/switches] <command>` run
/// the command after them; anything else runs itself.
///
/// `if` is split by cmd's grammar (`[/i] [not] exist X | defined X | errorlevel N | cmdextversion N | A==B | A op B`;
/// `==` is gone once `=` is a blank, so `A==B` is two words). Because `if a==equ rd …` reads like `a equ <rd>` once
/// `==` is gone, the older search is judged too: the command from the first word that names a delete program, a
/// shell, `call`, `start` or `if`. Judging both can only add hits. `start`'s title has no fixed length once a nested
/// script's quotes are gone, so it keeps the search alone.
pub(crate) fn cmd_inner_commands(words: Vec<String>) -> Vec<Vec<String>> {
    let first = words.first().map(String::as_str);
    if !matches!(first, Some("if" | "start")) {
        return vec![words];
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    if first == Some("if") {
        if let Some(after) = cmd_if_command(&words) {
            out.extend(cmd_inner_commands(after));
        }
    }
    if let Some(found) = cmd_first_runnable(&words) {
        out.extend(cmd_inner_commands(found));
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

fn cmd_first_runnable(words: &[String]) -> Option<Vec<String>> {
    let at = words.iter().skip(1).position(|w| {
        let name = base_name(w.trim_start_matches('@'));
        DELETE_PROGRAMS.contains(name.as_str())
            || NESTED_SHELLS.is_match(&name)
            || matches!(name.as_str(), "call" | "start" | "if")
    })?;
    Some(unwrap_in(words[at + 1..].to_vec(), Dialect::Cmd))
}

/// What `Start-Process` (`start`, `saps`) runs: the command line to judge, the quoting its program reads it with,
/// and the working folder it names (`-WorkingDirectory`), if any.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StartedProcess {
    pub(crate) line: String,
    pub(crate) dialect: Dialect,
    pub(crate) working_dir: Option<String>,
}

/// Reads `Start-Process [-FilePath] <file> [[-ArgumentList] <args>] [-switches]` from its words. An argument list
/// given as an array (`'/c','rd …'` or `"/c", "rd …"`) is joined with blanks, as the process receives it.
pub(crate) fn started_process(args: &[String]) -> Option<StartedProcess> {
    const SWITCHES: [&str; 5] = ["-wait", "-nonewwindow", "-passthru", "-usenewenvironment", "-loaduserprofile"];
    let mut file: Option<String> = None;
    let mut arg_list: Option<String> = None;
    let mut working_dir: Option<String> = None;
    let mut i = 0usize;
    let take_list = |i: &mut usize| -> String {
        let mut value = args[*i].clone();
        while (value.ends_with(',') || args.get(*i + 1).is_some_and(|n| n.starts_with(','))) && *i + 1 < args.len() {
            *i += 1;
            value.push(' ');
            value.push_str(&args[*i]);
        }
        value.replace(',', " ")
    };
    while i < args.len() {
        let a = args[i].to_ascii_lowercase();
        // A quoted argument list may start with `-` (`'-Command …'`); a parameter name never holds a blank.
        if a.starts_with('-') && a.len() > 1 && !a.contains(char::is_whitespace) {
            if SWITCHES.iter().any(|s| s.starts_with(a.as_str())) {
                i += 1;
                continue;
            }
            i += 1;
            if i >= args.len() {
                break;
            }
            if "-filepath".starts_with(&a) || a == "-path" {
                file = Some(args[i].clone());
            } else if "-argumentlist".starts_with(&a) || a == "-args" {
                arg_list = Some(take_list(&mut i));
            } else if "-workingdirectory".starts_with(&a) {
                working_dir = Some(args[i].clone());
            }
            i += 1;
            continue;
        }
        if file.is_none() {
            file = Some(args[i].clone());
        } else if arg_list.is_none() {
            arg_list = Some(take_list(&mut i));
        }
        i += 1;
    }
    let file = file?;
    let dialect = match base_name(&file).as_str() {
        "cmd" => Dialect::Cmd,
        "bash" | "sh" => Dialect::Bash,
        _ => Dialect::PowerShell,
    };
    let line = match arg_list {
        Some(list) => format!("{file} {list}"),
        None => file,
    };
    Some(StartedProcess { line, dialect, working_dir })
}

/// A program named by `%COMSPEC%` / `!COMSPEC!` (cmd) or `$env:ComSpec` (PowerShell) is cmd.
pub(crate) fn is_comspec(prog: &str, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Cmd => matches!(prog, "%comspec%" | "!comspec!"),
        Dialect::PowerShell => matches!(prog, "$env:comspec" | "${env:comspec}"),
        Dialect::Bash => false,
    }
}

/// A cmd program that is a whole variable (`%R%`, `!R!`): what it runs cannot be read from the command.
pub(crate) fn is_cmd_variable_program(prog: &str) -> bool {
    static WHOLE_VAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(%[^%!\s]+%|![^%!\s]+!)$").unwrap());
    WHOLE_VAR.is_match(prog)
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
    }

    #[test]
    fn start_process_reads_named_positional_and_array_arguments() {
        let sp = started_process(&w("-FilePath cmd.exe -ArgumentList /c, rd -Wait")).unwrap();
        assert_eq!((sp.line.as_str(), sp.dialect), ("cmd.exe /c  rd", Dialect::Cmd));
        let sp = started_process(&w("-Verb RunAs -WorkingDirectory C:\\ powershell -Command")).unwrap();
        assert_eq!((sp.line.as_str(), sp.dialect, sp.working_dir.as_deref()), ("powershell", Dialect::PowerShell, Some("C:\\")));
        assert_eq!(started_process(&w("-Wait")), None);
        let quoted = vec!["powershell".to_owned(), "-Command Remove-Item x".to_owned()];
        assert_eq!(started_process(&quoted).unwrap().line, "powershell -Command Remove-Item x");
    }

    #[test]
    fn variable_programs() {
        assert!(is_comspec("%comspec%", Dialect::Cmd) && is_comspec("$env:comspec", Dialect::PowerShell));
        assert!(!is_comspec("%comspec%", Dialect::Bash));
        assert!(is_cmd_variable_program("!r!") && is_cmd_variable_program("%x%"));
        assert!(!is_cmd_variable_program("%~dp0x.bat") && !is_cmd_variable_program("%1"));
    }
}
