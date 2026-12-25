//! The script a command hands to another interpreter: a nested shell's `-c` / `/c` / `-Command` script, PowerShell's
//! `Invoke-Expression`, bash's `eval`, and `forfiles /c`. A script that cannot be read (encoded, piped in, built at
//! run time) fails closed.

use super::{shell_groups::GROUP_WORD, shell_words::Dialect};
use regex::Regex;
use std::sync::LazyLock;

/// What a command hands to another interpreter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NestedScript {
    /// Nothing: an ordinary command, or a shell running a script file.
    None,
    /// A script to judge with `dialect`'s quoting, run in `folder`.
    Script { script: String, dialect: Dialect, folder: ScriptFolder },
    /// A script that cannot be read from the command; the reason says why.
    Unreadable(&'static str),
}

/// Where a nested script runs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScriptFolder {
    /// The shell's own folder.
    Same,
    /// A folder the command names (`pwsh -WorkingDirectory dir`).
    At(String),
    /// A folder the command does not spell out (`forfiles` runs it in each matched file's folder).
    Unknown,
}

const UNREADABLE_STDIN: &str = "it runs a shell that reads its commands from its input";
const UNREADABLE_BUILT: &str = "it runs a script built at run time";

const UNREADABLE_OPTIONS: &str = "it runs a shell with options that cannot be checked";

/// A script file operand that may really be the shell's input or a command's output (`/dev/stdin`, `/dev/./stdin`,
/// `/proc/$$/fd/0`, `<(…)`, `-`): not read.
fn script_from_input(operand: &str) -> bool {
    operand == "-" || operand.contains(GROUP_WORD) || operand.contains("/dev/") || operand.contains("/proc/")
}

/// The script `prog` (a base name) runs with `args`, in a command split by `dialect`.
pub(crate) fn nested_script(prog: &str, args: &[String], dialect: Dialect) -> NestedScript {
    match prog {
        "cmd" => cmd_script(args),
        "pwsh" | "powershell" => powershell_script(args),
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => posix_shell_script(prog == "fish", args),
        "eval" if dialect == Dialect::Bash && !args.is_empty() => {
            let skip = usize::from(args[0] == "--");
            script(args[skip..].join(" "), Dialect::Bash, ScriptFolder::Same)
        }
        "source" | "." if dialect == Dialect::Bash => match args.first() {
            Some(first) if first.starts_with('-') => NestedScript::Unreadable(UNREADABLE_OPTIONS),
            Some(file) if script_from_input(file) => NestedScript::Unreadable(UNREADABLE_BUILT),
            _ => NestedScript::None,
        },
        "iex" | "invoke-expression" if dialect == Dialect::PowerShell => {
            // `-Command` in any abbreviation, also with its value after `:` (`-c:'…'`), names the script.
            let mut parts: Vec<String> = Vec::new();
            for a in args {
                let lower = a.to_ascii_lowercase();
                let (name, value) = lower.split_once(':').map_or((lower.as_str(), None), |(n, _)| (n, a.split_once(':').map(|(_, v)| v)));
                if name.len() >= 2 && "-command".starts_with(name) {
                    parts.extend(value.map(str::to_owned));
                } else {
                    parts.push(a.clone());
                }
            }
            let text = parts.join(" ");
            if text.trim().is_empty() || text.contains('$') {
                NestedScript::Unreadable("it runs a script built at run time (Invoke-Expression)")
            } else {
                script(text, Dialect::PowerShell, ScriptFolder::Same)
            }
        }
        "forfiles" => {
            for (at, a) in args.iter().enumerate() {
                let lower = a.to_ascii_lowercase();
                if lower == "/c" || lower == "-c" {
                    return match args.get(at + 1) {
                        Some(cmd) => script(cmd.clone(), Dialect::Cmd, ScriptFolder::Unknown),
                        None => NestedScript::None,
                    };
                }
                if (lower.starts_with("/c") || lower.starts_with("-c")) && a.len() > 2 {
                    return script(a[2..].to_owned(), Dialect::Cmd, ScriptFolder::Unknown);
                }
            }
            NestedScript::None
        }
        _ => NestedScript::None,
    }
}

fn script(text: String, dialect: Dialect, folder: ScriptFolder) -> NestedScript {
    if text.trim() == "-" {
        return NestedScript::Unreadable(UNREADABLE_STDIN);
    }
    // `bash -c "$(cat <<'EOF' … EOF)"`, `eval "$(curl …)"`: what runs is known only when it runs.
    if text.contains(GROUP_WORD) {
        return NestedScript::Unreadable(UNREADABLE_BUILT);
    }
    NestedScript::Script { script: text, dialect, folder }
}

/// Asking a shell only for its version or help reads no commands.
fn only_asks_for_help(args: &[String]) -> bool {
    // Alone only: `bash -v -c '…'` is verbose, not a version question.
    args.len() == 1
        && args.iter().any(|a| {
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
            return if text.trim().is_empty() { NestedScript::None } else { script(text, Dialect::Cmd, ScriptFolder::Same) };
        }
        if !arg.starts_with('/') {
            break;
        }
        if !cmd_known_switch(arg) {
            return NestedScript::Unreadable(UNREADABLE_OPTIONS);
        }
    }
    if args.iter().all(|a| a.starts_with('/') || separator(a)) && !only_asks_for_help(args) {
        return NestedScript::Unreadable(UNREADABLE_STDIN);
    }
    NestedScript::None
}

/// cmd's switches before its run switch: `/a /u /q /d /s`, `/e:on|off`, `/f:on|off`, `/v:on|off`, `/t:fg` (Git Bash
/// doubles the slash).
fn cmd_known_switch(arg: &str) -> bool {
    static KNOWN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^//?([aqusd]|[efv]:(on|off)|t:[0-9a-f]{1,2}|\?)$").unwrap());
    KNOWN.is_match(arg)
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
    if only_asks_for_help(args) {
        return NestedScript::None;
    }
    let prefix_of = |full: &str, name: &str| name.len() >= 2 && full.starts_with(name);
    // `-WorkingDirectory dir` (`-wd`) runs the script in `dir`.
    let mut folder = ScriptFolder::Same;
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
                script(args[at..].join(" "), Dialect::PowerShell, folder)
            };
        }
        if prefix_of("-command", &name) || prefix_of("-commandwithargs", &name) || name == "-cwa" {
            let mut parts: Vec<String> = glued.into_iter().collect();
            parts.extend(args[at + 1..].iter().cloned());
            return script(parts.join(" "), Dialect::PowerShell, folder);
        }
        if name == "-wd" || (name.len() >= 3 && "-workingdirectory".starts_with(name.as_str())) {
            let dir = glued.clone().or_else(|| args.get(at + 1).cloned()).unwrap_or_default();
            folder = if dir.is_empty() || dir.contains(['$', '~', '%', '`']) { ScriptFolder::Unknown } else { ScriptFolder::At(dir) };
        }
        if prefix_of("-encodedcommand", &name) || name == "-ec" {
            return NestedScript::Unreadable("it runs an encoded script that cannot be read");
        }
        if prefix_of("-file", &name) {
            return NestedScript::None;
        }
        let takes_value = matches!(name.as_str(), "-ep" | "-ex" | "-w" | "-wd" | "-o" | "-i")
            || VALUE_PARAMS.iter().any(|p| name.len() >= 3 && p.starts_with(name.as_str()));
        const FLAGS: [&str; 8] = ["-noprofile", "-noninteractive", "-nologo", "-noexit", "-sta", "-mta", "-login", "-help"];
        let flag = matches!(name.as_str(), "-nop" | "-noni" | "-nol" | "-noe" | "-l" | "-h" | "-?")
            || FLAGS.iter().any(|p| name.len() >= 3 && p.starts_with(name.as_str()));
        if !takes_value && !flag {
            return NestedScript::Unreadable(UNREADABLE_OPTIONS);
        }
        at += if takes_value && glued.is_none() { 2 } else { 1 };
    }
    if only_asks_for_help(args) {
        return NestedScript::None;
    }
    NestedScript::Unreadable(UNREADABLE_STDIN)
}

/// A POSIX shell's `-c` may sit in a cluster of short options (`-ec`, `-lc`, `-xc`); without it the first operand is a
/// script file, and with no operand it reads its input. `-o`/`-O` (and `+o`/`+O`) and the rc-file options take a value.
fn posix_shell_script(fish: bool, args: &[String]) -> NestedScript {
    // Short options a POSIX shell takes (`-c` among them, alone or in a cluster such as `-ec`); fish's `-C` runs a
    // command, bash's is noclobber.
    static CLUSTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-+][abceEfhHiklmnpPtTuvxBC]+$").unwrap());
    static FISH_SHORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-[cCilnNP]+$").unwrap());
    const LONG_FLAGS: [&str; 10] = [
        "--login", "--norc", "--noprofile", "--posix", "--restricted", "--verbose", "--noediting", "--interactive",
        "--no-config", "--private",
    ];
    if only_asks_for_help(args) {
        return NestedScript::None;
    }
    let mut at = 0usize;
    while at < args.len() {
        let arg = args[at].as_str();
        let runs_command = if fish {
            matches!(arg, "--command" | "--init-command") || (FISH_SHORT.is_match(arg) && arg.contains(['c', 'C']))
        } else {
            arg == "--command" || (arg.starts_with('-') && CLUSTER.is_match(arg) && arg.contains('c'))
        };
        if runs_command {
            let text = args[at + 1..].join(" ");
            return if text.is_empty() { NestedScript::None } else { script(text, Dialect::Bash, ScriptFolder::Same) };
        }
        if arg == "-s" {
            return NestedScript::Unreadable(UNREADABLE_STDIN);
        }
        if matches!(arg, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            at += 2;
            continue;
        }
        if arg == "--" {
            at += 1;
            break;
        }
        if !arg.starts_with('-') && !arg.starts_with('+') {
            break;
        }
        let known = if fish { FISH_SHORT.is_match(arg) } else { CLUSTER.is_match(arg) } || LONG_FLAGS.contains(&arg);
        if !known {
            return NestedScript::Unreadable(UNREADABLE_OPTIONS);
        }
        at += 1;
    }
    if let Some(operand) = args.get(at) {
        // `bash /dev/stdin <<EOF`, `bash <(cat …)`: the "file" may be the shell's input or a command's output.
        return if script_from_input(operand) { NestedScript::Unreadable(UNREADABLE_BUILT) } else { NestedScript::None };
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
        assert_eq!(text("bash", "-v -c rm x", b).as_deref(), Some("rm x"), "-v with -c is verbose");
        assert_eq!(text("bash", "-C -c rm x", b).as_deref(), Some("rm x"), "bash -C is noclobber");
        assert!(unreadable("bash", "--debugger -c rm", b) && unreadable("bash", "/dev/./stdin", b));
        assert!(unreadable("source", "-- /dev/stdin", b) && unreadable("cmd", "/x /c rd", ps));
        assert!(unreadable("powershell", "-Foo -c x", ps));
    }

    #[test]
    fn invoke_expression_eval_and_forfiles() {
        assert_eq!(text("iex", "Remove-Item x", Dialect::PowerShell).as_deref(), Some("Remove-Item x"));
        assert!(unreadable("iex", "$code", Dialect::PowerShell));
        assert_eq!(text("eval", "rm x", Dialect::Bash).as_deref(), Some("rm x"));
        match nested_script("forfiles", &w("/p C:\\x /c cmd"), Dialect::Cmd) {
            NestedScript::Script { script, folder, .. } => assert!(script == "cmd" && folder == ScriptFolder::Unknown),
            other => panic!("{other:?}"),
        }
        // `forfiles /c"cmd /c echo"` reaches here as one word, its quotes gone.
        match nested_script("forfiles", &["/ccmd /c echo".to_owned()], Dialect::Cmd) {
            NestedScript::Script { script, .. } => assert_eq!(script, "cmd /c echo"),
            other => panic!("{other:?}"),
        }
        assert_eq!(text("iex", "-c Remove-Item x", Dialect::PowerShell).as_deref(), Some("Remove-Item x"));
        assert_eq!(text("iex", "-Command:Remove-Item x", Dialect::PowerShell).as_deref(), Some("Remove-Item x"));
        assert_eq!(text("eval", "-- rm x", Dialect::Bash).as_deref(), Some("rm x"));
        // A script known only when it runs, or a script "file" that is the shell's input, cannot be read.
        assert!(unreadable("bash", "-c $()", Dialect::Bash) && unreadable("eval", "$()", Dialect::Bash));
        assert!(unreadable("bash", "/dev/stdin", Dialect::Bash) && unreadable("bash", "$()", Dialect::Bash));
        assert!(unreadable("source", "/dev/stdin", Dialect::Bash) && unreadable(".", "$()", Dialect::Bash));
        assert_eq!(nested_script("source", &w("venv/bin/activate"), Dialect::Bash), NestedScript::None);
        match nested_script("pwsh", &w("-wd C:\\Users\\bob -c Remove-Item x"), Dialect::PowerShell) {
            NestedScript::Script { folder, .. } => assert_eq!(folder, ScriptFolder::At("C:\\Users\\bob".into())),
            other => panic!("{other:?}"),
        }
        assert_eq!(nested_script("git", &w("status"), Dialect::Bash), NestedScript::None);
    }
}
