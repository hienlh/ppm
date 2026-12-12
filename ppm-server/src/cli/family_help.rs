//! `ppm <family> --help` for the families whose parsing is written by hand (slices a and b): each is declared
//! here as TS `76b70b9d1` declares it (`src/index.ts`, `src/cli/commands/*.ts`) and laid out by the Commander
//! emulation, so its page matches the reference byte for byte at any terminal width. Only the help comes from
//! these declarations; the commands still parse their arguments themselves.

use super::slice_d::cmdr::{help_text, stream_help_width, Cmd};

fn page(cmd: Cmd) -> String {
    help_text(&[&Cmd::new("ppm", ""), &cmd], stream_help_width(false))
}

/// The help page of one declared command.
pub(crate) fn page_of(cmd: Cmd) -> String {
    page(cmd)
}

/// The lifecycle commands as TS declares them (`src/index.ts`). `lifecycle_gate` parses a command's
/// arguments with these before it does anything, so an option it does not declare is refused the way
/// Commander refuses it.
pub(crate) fn start_cmd() -> Cmd {
    Cmd::new("start", "Start the PPM server (background by default)")
        .opt("--minimal", "Minimal workspace: chat, files, editor and settings")
        .opt("-p, --port <port>", "Port to listen on")
        .opt("-s, --share", "(deprecated) Tunnel is now always enabled")
        .opt("--profile <name>", "DB profile name (e.g. 'dev' → ppm.dev.db)")
        // Rust-only (docs/deviations.md), like the two below: the TS page `ppm start --help` prints stays TS's.
        .opt("--reason <text>", "Why PPM is started (free text: the job and card); the PPM Assistant is told")
}

pub(crate) fn stop_cmd() -> Cmd {
    Cmd::new("stop", "Stop the PPM server (supervisor stays alive)")
        .opt("-a, --all", "Kill all PPM and cloudflared processes (including untracked)")
        .opt("--kill", "Full shutdown (kills supervisor too)")
        .opt("--reason <text>", "Why PPM is stopped, told with the next start (free text: the job and card)")
}

pub(crate) fn down_cmd() -> Cmd {
    Cmd::new("down", "Fully shut down PPM (supervisor + server + tunnel)")
        .opt("--reason <text>", "Why PPM is shut down, told with the next start (free text: the job and card)")
}

pub(crate) fn restart_cmd() -> Cmd {
    Cmd::new("restart", "Restart the server (keeps tunnel alive)")
        .opt("--force", "Force resume from paused state")
        .opt("--reason <text>", "Why PPM is restarted (watchdog, recycle, or free text); the PPM Assistant is told")
}

pub(crate) fn open_cmd() -> Cmd {
    Cmd::new("open", "Open PPM in browser")
}

pub(crate) fn upgrade_cmd() -> Cmd {
    Cmd::new("upgrade", "Check for and install PPM updates")
        .opt("--check", "Only check for updates, don't install")
        .opt("--from-local <path>", "Build the PPM checkout at <path> and install it in place of the release (dev channel)")
        .opt("--rollback [version]", "Go back: leave a dev build (to its release, or the version named), or a release folder's previous build")
}

pub(crate) fn report_cmd() -> Cmd {
    Cmd::new("report", "Report a bug on GitHub (pre-fills env info + logs)")
}

pub(crate) fn init_cmd() -> Cmd {
    Cmd::new("init", "Initialize PPM configuration (interactive or via flags)")
        .opt("-p, --port <port>", "Port to listen on")
        .opt("--scan <path>", "Directory to scan for git repos")
        .opt("--auth", "Enable authentication")
        .opt("--no-auth", "Disable authentication")
        .opt("--password <pw>", "Set access password")
        .opt("--share", "Pre-install cloudflared for sharing")
        .opt("-y, --yes", "Non-interactive mode (use defaults + flags)")
        // Rust-only (docs/deviations.md): names the device in the first-run prompt's answers.
        .hidden_opt("--device-name <name>", "Name of this device")
}

pub(crate) fn start() -> String {
    page(start_cmd())
}

pub(crate) fn restart() -> String {
    page(restart_cmd())
}

pub(crate) fn status() -> String {
    page(
        Cmd::new("status", "Show PPM daemon status")
            .opt("-a, --all", "Show all PPM and cloudflared processes (including untracked)")
            .opt("--runs", "Show the server's recent runs: each start, and how it stopped or crashed")
            .opt("--json", "Output as JSON"),
    )
}

pub(crate) fn report() -> String {
    page(report_cmd())
}

pub(crate) fn init() -> String {
    page(init_cmd())
}

pub(crate) fn logs() -> String {
    page(
        Cmd::new("logs", "View PPM daemon logs")
            .opt_default("-n, --tail <lines>", "Number of lines to show", "\"50\"")
            .opt("-f, --follow", "Follow log output")
            .opt("-l, --level <level>", "Only this level and above: debug, info, warn, error, fatal")
            .opt("--source <area>", "Only one area's records: ai, shell, server, ext, files, auto, tunnel (tunnel also reads cloudflared's logs)")
            .opt("--since <time>", "Only records from this time on: an ISO time, or an age like 30m, 2h, 1d")
            .opt("--grep <text>", "Only records that contain this text (any case)")
            .opt("--clear", "Clear log file")
            .runs()
            .sub(
                Cmd::new(
                    "issues",
                    "The errors and warnings of the last 24 hours, sorted into issues by AI (as the Logs window shows them)",
                )
                .opt("--dismissed", "Include dismissed issues")
                .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new("report", "Draft a bug report from issues")),
    )
}

pub(crate) fn projects() -> String {
    page(
        Cmd::new("projects", "Manage registered projects")
            .sub(Cmd::new("list", "List all registered projects").opt("--json", "Output as JSON"))
            .sub(
                Cmd::new("add <path>", "Add a project to the registry, through the running PPM when one holds the database")
                    .opt("-n, --name <name>", "Project name (defaults to folder name)"),
            )
            .sub(Cmd::new("remove <name>", "Remove a project from the registry (by name or folder); its files stay on disk"))
            .sub(Cmd::new("rename <name> <newName>", "Rename a project; its chats and settings stay with it"))
            .sub(Cmd::new("move <name> <path>", "Point a project at another folder; the old folder is left as it is"))
            .sub(Cmd::new("color <name> <color>", "Set a project's colour (#rrggbb), or `none` to clear it"))
            .sub(
                Cmd::new("icon <name> [file]", "Set a project's icon from a PNG, JPEG, GIF or WebP file (2 MB at most), or --clear it")
                    .opt("--clear", "Remove the project's icon"),
            )
            .sub(Cmd::new("reorder <names...>", "Put projects in this order; projects not named keep their order after them"))
            .sub(
                Cmd::new("clone <url> <dir>", "Clone a git repository into <dir>/<name> and register it as a project")
                    .opt("-n, --name <name>", "Folder and project name (defaults to the repository's name)"),
            )
            .sub(
                Cmd::new("settings", "Per-project settings (file filters, the mode new chats start in)")
                    .sub(Cmd::new("get <name>", "Print a project's settings as JSON").opt("--json", "Print the JSON alone, with no banner"))
                    .sub(Cmd::new("set <name> <key> <value>", "Set one setting by its dotted key (e.g. files.useIgnoreFiles false, files.filesExclude '[\"dist\"]', defaultPermissionMode plan)")),
            ),
    )
}

pub(crate) fn config_cmd() -> Cmd {
    Cmd::new("config", "Get or set PPM configuration")
        .sub(Cmd::new("get <key>", "Get a config value (e.g. port, auth.enabled)"))
        .sub(Cmd::new("set <key> <value>", "Set a config value (e.g. port 9090), through the running PPM when one holds the database"))
}

#[allow(dead_code)] // `ppm help config` reaches it through the family table
pub(crate) fn config() -> String {
    page(config_cmd())
}

pub(crate) fn autostart() -> String {
    page(
        Cmd::new("autostart", "Manage auto-start on boot (enable/disable/status)")
            .sub(
                Cmd::new("enable", "Register PPM to start automatically on boot")
                    .opt("-p, --port <port>", "Override port")
                    .opt("-s, --share", "(deprecated) Tunnel is now always enabled")
                    .opt("--profile <name>", "DB profile name")
                    .opt("--minimal", "Start with chat, files, editor and settings"),
            )
            .sub(Cmd::new("disable", "Remove PPM auto-start registration"))
            .sub(Cmd::new("status", "Show auto-start status").opt("--json", "Output as JSON")),
    )
}

/// `--project <path>` defaults to the folder the command runs in, which help prints as JSON.
pub(crate) fn skills() -> String {
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let cwd = serde_json::to_string(&cwd).unwrap_or_default();
    let leaf = |spec: &str, desc: &str| {
        Cmd::new(spec, desc).opt("--json", "JSON output").opt_default("--project <path>", "Project path", &cwd)
    };
    page(
        Cmd::new("skills", "Manage and inspect discovered skills & commands")
            .opt_default("--project <path>", "Project path", &cwd)
            .runs()
            .sub(leaf("list", "List all discovered skills and commands"))
            .sub(leaf("search <query>", "Fuzzy search skills and commands"))
            .sub(leaf("info <name>", "Show detailed info for a specific skill")),
    )
}

pub(crate) fn restore() -> String {
    page(
        Cmd::new(
            "restore [backup]",
            "Restore the PPM config database from a snapshot (refused from an AI chat; --list is not)",
        )
        .arg_desc("backup", "Snapshot filename or path (default: the newest one)")
        .opt("--list", "List available snapshots and exit")
        .opt("--force", "Restore even while PPM is running (stop it first when you can)")
        .opt("--json", "Output as JSON"),
    )
}

pub(crate) fn export() -> String {
    page(
        Cmd::new("export", "Export PPM metadata for external tools (AI agents, editors)").sub(
            Cmd::new("skill", "Export skill for controlling PPM from AI agents (Claude Code, Codex, Antigravity)")
                .opt(
                    "--install",
                    "Install to target dir (default scope=user → ~/.claude/skills/ppm/, ~/.agents/skills/ppm/ or ~/.gemini/config/skills/ppm/)",
                )
                .opt_default("--scope <scope>", "Install scope: user | project", "\"user\"")
                .opt("--output <dir>", "Custom output directory (overrides --scope)")
                .opt_default("--format <fmt>", "Output format: claude-code | codex | antigravity", "\"claude-code\""),
        ),
    )
}
