//! The `--help` page of every first-level leaf command whose page was hand-written, as TS 76b70b9d1's
//! Commander prints it (`ppm <path> --help`, 80 columns, no TTY). `run_parsed` answers `-h`/`--help` from
//! here before the command runs, so a page cannot drift from TS inside the command that owns it; the
//! paired suite `p15-cli-guard.mjs` (phase 9) compares every one with the TS page.
//!
//! `skills` pages show the working directory as the `--project` default, which TS prints with
//! `JSON.stringify`; `CWD` below marks where it goes.

const CWD: &str = "\u{1}CWD\u{1}";

const PAGES: &[(&str, &str)] = &[
    ("start", "Usage: ppm start [options]\n\nStart the PPM server (background by default)\n\nOptions:\n  --minimal          Minimal workspace: chat, files, editor and settings\n  -p, --port <port>  Port to listen on\n  -s, --share        (deprecated) Tunnel is now always enabled\n  --profile <name>   DB profile name (e.g. 'dev' → ppm.dev.db)\n  --reason <text>    Why PPM is started (free text: the job and card); the PPM\n                     Assistant is told\n  -h, --help         display help for command"),
    ("restart", "Usage: ppm restart [options]\n\nRestart the server (keeps tunnel alive)\n\nOptions:\n  --force          Force resume from paused state\n  --reason <text>  Why PPM is restarted (watchdog, recycle, or free text); the\n                   PPM Assistant is told\n  -h, --help       display help for command"),
    ("status", "Usage: ppm status [options]\n\nShow PPM daemon status\n\nOptions:\n  -a, --all   Show all PPM and cloudflared processes (including untracked)\n  --json      Output as JSON\n  -h, --help  display help for command"),
    ("logs issues", "Usage: ppm logs issues [options] [command]\n\nThe errors and warnings of the last 24 hours, sorted into issues by AI (as the\nLogs window shows them)\n\nOptions:\n  --dismissed               Include dismissed issues\n  --json                    Print JSON\n  -h, --help                display help for command\n\nCommands:\n  analyze [options]         Sort the errors and warnings no issue covers yet,\n                            and wait for the result\n  auto <state>              Turn automatic sorting on or off\n  dismiss <id>              Hide an issue; a later sort keeps it hidden\n  undismiss [options] [id]  Bring a dismissed issue back, or every one with\n                            --all"),
    ("logs issues auto", "Usage: ppm logs issues auto [options] <state>\n\nTurn automatic sorting on or off\n\nOptions:\n  -h, --help  display help for command"),
    ("logs issues dismiss", "Usage: ppm logs issues dismiss [options] <id>\n\nHide an issue; a later sort keeps it hidden\n\nOptions:\n  -h, --help  display help for command"),
    ("logs report", "Usage: ppm logs report [options] [command]\n\nDraft a bug report from issues\n\nOptions:\n  -h, --help                display help for command\n\nCommands:\n  draft [options] <ids...>  Draft a GitHub bug report from issues' lines with\n                            AI, and print it (nothing is posted)\n  help [command]            display help for command"),
    ("logs report draft", "Usage: ppm logs report draft [options] <ids...>\n\nDraft a GitHub bug report from issues' lines with AI, and print it (nothing is\nposted)\n\nOptions:\n  --note <text>  What you saw, for the draft to use\n  --json         Print JSON\n  -h, --help     display help for command"),
    ("report", "Usage: ppm report [options]\n\nReport a bug on GitHub (pre-fills env info + logs)\n\nOptions:\n  -h, --help  display help for command"),
    ("init", "Usage: ppm init [options]\n\nInitialize PPM configuration (interactive or via flags)\n\nOptions:\n  -p, --port <port>  Port to listen on\n  --scan <path>      Directory to scan for git repos\n  --auth             Enable authentication\n  --no-auth          Disable authentication\n  --password <pw>    Set access password\n  --share            Pre-install cloudflared for sharing\n  -y, --yes          Non-interactive mode (use defaults + flags)\n  -h, --help         display help for command"),
    ("projects add", "Usage: ppm projects add [options] <path>\n\nAdd a project to the registry, through the running PPM when one holds the\ndatabase\n\nOptions:\n  -n, --name <name>  Project name (defaults to folder name)\n  -h, --help         display help for command"),
    ("projects remove", "Usage: ppm projects remove [options] <name>\n\nRemove a project from the registry (by name or folder); its files stay on disk\n\nOptions:\n  -h, --help  display help for command"),
    ("projects rename", "Usage: ppm projects rename [options] <name> <newName>\n\nRename a project; its chats and settings stay with it\n\nOptions:\n  -h, --help  display help for command"),
    ("projects move", "Usage: ppm projects move [options] <name> <path>\n\nPoint a project at another folder; the old folder is left as it is\n\nOptions:\n  -h, --help  display help for command"),
    ("projects color", "Usage: ppm projects color [options] <name> <color>\n\nSet a project's colour (#rrggbb), or `none` to clear it\n\nOptions:\n  -h, --help  display help for command"),
    ("projects icon", "Usage: ppm projects icon [options] <name> [file]\n\nSet a project's icon from a PNG, JPEG, GIF or WebP file (2 MB at most), or\n--clear it\n\nOptions:\n  --clear     Remove the project's icon\n  -h, --help  display help for command"),
    ("projects reorder", "Usage: ppm projects reorder [options] <names...>\n\nPut projects in this order; projects not named keep their order after them\n\nOptions:\n  -h, --help  display help for command"),
    ("projects settings", "Usage: ppm projects settings [options] [command]\n\nPer-project settings (file filters, the mode new chats start in)\n\nOptions:\n  -h, --help                display help for command\n\nCommands:\n  get [options] <name>      Print a project's settings as JSON\n  set <name> <key> <value>  Set one setting by its dotted key (e.g.\n                            files.useIgnoreFiles false, files.filesExclude\n                            '[\"dist\"]', defaultPermissionMode plan)\n  help [command]            display help for command"),
    ("projects settings set", "Usage: ppm projects settings set [options] <name> <key> <value>\n\nSet one setting by its dotted key (e.g. files.useIgnoreFiles false,\nfiles.filesExclude '[\"dist\"]', defaultPermissionMode plan)\n\nOptions:\n  -h, --help  display help for command"),
    ("skills list", "Usage: ppm skills list [options]\n\nList all discovered skills and commands\n\nOptions:\n  --json            JSON output\n  --project <path>  Project path (default: \u{1}CWD\u{1})\n  -h, --help        display help for command"),
    ("skills search", "Usage: ppm skills search [options] <query>\n\nFuzzy search skills and commands\n\nOptions:\n  --json            JSON output\n  --project <path>  Project path (default: \u{1}CWD\u{1})\n  -h, --help        display help for command"),
    ("skills info", "Usage: ppm skills info [options] <name>\n\nShow detailed info for a specific skill\n\nOptions:\n  --json            JSON output\n  --project <path>  Project path (default: \u{1}CWD\u{1})\n  -h, --help        display help for command"),
    ("restore", "Usage: ppm restore [options] [backup]\n\nRestore the PPM config database from a snapshot (refused from an AI chat; --list\nis not)\n\nArguments:\n  backup      Snapshot filename or path (default: the newest one)\n\nOptions:\n  --list      List available snapshots and exit\n  --force     Restore even while PPM is running (stop it first when you can)\n  --json      Output as JSON\n  -h, --help  display help for command"),
    ("export skill", "Usage: ppm export skill [options]\n\nExport skill for controlling PPM from AI agents (Claude Code, Codex,\nAntigravity)\n\nOptions:\n  --install        Install to target dir (default scope=user →\n                   ~/.claude/skills/ppm/, ~/.agents/skills/ppm/ or\n                   ~/.gemini/config/skills/ppm/)\n  --scope <scope>  Install scope: user | project (default: \"user\")\n  --output <dir>   Custom output directory (overrides --scope)\n  --format <fmt>   Output format: claude-code | codex | antigravity (default:\n                   \"claude-code\")\n  -h, --help       display help for command"),
    ("config get", "Usage: ppm config get [options] <key>\n\nGet a config value (e.g. port, auth.enabled)\n\nOptions:\n  -h, --help  display help for command"),
    ("config set", "Usage: ppm config set [options] <key> <value>\n\nSet a config value (e.g. port 9090), through the running PPM when one holds the\ndatabase\n\nOptions:\n  -h, --help  display help for command"),
    ("autostart enable", "Usage: ppm autostart enable [options]\n\nRegister PPM to start automatically on boot\n\nOptions:\n  -p, --port <port>  Override port\n  -s, --share        (deprecated) Tunnel is now always enabled\n  --profile <name>   DB profile name\n  --minimal          Start with chat, files, editor and settings\n  -h, --help         display help for command"),
    ("autostart disable", "Usage: ppm autostart disable [options]\n\nRemove PPM auto-start registration\n\nOptions:\n  -h, --help  display help for command"),
    ("autostart status", "Usage: ppm autostart status [options]\n\nShow auto-start status\n\nOptions:\n  --json      Output as JSON\n  -h, --help  display help for command"),
];

/// What an option does with the argument after it (Commander: `<v>` takes it whatever it looks like,
/// `[v]` only when it does not start with `-`).
#[derive(Clone, Copy, PartialEq)]
enum Arity {
    Flag,
    Required,
    Optional,
}

/// The options a page lists, read from its `Options:` rows (`  -p, --port <port>  Port to listen on`).
fn page_options(page: &str) -> Vec<(String, Arity)> {
    let mut out = Vec::new();
    let mut in_options = false;
    for line in page.lines() {
        if line == "Options:" {
            in_options = true;
            continue;
        }
        if in_options && !line.starts_with("  -") && !line.starts_with("   ") {
            in_options = false;
        }
        if !in_options || !line.starts_with("  -") {
            continue;
        }
        let flags = line.trim_start().split("  ").next().unwrap_or("");
        let arity = if flags.contains(" <") {
            Arity::Required
        } else if flags.contains(" [") {
            Arity::Optional
        } else {
            Arity::Flag
        };
        for token in flags.split(", ") {
            if let Some(name) = token.split(' ').next().filter(|n| n.starts_with('-')) {
                out.push((name.to_owned(), arity));
            }
        }
    }
    out
}

/// Commander answers `-h`/`--help` ahead of every other check, but only where it is an option: after
/// `--` it is an operand, and as the argument of an option that takes one (`--name --help`) it is that
/// argument's value.
fn asks_for_help(args: &[String], options: &[(String, Arity)]) -> bool {
    let arity = |name: &str| options.iter().find(|(n, _)| n == name).map(|(_, a)| *a);
    let takes_next = |a: Arity, next: Option<&String>| match a {
        Arity::Required => true,
        Arity::Optional => next.is_some_and(|n| !n.starts_with('-')),
        Arity::Flag => false,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if arg == "--" {
            return false;
        }
        if arg == "--help" || arg == "-h" {
            return true;
        }
        if arg.starts_with("--") {
            if !arg.contains('=') && arity(arg).is_some_and(|a| takes_next(a, args.get(i))) {
                i += 1;
            }
        } else if arg.starts_with('-') && arg.len() > 1 {
            // `-abc`: a value-taking flag swallows the rest (`-p9000`) or the next argument (`-p`).
            let flags: Vec<char> = arg[1..].chars().collect();
            for (k, c) in flags.iter().enumerate() {
                if *c == 'h' {
                    // Help only as the whole remaining token (`-ah`); `-hxyz` / `-ahx` are unknown options.
                    if k + 1 == flags.len() {
                        return true;
                    }
                    break;
                }
                match arity(&format!("-{c}")) {
                    Some(Arity::Flag) => continue,
                    Some(a) => {
                        if k + 1 == flags.len() && takes_next(a, args.get(i)) {
                            i += 1;
                        }
                        break;
                    }
                    None => break,
                }
            }
        }
    }
    false
}

/// Whether `rest` (what follows the command words `path`, e.g. `projects add`) asks for help, reading
/// the command's options from its page so `--name --help` is a value. The commands' own help branches use
/// this, so they cannot disagree with `page_for`. A command with no page here is read with no options.
pub(crate) fn help_requested(path: &str, rest: &[String]) -> bool {
    let mut options = Vec::new();
    let mut prefix = path;
    loop {
        if let Some((_, page)) = PAGES.iter().find(|(p, _)| *p == prefix) {
            options.extend(page_options(page));
        }
        match prefix.rsplit_once(' ') {
            Some((cut, _)) => prefix = cut,
            None => break,
        }
    }
    asks_for_help(rest, &options)
}

/// The page for the leading command words of `args` (the words after `ppm`), when `args` asks for help
/// and that command has a page here. The longest matching path wins (`logs issues auto` over `logs
/// issues`); an option or `--` ends the words. A page that lists sub-commands matches only when the
/// words end there: `logs issues analyze` is that sub-command's, not `logs issues`'s.
pub(crate) fn page_for(args: &[String]) -> Option<String> {
    let words: Vec<&str> = args.iter().map(String::as_str).take_while(|a| !a.starts_with('-')).collect();
    let (path, page) = (1..=words.len())
        .rev()
        .find_map(|n| {
            let path = words[..n].join(" ");
            PAGES
                .iter()
                .find(|(p, page)| *p == path && (n == words.len() || !page.contains("\nCommands:\n")))
        })
        .copied()?;
    // A parent's options count too (`logs` before `issues`), so every page along the path is read.
    let mut options = page_options(page);
    let mut prefix = path;
    while let Some((cut, _)) = prefix.rsplit_once(' ') {
        prefix = cut;
        if let Some((_, parent)) = PAGES.iter().find(|(p, _)| *p == prefix) {
            options.extend(page_options(parent));
        }
    }
    if !asks_for_help(&args[words.len()..], &options) {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let shown = serde_json::to_string(&cwd.to_string_lossy()).ok()?;
    Some(page.replace(CWD, &shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn help_as_an_options_value_is_no_help_flag() {
        // Commander reads `--name --help` as name = "--help" and then runs the command.
        assert!(page_for(&args(&["projects", "add", ".", "--name", "--help"])).is_none());
        assert!(page_for(&args(&["projects", "add", ".", "--name", "x", "--help"])).is_some());
        assert!(page_for(&args(&["projects", "add", ".", "--name=x", "--help"])).is_some());
        assert!(page_for(&args(&["projects", "add", "--help", "."])).is_some());
        assert!(page_for(&args(&["skills", "list", "--project", "--help"])).is_none());
        // a short value option swallows what is attached or what follows; a flag does not
        assert!(page_for(&args(&["start", "-p", "-h"])).is_none());
        assert!(page_for(&args(&["start", "-p9000", "-h"])).is_some());
        assert!(page_for(&args(&["start", "-ph"])).is_none());
        assert!(page_for(&args(&["status", "-ah"])).is_some());
        assert!(page_for(&args(&["status", "-hxyz"])).is_none());
        assert!(page_for(&args(&["status", "-ahx"])).is_none());
    }

    #[test]
    fn options_are_read_from_the_page_rows() {
        let opts = page_options(PAGES.iter().find(|(p, _)| *p == "projects add").unwrap().1);
        assert!(opts.iter().any(|(n, a)| n == "--name" && *a == Arity::Required));
        assert!(opts.iter().any(|(n, a)| n == "-h" && *a == Arity::Flag));
    }

    #[test]
    fn a_page_needs_a_help_flag_and_a_known_path() {
        assert!(page_for(&args(&["start"])).is_none());
        assert!(page_for(&args(&["no-such", "--help"])).is_none());
        assert!(page_for(&args(&["start", "--help"])).unwrap().starts_with("Usage: ppm start [options]"));
        assert!(page_for(&args(&["start", "--port", "9", "-h"])).unwrap().starts_with("Usage: ppm start"));
        assert!(page_for(&args(&["start", "--", "--help"])).is_none());
    }

    /// `ppm start --help` is answered from this page and the option gate from the declaration: one cannot gain an option
    /// the other lacks (`--reason`, ppm-rs only, is dropped from the paired TS comparison by `rust-only-help.mjs`).
    #[test]
    fn the_start_page_is_its_declaration() {
        let page = page_for(&args(&["start", "--help"])).unwrap();
        assert_eq!(page.trim_end(), super::super::family_help::start().trim_end());
        assert!(page_for(&args(&["start", "--reason", "--help"])).is_none(), "--help as the reason's value is no help flag");
    }

    #[test]
    fn the_longest_path_wins() {
        let page = page_for(&args(&["logs", "issues", "auto", "on", "--help"])).unwrap();
        assert!(page.starts_with("Usage: ppm logs issues auto"));
        let page = page_for(&args(&["logs", "issues", "--help"])).unwrap();
        assert!(page.starts_with("Usage: ppm logs issues [options]"));
    }

    #[test]
    fn a_group_page_is_not_borrowed_by_its_sub_commands() {
        assert!(page_for(&args(&["logs", "issues", "analyze", "--help"])).is_none());
        assert!(page_for(&args(&["projects", "settings", "get", "--help"])).is_none());
        assert!(page_for(&args(&["projects", "settings", "--help"])).is_some());
    }

    #[test]
    fn the_skills_pages_show_the_working_directory_as_json() {
        let page = page_for(&args(&["skills", "list", "--help"])).unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert!(page.contains(&format!("(default: {})", serde_json::to_string(&cwd.to_string_lossy()).unwrap())));
        assert!(!page.contains('\u{1}'));
    }
}
