//! The script a command hands to another interpreter: a nested shell's `-c` / `/c` / `-Command` script, PowerShell's
//! `Invoke-Expression`, bash's `eval`, and `forfiles /c`. A script that cannot be read (encoded, piped in, built at
//! run time) fails closed.

use super::shell_words::Dialect;
use regex::Regex;
use std::sync::LazyLock;

/// What a command hands to another interpreter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NestedScript {
    /// Nothing: an ordinary command, or a shell running a script file.
    None,
    /// A script to judge with `dialect`'s quoting. `unknown_folder`: it runs in a folder the command does not spell
    /// out (`forfiles` runs it in each matched file's folder).
    Script { script: String, dialect: Dialect, unknown_folder: bool },
    /// A script that cannot be read from the command; the reason says why.
    Unreadable(&'static str),
}

const UNREADABLE_STDIN: &str = "it runs a shell that reads its commands from its input";

/// The script `prog` (a base name) runs with `args`, in a command split by `dialect`.
pub(crate) fn nested_script(prog: &str, args: &[String], dialect: Dialect) -> NestedScript {
    match prog {
        "cmd" => cmd_script(args),
        "pwsh" | "powershell" => powershell_script(args),
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => posix_shell_script(args),
        "eval" if dialect == Dialect::Bash && !args.is_empty() => script(args.join(" "), Dialect::Bash, false),
        "iex" | "invoke-expression" if dialect == Dialect::PowerShell => {
            let text: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.eq_ignore_ascii_case("-command")).collect();
            let text = text.join(" ");
            if text.is_empty() || text.contains('$') {
                NestedScript::Unreadable("it runs a script built at run time (Invoke-Expression)")
            } else {
                script(text, Dialect::PowerShell, false)
            }
        }
        "forfiles" => match args.iter().position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("-c")) {
            Some(at) if at + 1 < args.len() => script(args[at + 1].clone(), Dialect::Cmd, true),
            _ => NestedScript::None,
        },
        _ => NestedScript::None,
    }
}

fn script(text: String, dialect: Dialect, unknown_folder: bool) -> NestedScript {
    if text.trim() == "-" {
        return NestedScript::Unreadable(UNREADABLE_STDIN);
    }
    NestedScript::Script { script: text, dialect, unknown_folder }
}

/// Asking a shell only for its version or help reads no commands.
fn only_asks_for_help(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(a.to_ascii_lowercase().as_str(), "--version" | "-version" | "-v" | "--help" | "-help" | "-h" | "-?" | "/?")
    })
}

/// cmd runs the rest of the line after its first `/c`, `/k` or `/r`, which may be glued to other switches or to the
/// script itself: `/c`, `/q/c`, `/crd …`, Git Bash's `//c`.
fn cmd_script(args: &[String]) -> NestedScript {
    // cmd reads `=`, `,` and `;` between its switches as blanks: `cmd = /c …` runs the script.
    let separator = |a: &String| a.chars().all(|c| matches!(c, '=' | ',' | ';'));
    for (at, arg) in args.iter().enumerate() {
        if separator(arg) {
            continue;
        }
        if let Some(rest) = cmd_run_switch(arg) {
            let mut parts: Vec<&str> = Vec::new();
            if !rest.is_empty() {
                parts.push(rest);
            }
            parts.extend(args[at + 1..].iter().map(String::as_str));
            let text = parts.join(" ");
            return if text.trim().is_empty() { NestedScript::None } else { script(text, Dialect::Cmd, false) };
        }
        if !arg.starts_with('/') {
            break;
        }
    }
    if args.iter().all(|a| a.starts_with('/') || separator(a)) && !only_asks_for_help(args) {
        return NestedScript::Unreadable(UNREADABLE_STDIN);
    }
    NestedScript::None
}

/// The text after cmd's run switch in one argument, if it holds one.
fn cmd_run_switch(arg: &str) -> Option<&str> {
    let mut pos = 0usize;
    let bytes = arg.as_bytes();
    loop {
        while pos < bytes.len() && bytes[pos] == b'/' {
            pos += 1;
        }
        if pos == 0 || pos >= bytes.len() {
            return None;
        }
        if matches!(bytes[pos].to_ascii_lowercase(), b'c' | b'k' | b'r') {
            return Some(&arg[pos + 1..]);
        }
        // Another one-letter switch (`/q`, `/d`, `/v:on`): the run switch may follow after its next `/`.
        pos = arg[pos..].find('/').map(|p| pos + p)?;
    }
}

/// PowerShell's `-Command` (any abbreviation, `-c`, `-CommandWithArgs`/`-cwa`) runs the rest; `-EncodedCommand`
/// (`-e`, `-ec`, `-enc`, …) cannot be read; `-File` and a `.ps1` run a file; no script and no file means it reads its
/// input. Parameters that take a value (`-ExecutionPolicy Bypass`) skip it.
fn powershell_script(args: &[String]) -> NestedScript {
    const VALUE_PARAMS: [&str; 10] = [
        "-executionpolicy", "-windowstyle", "-version", "-psconsolefile", "-outputformat", "-inputformat",
        "-configurationname", "-workingdirectory", "-settingsfile", "-custompipename",
    ];
    let prefix_of = |full: &str, name: &str| name.len() >= 2 && full.starts_with(name);
    let mut at = 0usize;
    while at < args.len() {
        let arg = &args[at];
        let lower = arg.to_ascii_lowercase();
        let (name, glued) = match lower.split_once(':') {
            Some((n, _)) => (n.to_owned(), arg.split_once(':').map(|(_, v)| v.to_owned())),
            None => (lower.clone(), None),
        };
        if !arg.starts_with('-') {
            // A script file, or a script given without -Command (PowerShell reads the rest as one).
            return if lower.ends_with(".ps1") {
                NestedScript::None
            } else {
                script(args[at..].join(" "), Dialect::PowerShell, false)
            };
        }
        if prefix_of("-command", &name) || prefix_of("-commandwithargs", &name) || name == "-cwa" {
            let mut parts: Vec<String> = glued.into_iter().collect();
            parts.extend(args[at + 1..].iter().cloned());
            return script(parts.join(" "), Dialect::PowerShell, false);
        }
        if prefix_of("-encodedcommand", &name) || name == "-ec" {
            return NestedScript::Unreadable("it runs an encoded script that cannot be read");
        }
        if prefix_of("-file", &name) {
            return NestedScript::None;
        }
        let takes_value = matches!(name.as_str(), "-ep" | "-ex" | "-w" | "-wd" | "-o" | "-i")
            || VALUE_PARAMS.iter().any(|p| name.len() >= 3 && p.starts_with(name.as_str()));
        at += if takes_value && glued.is_none() { 2 } else { 1 };
    }
    if only_asks_for_help(args) {
        return NestedScript::None;
    }
    NestedScript::Unreadable(UNREADABLE_STDIN)
}

/// A POSIX shell's `-c` may sit in a cluster of short options (`-ec`, `-lc`, `-xc`); without it the first operand is a
/// script file, and with no operand it reads its input. `-o`/`-O` (and `+o`/`+O`) and the rc-file options take a value.
fn posix_shell_script(args: &[String]) -> NestedScript {
    static CLUSTER_WITH_C: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-[a-zA-Z]*c[a-zA-Z]*$").unwrap());
    let mut at = 0usize;
    while at < args.len() {
        let arg = args[at].as_str();
        if CLUSTER_WITH_C.is_match(arg) || arg == "--command" {
            let text = args[at + 1..].join(" ");
            return if text.is_empty() { NestedScript::None } else { script(text, Dialect::Bash, false) };
        }
        if arg == "-s" {
            return NestedScript::Unreadable(UNREADABLE_STDIN);
        }
        if matches!(arg, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            at += 2;
            continue;
        }
        if !arg.starts_with('-') && !arg.starts_with('+') {
            return NestedScript::None;
        }
        at += 1;
    }
    if only_asks_for_help(args) {
        return NestedScript::None;
    }
    NestedScript::Unreadable(UNREADABLE_STDIN)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }
    fn text(prog: &str, args: &str, d: Dialect) -> Option<String> {
        match nested_script(prog, &w(args), d) {
            NestedScript::Script { script, .. } => Some(script),
            _ => None,
        }
    }
    fn unreadable(prog: &str, args: &str, d: Dialect) -> bool {
        matches!(nested_script(prog, &w(args), d), NestedScript::Unreadable(_))
    }

    #[test]
    fn cmd_run_switch_spellings() {
        let ps = Dialect::PowerShell;
        assert_eq!(text("cmd", "/c rd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "/crd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "/q/c rd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "/d /s /c rd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "/v:on /c rd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "//c rd x", Dialect::Bash).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "/K rd x", ps).as_deref(), Some("rd x"));
        assert_eq!(text("cmd", "= /c rd x", ps).as_deref(), Some("rd x"));
        assert!(unreadable("cmd", "", ps) && unreadable("cmd", "/q", ps));
        assert!(!unreadable("cmd", "/?", ps));
    }

    #[test]
    fn powershell_and_posix_shell_spellings() {
        let ps = Dialect::PowerShell;
        assert_eq!(text("powershell", "-NoProfile -Command Remove-Item x", ps).as_deref(), Some("Remove-Item x"));
        assert_eq!(text("pwsh", "-c Remove-Item x", ps).as_deref(), Some("Remove-Item x"));
        assert_eq!(text("pwsh", "-com Remove-Item x", ps).as_deref(), Some("Remove-Item x"));
        assert!(unreadable("powershell", "-enc AAAA", ps) && unreadable("powershell", "-EncodedCommand AAAA", ps));
        assert!(unreadable("powershell", "-Command -", ps) && unreadable("powershell", "-NoProfile", ps));
        assert_eq!(nested_script("powershell", &w("-File x.ps1"), ps), NestedScript::None);
        assert_eq!(nested_script("powershell", &w("-NoProfile x.ps1"), ps), NestedScript::None);
        assert_eq!(text("powershell", "-ExecutionPolicy Bypass -Command Remove-Item x", ps).as_deref(), Some("Remove-Item x"));
        assert_eq!(text("powershell", "-ep Bypass -c Remove-Item x", ps).as_deref(), Some("Remove-Item x"));
        let b = Dialect::Bash;
        assert_eq!(text("bash", "-ec rm x", b).as_deref(), Some("rm x"));
        assert_eq!(text("bash", "-lc rm x", b).as_deref(), Some("rm x"));
        assert_eq!(text("sh", "-c rm x", b).as_deref(), Some("rm x"));
        assert_eq!(text("bash", "-o pipefail -c rm x", b).as_deref(), Some("rm x"));
        assert_eq!(nested_script("bash", &w("script.sh"), b), NestedScript::None);
        assert!(unreadable("bash", "", b) && unreadable("bash", "-s", b) && unreadable("bash", "-e", b));
        assert!(!unreadable("bash", "--version", b));
    }

    #[test]
    fn invoke_expression_eval_and_forfiles() {
        assert_eq!(text("iex", "Remove-Item x", Dialect::PowerShell).as_deref(), Some("Remove-Item x"));
        assert!(unreadable("iex", "$code", Dialect::PowerShell));
        assert_eq!(text("eval", "rm x", Dialect::Bash).as_deref(), Some("rm x"));
        match nested_script("forfiles", &w("/p C:\\x /c cmd"), Dialect::Cmd) {
            NestedScript::Script { script, unknown_folder, .. } => assert!(script == "cmd" && unknown_folder),
            other => panic!("{other:?}"),
        }
        assert_eq!(nested_script("git", &w("status"), Dialect::Bash), NestedScript::None);
    }
}
