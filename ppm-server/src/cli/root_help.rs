//! `ppm --help`: the root page of TS `76b70b9d1` (`buildProgram` in `src/index.ts`, with the groups of
//! `src/cli/register-command-groups.ts`), laid out by the Commander emulation in `slice_d::cmdr`.
//!
//! [`ROOT_COMMANDS`] lists every command the reference registers, in its order and with its own term and
//! description. A row is printed once this binary runs the command ([`super::is_cli_subcommand`]), so a family
//! that lands later shows up in its place without touching this file; one the reference adds is a new row here.
//! Extension aliases follow the built-in rows, then `help [command]`, all padded to the longest term.

use super::slice_d::cmdr;

/// One command of the reference's root help: the name it is run by, the term `--help` shows
/// (`subcommandTerm`: `name [options] <args>`), and its description.
pub(crate) struct Row {
    pub name: &'static str,
    pub term: &'static str,
    pub desc: &'static str,
}

/// TS `76b70b9d1`: the process commands, `registerCommandGroups`, `upgrade`, then `registerLaterCommandGroups`.
pub(crate) const ROOT_COMMANDS: &[Row] = &[
    Row { name: "start", term: "start [options]", desc: "Start the PPM server (background by default)" },
    Row { name: "stop", term: "stop [options]", desc: "Stop the PPM server (supervisor stays alive)" },
    Row { name: "down", term: "down", desc: "Fully shut down PPM (supervisor + server + tunnel)" },
    Row { name: "restart", term: "restart [options]", desc: "Restart the server (keeps tunnel alive)" },
    Row { name: "status", term: "status [options]", desc: "Show PPM daemon status" },
    Row { name: "open", term: "open", desc: "Open PPM in browser" },
    Row { name: "logs", term: "logs [options]", desc: "View PPM daemon logs" },
    Row { name: "report", term: "report", desc: "Report a bug on GitHub (pre-fills env info + logs)" },
    Row { name: "init", term: "init [options]", desc: "Initialize PPM configuration (interactive or via flags)" },
    Row { name: "projects", term: "projects", desc: "Manage registered projects" },
    Row { name: "config", term: "config", desc: "Get or set PPM configuration" },
    Row { name: "git", term: "git", desc: "Git operations for a project, through the running PPM" },
    Row { name: "chat", term: "chat", desc: "Manage AI chat sessions" },
    Row { name: "tags", term: "tags", desc: "Manage a project's chat tags" },
    Row { name: "manager", term: "manager", desc: "Each project's manager chat: the chat PPM Assistant messages without asking" },
    Row { name: "theme", term: "theme", desc: "Show, pick, import or remove PPM's themes" },
    Row { name: "ai", term: "ai", desc: "Show or change the AI provider settings" },
    Row { name: "keybindings", term: "keybindings", desc: "List or change PPM's keyboard shortcuts" },
    Row { name: "proxy", term: "proxy", desc: "Show or change the API proxy that lends your accounts to other tools" },
    Row { name: "device-name", term: "device-name <name>", desc: "Name this machine, as PPM's title and PPM Cloud show it (\"\" clears it)" },
    Row { name: "settings", term: "settings", desc: "PPM's file filters and how long it keeps its logs" },
    Row { name: "notify", term: "notify", desc: "What PPM notifies you about, and through which channels" },
    Row { name: "telegram-bot", term: "telegram-bot", desc: "The Telegram bot notifications are sent through" },
    Row { name: "ppmbot", term: "ppmbot", desc: "PPM Assistant on Telegram: its switch, bot and connected chats" },
    Row { name: "mcp", term: "mcp", desc: "The MCP servers every chat starts with" },
    Row { name: "accounts", term: "accounts", desc: "The Claude and Codex accounts chats rotate across" },
    Row { name: "upgrade", term: "upgrade [options]", desc: "Check for and install PPM updates" },
    Row { name: "autostart", term: "autostart", desc: "Manage auto-start on boot (enable/disable/status)" },
    Row { name: "cloud", term: "cloud", desc: "PPM Cloud — device registry + tunnel URL sync" },
    Row { name: "forward", term: "forward", desc: "Forward a localhost port, as the Port Forwarding panel does" },
    Row { name: "skills", term: "skills [options]", desc: "Manage and inspect discovered skills & commands" },
    Row { name: "ext", term: "ext", desc: "Manage PPM extensions" },
    Row { name: "lsp", term: "lsp", desc: "Language servers for the editor: list, install, remove" },
    Row { name: "speech", term: "speech", desc: "Speech to text for the chat mic (Whisper on this machine)" },
    Row { name: "console-host", term: "console-host", desc: "Remote Desktop service (sign-in, lock and UAC screens): status and emergency off" },
    Row { name: "vault", term: "vault", desc: "The secret vault: status and lock (values are read only in PPM)" },
    Row { name: "db", term: "db", desc: "Manage database connections and execute queries" },
    Row { name: "backup", term: "backup [options]", desc: "Snapshot the PPM config database now" },
    Row { name: "restore", term: "restore [options] [backup]", desc: "Restore the PPM config database from a snapshot (refused from an AI chat; --list is not)" },
    Row { name: "jira", term: "jira", desc: "Jira watcher utilities" },
    Row { name: "system", term: "system", desc: "This machine's processes and services, through PPM's Task Manager" },
    Row { name: "design", term: "design", desc: "A project's designs: list, create, rename, delete, history, restore, export, share" },
    Row { name: "group-chat", term: "group-chat", desc: "Group chats: AI agents talking with each other in one thread" },
    Row { name: "teams", term: "teams", desc: "Claude agent teams: list or delete them" },
    Row { name: "schedule", term: "schedule", desc: "Scheduled Claude agents (cron) and script schedules" },
    Row { name: "spec", term: "spec", desc: "Spec mode: requirements → design → tasks, approved step by step" },
    Row { name: "export", term: "export", desc: "Export PPM metadata for external tools (AI agents, editors)" },
];

const DESCRIPTION: &str = "Personal Project Manager — mobile-first web IDE";

/// The root help page: the rows this binary runs (`runs`), then `aliases` (`name [args...]` and description), at
/// `width` columns.
pub(crate) fn root_help(runs: impl Fn(&str) -> bool, aliases: &[(String, String)], width: i64) -> String {
    let options = [
        ("-V, --version".to_owned(), "output the version number".to_owned()),
        ("-h, --help".to_owned(), "display help for command".to_owned()),
    ];
    let mut commands: Vec<(String, String)> = ROOT_COMMANDS
        .iter()
        .filter(|row| runs(row.name))
        .map(|row| (row.term.to_owned(), row.desc.to_owned()))
        .collect();
    commands.extend(aliases.iter().cloned());
    commands.push(("help [command]".to_owned(), "display help for command".to_owned()));
    cmdr::page("ppm [options] [command]", DESCRIPTION, &[], &options, &commands, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_named_by_its_term_and_named_once() {
        let mut names: Vec<&str> = ROOT_COMMANDS.iter().map(|r| r.name).collect();
        for row in ROOT_COMMANDS {
            assert_eq!(row.term.split(' ').next(), Some(row.name), "{}", row.term);
        }
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn rows_pad_to_the_longest_term_and_wrap_at_the_width() {
        let page = root_help(|n| matches!(n, "down" | "restore"), &[], 80);
        assert_eq!(
            page,
            "Usage: ppm [options] [command]\n\n\
             Personal Project Manager — mobile-first web IDE\n\n\
             Options:\n\
             \x20 -V, --version               output the version number\n\
             \x20 -h, --help                  display help for command\n\n\
             Commands:\n\
             \x20 down                        Fully shut down PPM (supervisor + server + tunnel)\n\
             \x20 restore [options] [backup]  Restore the PPM config database from a snapshot\n\
             \x20                             (refused from an AI chat; --list is not)\n\
             \x20 help [command]              display help for command\n"
        );
    }

    #[test]
    fn an_alias_takes_part_in_the_padding() {
        let aliases = [("a-very-long-extension-alias [args...]".to_owned(), "Midday".to_owned())];
        let page = root_help(|n| n == "open", &aliases, 80);
        assert!(page.contains("\n  open                                   Open PPM in browser\n"), "{page}");
        assert!(page.contains("\n  a-very-long-extension-alias [args...]  Midday\n"), "{page}");
        assert!(page.ends_with("\n  help [command]                         display help for command\n"), "{page}");
    }
}
