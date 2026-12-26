//! `ppm_cli_reference` tool (`ppm-cli-reference.ts` + `ppm-cli-routing.ts`, pin `76b70b9d1`).
use crate::Server;
use serde_json::Value;
use std::path::Path;

const PPM_CLI_REFERENCE: &str = include_str!("cli-reference.md");

const SERVER_COMMANDS: &[&str] = &[
    "config set",
    "projects add", "projects remove", "projects rename", "projects move", "projects color", "projects icon",
    "projects reorder", "projects clone", "projects settings get", "projects settings set",
    "schedule run-now", "schedule export", "schedule import", "schedule state", "schedule set-state", "schedule owners",
    "chat create", "chat rename", "chat pin", "chat unpin", "chat tag", "chat untag", "chat read", "chat unread",
    "chat stop", "chat delete", "chat fork", "chat account", "chat cleanup", "chat mode",
    "chat changes list", "chat changes diff", "chat changes keep", "chat changes reopen", "chat changes revert",
    "chat changes undo", "chat turns", "chat revert-turn",
    "tags list", "tags add", "tags rename", "tags remove",
    "manager list", "manager assign", "manager unassign",
    "git status", "git log", "git diff", "git stage", "git unstage", "git discard", "git commit",
    "git undo discard", "git undo commit", "git fetch", "git pull", "git push", "git publish",
    "git branch create", "git branch checkout", "git branch delete", "git branch merge",
    "git cherry-pick", "git revert", "git tag", "git abort", "git continue",
    "git stash save", "git stash list", "git stash apply", "git stash pop", "git stash drop",
    "git worktree list", "git worktree add", "git worktree remove", "git worktree prune",
    "db add", "db edit", "db remove", "db test", "db duplicate", "db import",
    "theme get", "theme set", "theme list", "theme import", "theme remove", "theme rename",
    "ai get", "ai set", "ai providers", "ai probe", "ai models",
    "keybindings list", "keybindings set", "keybindings reset",
    "proxy get", "proxy set", "proxy key generate", "device-name",
    "settings files get", "settings files set",
    "settings query-audit get", "settings query-audit set", "settings query-audit clear", "settings trace set",
    "notify get", "notify set", "notify delay", "notify ntfy set", "notify ntfy remove", "notify ntfy test",
    "notify telegram chats", "notify telegram remove", "notify telegram connect", "notify push test",
    "telegram-bot get", "telegram-bot set", "telegram-bot remove", "telegram-bot test",
    "ppmbot get", "ppmbot set", "ppmbot token", "ppmbot chats", "ppmbot revoke", "ppmbot connect",
    "mcp list", "mcp add", "mcp edit", "mcp remove", "mcp import",
    "accounts list", "accounts pick", "accounts verify", "accounts rename", "accounts priority", "accounts enable", "accounts disable",
    "accounts remove", "accounts settings",
    "ext list", "ext install", "ext remove", "ext enable", "ext disable", "ext dev", "ext run",
    "lsp list", "lsp install", "lsp remove",
    "speech status", "speech install", "speech remove",
    "speech learned list", "speech learned remove", "speech learned restore",
    "vault status", "vault lock",
    "db driver list", "db driver install", "db driver remove",
    "jira config set", "jira config show", "jira config remove", "jira config test",
    "jira watch add", "jira watch list", "jira watch enable", "jira watch disable", "jira watch remove",
    "jira watch test", "jira watch pull", "jira results", "jira results delete", "jira track",
    "system processes", "system process", "system kill", "system signal", "system resources",
    "system services", "system service",
    "design list", "design create", "design rename", "design delete", "design history", "design restore", "design export", "design share create", "design share list", "design share revoke",
    "logs issues", "logs issues analyze", "logs issues auto", "logs issues dismiss", "logs issues undismiss", "logs report draft",
    "schedule add", "schedule edit", "schedule rm", "schedule enable", "schedule disable",
    "group-chat list", "group-chat show", "group-chat create", "group-chat set",
    "group-chat members add", "group-chat members edit", "group-chat members remove",
    "group-chat message", "group-chat stop", "group-chat resume", "group-chat delete",
    "teams list", "teams delete",
    "cloud link", "cloud unlink", "cloud alias set", "cloud alias remove",
    "forward list", "forward start", "forward stop",
    "console-host status", "console-host off",
    "spec list", "spec status", "spec new", "spec approve", "spec checks", "spec run", "spec stop", "spec reset", "spec call",
];

const DIRECT_ALLOWED_COMMANDS: &[&str] = &[
    "start", "stop", "down", "restart", "status", "open", "logs", "report", "init", "upgrade",
    "autostart enable", "autostart disable", "autostart status",
    "cloud login", "cloud logout", "cloud status", "cloud devices", "cloud alias get",
    "skills", "skills list", "skills search", "skills info", "export skill",
    "backup", "restore",
    "config get", "projects list", "accounts add",
    "chat list", "chat send", "chat resume",
    "db list", "db tables", "db schema", "db data", "db query", "db run",
    "schedule list", "schedule runs", "schedule logs",
    "chat trace", "notify feed", "db history",
];

const TOOLS_INSTEAD_OF_CLI: &[(&str, &[&str])] = &[
    (
        "Git (instead of `ppm git`)",
        &[
            "git_status", "git_log", "git_diff", "git_branches", "git_stage", "git_discard", "git_undo",
            "git_commit", "git_sync", "git_branch", "git_stash", "git_history",
        ],
    ),
    (
        "Schedules (instead of `ppm schedule`)",
        &["schedules_list", "schedule_get", "schedule_save", "schedule_delete", "schedule_run_now", "schedule_propose_script"],
    ),
    (
        "Port forwards and PPM's own public link (instead of `ppm forward`)",
        &["tunnels_status", "port_forward_start", "port_forward_stop", "public_link_set"],
    ),
    (
        "Projects (instead of `ppm projects` add, rename, move, color, remove)",
        &["projects_list", "project_add", "project_update", "project_remove"],
    ),
    (
        "Chats (instead of `ppm chat` stop, rename, pin, tag, read, delete, changes, revert-turn)",
        &["chat_stop", "chat_organize", "chat_delete", "chat_changes", "chat_changes_answer"],
    ),
    (
        "Extensions (instead of `ppm ext` list, run, install)",
        &["ext_list", "ext_run", "ext_install"],
    ),
    (
        "Worktrees, a stopped rebase or merge, local tags (instead of `ppm git worktree`, `continue`, `abort`, `tag`)",
        &["git_worktree"],
    ),
    (
        "Designs (instead of `ppm design create`)",
        &["design_create"],
    ),
    (
        "The Remote Desktop service's emergency stop (instead of `ppm console-host off`)",
        &["console_host_off"],
    ),
    (
        "Claude accounts (instead of `ppm accounts enable`, `disable`, `pick`)",
        &["account_set_enabled", "account_pick", "chat_account_status"],
    ),
    (
        "Jira (instead of `ppm jira config show`, `test`)",
        &["jira_config_get", "jira_config_test"],
    ),
    (
        "Database connections (instead of `ppm db` add, edit, remove, test)",
        &["db_connection_save", "db_connection_delete", "db_connection_test"],
    ),
    (
        "A command for the user to run in a terminal they see (instead of running it in your own shell)",
        &["terminal_type"],
    ),
];

/// The Assistant's shell carries a chat token, which reaches the server's `logs issues` route and nothing else of the
/// Assistant's (`chat_cli_token_routes`): every other command below that goes through the server answers 403.
const SHELL_TOKEN_NOTE: &str = "Your shell's `ppm` carries a narrow chat token, not the user's: of the commands that go through the running server, only `ppm logs issues` works from it; every other one is refused (403). Do not retry a refused command. The commands that need no server work as listed.";

const USER_ONLY_STEPS: &[(&str, &str)] = &[
    ("Remote desktop consent (screen sharing and input permissions on the host)", "the Remote Desktop window, and Settings → Remote Desktop"),
    ("Pairing an Android device", "the Android tab"),
    ("Allowing push notifications on a device", "Settings → Notifications, on that device"),
    ("Signing in to Cloudflare for PPM's own domain", "Settings → Remote Access → Public link"),
    ("Signing in to Tailscale", "Settings → Remote Access → Tailscale"),
    ("Signing in to or out of PPM Cloud", "the Share button → PPM Cloud, or `ppm cloud login` / `ppm cloud logout` at the user's own terminal"),
];

pub(crate) struct PpmInstance {
    pub ppm_dir: String,
    pub db_file: String,
    pub profile: Option<String>,
    pub command: String,
}

fn quote(path: &str) -> String {
    if path.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", path.replace('"', "\\\""))
    } else {
        path.to_owned()
    }
}

pub(crate) fn current_instance(s: &Server) -> PpmInstance {
    let profile = s.profile_name().map(str::to_owned);
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ppm".into());
    PpmInstance {
        ppm_dir: s.home.to_string_lossy().into_owned(),
        db_file: s.home.join(&s.db_file).to_string_lossy().into_owned(),
        profile,
        command: quote(&exe),
    }
}

fn cmd_list(paths: &[&str]) -> String {
    paths.iter().map(|p| format!("ppm {p}")).collect::<Vec<_>>().join(", ")
}

fn db_basename(path: &str) -> &str {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path)
}

pub(crate) fn header(instance: &PpmInstance, provider: Option<&str>) -> String {
    let base = db_basename(&instance.db_file);
    let target = format!("→ PPM {} ({base}) at 127.0.0.1:<port>", instance.profile.as_deref().unwrap_or("default"));
    let mut lines: Vec<String> = vec![
        "# Running `ppm` from this Assistant".into(),
        "".into(),
        format!("This PPM keeps its data in {} (database {base}). Invoke the CLI as: {}", instance.ppm_dir, instance.command),
        "Your shell already names this PPM (PPM_HOME, PPM_PROFILE, PPM_INSTANCE_ID): do not pass --profile or --instance.".into(),
        "Every shell command asks the user first; say what the command does when you ask.".into(),
        format!("A command that goes through the server prints the PPM it reached on stderr: `{target}`."),
        "If that line names another database, stop and tell the user. A command that would change another PPM's".into(),
        "database is refused from here.".into(),
        "".into(),
        "## How a command finds its PPM".into(),
        "- The database: PPM_HOME is the folder and PPM_PROFILE the profile (`ppm.db` by default, `ppm.<profile>.db` otherwise).".into(),
        "- The server: every running PPM writes `server-endpoint.<database file>.<pid>.json` into that folder. A command reads".into(),
        "  the live ones for its database, takes the one PPM_INSTANCE_ID names, and checks it is really that PPM (a hello it".into(),
        "  can only answer with the database's token) before it sends the token. It never goes by `.server-port`.".into(),
        "- Writes: while a server holds the database, every write goes through that server, which checks it as PPM's screens".into(),
        "  do and updates them at once. Only when no server provably holds it does a command write the database itself, and".into(),
        "  it says so first. A server that may be there but cannot be verified is a refusal, never a write underneath it.".into(),
        "".into(),
        "## Refusals from an AI chat are advice, not a lock".into(),
        "The commands below marked \"refused from an AI chat\" check a mark your shell carries (PPM_AI_CHAT). Anything that".into(),
        "runs a shell could remove it, so it is not what protects the user. What does is the user's approval of each shell".into(),
        "command, the card each of the Assistant's tools shows, and the running server's own rules for each route. When a".into(),
        "command is refused, do not work around it: tell the user what to do and which pane the refusal names.".into(),
        "".into(),
        "## Secrets".into(),
        "Never put a token, password or API key on a command line or in a message, and never ask the user to paste one to you.".into(),
        "`ppm config set` refuses secret keys for everyone. A command that needs a secret has the user type it at their own".into(),
        "terminal (`--token-prompt`) or leaves it to the pane; every command shows a stored secret redacted.".into(),
        "".into(),
    ];
    if provider == Some("codex") { // provider-lint: allow(Codex sandbox instructions; other providers need none)
        lines.extend([
            "Your shell runs in a read-only sandbox with no network, so a `ppm` command cannot reach PPM from inside it.".into(),
            "Run every `ppm` command with escalated permissions (`sandbox_permissions: \"require_escalated\"` and a".into(),
            "one-line `justification`). The user still approves each one; with the sandbox, the command fails. Once".into(),
            "approved, the command runs outside the sandbox and reaches this PPM on 127.0.0.1 like any other.".into(),
            "".into(),
        ]);
    }
    lines.extend([
        "## Use the Assistant's tools instead".into(),
        "These areas have tools of their own. They go through the running server's own checks, update PPM's".into(),
        "screens at once, and show the user a card that says what will change. Use them, not the commands below:".into(),
    ]);
    for (area, tools) in TOOLS_INSTEAD_OF_CLI {
        lines.push(format!("- {area}: {}", tools.join(", ")));
    }
    lines.extend([
        "".into(),
        "## Your shell reaches almost nothing through the server".into(),
        SHELL_TOKEN_NOTE.into(),
        "What no tool covers: tell the user which PPM screen does it, or the command to type at their own terminal.".into(),
        "`ppm git` stages, unstages and discards whole files; staging single blocks of a file is done in PPM's Source Control.".into(),
        "".into(),
        "## Commands that go through the running server".into(),
        "They change the running PPM itself, with the checks PPM's screens make. From your shell they are refused (see".into(),
        "above): this list says what the user can run at their own terminal.".into(),
        format!("- {}", cmd_list(SERVER_COMMANDS)),
        "- schedule run-now: prefer the schedule_run_now tool".into(),
        "- schedule add/edit/enable: refused from an AI chat; use schedule_save, or schedule_propose_script for a script (the user sees a card). rm and disable: prefer schedule_delete and schedule_save".into(),
        "- design delete only says what would go unless given --yes; design export saves a file with -o".into(),
        "- logs report draft prints a draft; posting it on GitHub stays with the user".into(),
        "- projects add/rename/move/remove: prefer project_add, project_update and project_remove".into(),
        "- chat stop/rename/pin/tag/read/delete: prefer chat_stop, chat_organize and chat_delete".into(),
        "- chat stop sends the stop PPM's Stop button sends; chat delete stops a running turn first and deletes nothing if it does not stop".into(),
        "- chat changes/turns/revert-turn: prefer chat_changes and chat_changes_answer; revert-turn prints its preview and writes only with --yes".into(),
        "- manager assign/unassign: refused from an AI chat; use manager_assign and manager_unassign (the user sees a card). They need a running PPM".into(),
        "- git: prefer the git tools; every git command takes -p <project> and --repo <path> (a repository inside the project)".into(),
        "- db add/edit/remove/test: prefer db_connection_save, db_connection_delete and db_connection_test. Neither path sends".into(),
        "  read-only: a new connection is read-only, and the tools cannot make one writable. A shell command can reach any of".into(),
        "  PPM's routes, so there the user's approval of the command is the control. db import is refused from an AI chat".into(),
        "- forward start: refused from an AI chat; use port_forward_start. forward stop stops only a forward this PPM started".into(),
        "- group-chat create, members add, message and resume: refused from an AI chat (they start AI-to-AI turns nobody started)".into(),
        "- cloud link and cloud alias set: refused from an AI chat (a lasting public address for this machine)".into(),
        "".into(),
        "## Commands that need no server".into(),
        "Process control and setup (start, stop, init, autostart, upgrade), reading (list, get, status, logs), and work".into(),
        "outside PPM's live data: SQL on the user's own databases, a backup file, skills on disk, the PPM Cloud sign-in.".into(),
        format!("- {}", cmd_list(DIRECT_ALLOWED_COMMANDS)),
        "- restore: refused from an AI chat (it replaces PPM's whole database); restore --list is not".into(),
        "".into(),
        "## Steps only the user takes (no command)".into(),
        "Each needs the person at a screen or their own sign-in. Say which pane to open; do not try to do it:".into(),
    ]);
    for (step, where_) in USER_ONLY_STEPS {
        lines.push(format!("- {step}: {where_}"));
    }
    lines.push("".into());
    lines.join("\n")
}

/// Cuts the generated reference at `\n## ` headings in declaration order.
fn sections(reference: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = reference.split("\n## ");
    let _preamble = parts.next();
    for raw in parts {
        let part = format!("## {raw}");
        let heading = match part.find('\n') {
            Some(i) => &part[3..i],
            None => &part[3..],
        };
        let name = if heading.starts_with("Core Commands") {
            "core".to_owned()
        } else if let Some(rest) = heading.strip_prefix("ppm ") {
            rest.split(' ').next().unwrap_or("").to_owned()
        } else {
            heading.to_lowercase()
        };
        out.push((name, part.trim_end().to_owned()));
    }
    out
}

fn group_index(secs: &[(String, String)]) -> String {
    let mut lines = vec![
        "## Command groups".to_owned(),
        "Ask for one with `group` (for example `group: \"config\"`) to see its commands and options.".to_owned(),
    ];
    for (name, text) in secs {
        if name == "tips" {
            continue;
        }
        let heading = match text.find('\n') {
            Some(i) => &text[3..i],
            None => &text[3..],
        };
        let count = text.lines().filter(|l| l.starts_with("ppm ")).count();
        let summary = heading.split(" — ").nth(1).unwrap_or(heading);
        let plural = if count == 1 { "" } else { "s" };
        lines.push(format!("- {name}: {summary} ({count} command{plural})"));
    }
    lines.join("\n")
}

pub(crate) fn render(instance: &PpmInstance, provider: Option<&str>, group: Option<&str>) -> String {
    let head = header(instance, provider);
    let secs = sections(PPM_CLI_REFERENCE);
    let Some(group) = group.filter(|g| !g.is_empty()) else {
        return format!("{head}\n{}\n", group_index(&secs));
    };
    let wanted = group.trim().to_lowercase();
    if let Some((_, section)) = secs.iter().find(|(n, _)| *n == wanted) {
        let tips = secs.iter().find(|(n, _)| n == "tips").map(|(_, t)| t.as_str()).unwrap_or("");
        format!("{head}\n{section}\n{tips}\n")
    } else {
        format!("{head}\nNo command group \"{group}\". {}\n", group_index(&secs))
    }
}

pub(crate) fn call(s: &Server, args: &Value, provider: Option<&str>) -> Result<String, String> {
    let group = match args.get("group") {
        None => None,
        Some(v) => match v.as_str() {
            Some(g) if g.encode_utf16().count() <= 40 => Some(g),
            _ => return Err("group must be a command group's name, such as \"config\" or \"core\"".into()),
        },
    };
    Ok(render(&current_instance(s), provider, group))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_instance() -> PpmInstance {
        PpmInstance {
            ppm_dir: "/tmp/ppm".into(),
            db_file: "/tmp/ppm/ppm.db".into(),
            profile: None,
            command: "ppm".into(),
        }
    }

    #[test]
    fn renders_index_named_group_unknown_group_and_codex_note() {
        let idx = render(&sample_instance(), Some("claude"), None);
        assert!(idx.contains("## Command groups"));
        assert!(idx.contains("- core: Core Commands (Server & system management)"));
        assert!(idx.contains("- config: Get or set PPM configuration (2 commands)"));
        assert!(idx.contains("- cloud: PPM Cloud (9 commands)"));
        assert!(!idx.contains("sandbox_permissions"));

        let cfg = render(&sample_instance(), Some("codex"), Some("CONFIG"));
        assert!(cfg.contains("sandbox_permissions"));
        assert!(cfg.contains("## ppm config — Get or set PPM configuration"));
        assert!(cfg.contains("## Tips"));

        let unknown = render(&sample_instance(), Some("claude"), Some("bogus"));
        assert!(unknown.contains("No command group \"bogus\". ## Command groups"));
    }

    #[test]
    fn schedule_logs_is_a_read_an_ai_chat_may_run() {
        assert!(DIRECT_ALLOWED_COMMANDS.contains(&"schedule logs"));
        assert!(!SERVER_COMMANDS.contains(&"schedule logs"));
        let group = render(&sample_instance(), Some("claude"), Some("schedule"));
        assert!(group.contains("ppm schedule logs <id>\n  Show what a schedule's runs printed, secrets masked\n  --run <runId> — Only this run\n"));
        assert!(!group.contains("ppm schedule logs <id>\n  Show what a schedule's runs printed, secrets masked. Refused"));
    }

    #[test]
    fn the_trace_feed_history_and_run_log_reads_are_ones_an_ai_chat_may_run() {
        for path in ["chat trace", "notify feed", "db history", "status"] {
            assert!(DIRECT_ALLOWED_COMMANDS.contains(&path), "{path}");
            assert!(!SERVER_COMMANDS.contains(&path), "{path}");
        }
        let chat = render(&sample_instance(), Some("claude"), Some("chat"));
        assert!(chat.contains("ppm chat trace <session-id>\n  Show what a chat's runs recorded in the session trace, newest last, secrets masked\n"), "{chat}");
        let notify = render(&sample_instance(), Some("claude"), Some("notify"));
        assert!(notify.contains("ppm notify feed\n  Show the notifications PPM sent, newest first, secrets masked\n"), "{notify}");
        let db = render(&sample_instance(), Some("claude"), Some("db"));
        assert!(db.contains("ppm db history <name>\n  Show the statements PPM recorded for a saved connection, newest first, secrets masked\n"), "{db}");
        let core = render(&sample_instance(), Some("claude"), Some("core"));
        assert!(core.contains("  --runs — Show the server's recent runs"), "{core}");
    }

    /// The Assistant's shell `ppm` no longer reaches the extension, worktree and design routes: the reference sends it to
    /// the session tools that do the same through the server.
    #[test]
    fn the_extension_worktree_and_design_commands_point_at_their_tools() {
        let idx = render(&sample_instance(), Some("claude"), None);
        for tool in ["ext_list", "ext_run", "ext_install", "git_worktree", "design_create"] {
            assert!(idx.contains(tool), "{tool}");
        }
        assert!(!idx.contains("(worktrees, for instance)"), "{idx}");
        assert!(idx.contains(SHELL_TOKEN_NOTE), "the reference says the shell reaches only `logs issues`: {idx}");
        let every: Vec<&str> = TOOLS_INSTEAD_OF_CLI.iter().flat_map(|(_, t)| t.iter().copied()).collect();
        let sessions = crate::specs::mcp::session_tool_names();
        for tool in ["ext_list", "ext_run", "ext_install", "git_worktree", "design_create"] {
            assert!(every.contains(&tool) && sessions.iter().any(|s| s == tool), "{tool}");
        }
    }

    /// `ppm console-host off`, `ppm accounts enable/disable/pick` and `ppm jira config test` are refused from the
    /// Assistant's shell: the reference names the Assistant tools that do the same.
    #[test]
    fn the_console_account_and_jira_commands_point_at_their_tools() {
        let idx = render(&sample_instance(), Some("claude"), None);
        let defs: Vec<Value> = serde_json::from_str(include_str!("console-account-jira-tools.json")).unwrap();
        for def in &defs {
            let tool = def["name"].as_str().unwrap();
            assert!(idx.contains(tool), "{tool}");
        }
    }

    #[test]
    fn routing_lists_have_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for p in SERVER_COMMANDS.iter().chain(DIRECT_ALLOWED_COMMANDS.iter()) {
            assert!(seen.insert(*p), "duplicate routing path: {p}");
        }
    }

    #[test]
    fn the_delta_to_76b70b9d1_is_in_the_reference_and_in_the_routing() {
        for path in ["chat mode", "console-host status", "console-host off"] {
            assert!(SERVER_COMMANDS.contains(&path), "{path} goes through the server");
            assert!(!DIRECT_ALLOWED_COMMANDS.contains(&path), "{path} is not direct-allowed");
        }
        let idx = render(&sample_instance(), Some("claude"), None);
        assert!(idx.contains("- console-host: Remote Desktop service (sign-in, lock and UAC screens): status and emergency off (2 commands)"));
        let chat = render(&sample_instance(), Some("claude"), Some("chat"));
        assert!(chat.contains("ppm chat mode <session-id> <mode>\n  Switch a chat's permission mode (plan, default, acceptEdits, bypassPermissions); more rights wait for the user's approval on a card\n  -p, --project <name> — The chat's project (default: the one PPM recorded for it)\n  --reason <text> — Why, shown on the card when the chat gets more rights\n"));
        let projects = render(&sample_instance(), Some("claude"), Some("projects"));
        assert!(projects.contains("files.filesExclude '[\"dist\"]', defaultPermissionMode plan)"));
    }

    #[test]
    fn spec_reset_is_a_server_command_in_the_reference() {
        assert!(SERVER_COMMANDS.contains(&"spec reset"));
        assert!(!DIRECT_ALLOWED_COMMANDS.contains(&"spec reset"));
        let spec = render(&sample_instance(), Some("claude"), Some("spec"));
        assert!(
            spec.contains("ppm spec reset <slug> <task-id>\n  Put one task back to not started\n  --project <name> — Project name\n"),
            "{spec}"
        );
    }
}
