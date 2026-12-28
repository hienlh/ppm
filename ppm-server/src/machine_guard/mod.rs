//! The machine guard: commands no chat may run on this machine, refused before they run (Claude's PreToolUse hook,
//! Codex's command approvals), with the right way said in the refusal.
//!
//! Two rules, set per machine in `ai.machine_guard` (each PPM has its own database, so a setting is one machine's):
//!
//! - `no_native_rust_build` (off by default): `cargo build|check|test|clippy|run|…` on ppm-server is refused. A native
//!   ppm-server build takes ~14 GB, which a machine shared with live chats does not have; such a machine builds on
//!   another one (the Mac).
//! - `block_ppm_db` (on by default): a command or file tool that opens PPM's live database (`ppm.db`, `ppm-rs.db` and
//!   their `-wal`/`-shm`/`-journal`) or anything in its backups is refused. A throwaway probe opening the live database
//!   once blanked the auth token and deleted every project (`docs/lessons-learned.md`).
//!
//! `allow` lists text that exempts a simple command containing it (a legitimate use the rules would catch). PPM's own
//! CLI (`ppm …`) is exempt from the database rule (it goes through the running server), except `ppm token` and
//! `ppm init`, which show or write the access token, and inline code that builds the database's path itself is judged
//! by its words (`token_and_script_rules`). Listing programs (`ls`, `dir`, `Get-ChildItem`, `stat`) only name files and
//! are exempt too.
//!
//! Every rule reads the command's text before it runs: a script file, a value built at run time or a renamed program
//! goes unseen. The guard stops mistakes; it is not a sandbox.
mod command;
mod memory_bypass;
mod paths;
mod token_and_script_rules;

use serde_json::Value;
use std::path::{Path, PathBuf};

/// The settings row key under `ai`.
pub(crate) const SETTINGS_KEY: &str = "machine_guard";
/// Most entries `allow` may hold, and their length.
pub(crate) const ALLOW_MAX_ITEMS: usize = 50;
pub(crate) const ALLOW_MAX_LENGTH: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GuardSettings {
    pub no_native_rust_build: bool,
    pub block_ppm_db: bool,
    pub allow: Vec<String>,
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self { no_native_rust_build: false, block_ppm_db: true, allow: Vec::new() }
    }
}

impl GuardSettings {
    /// The guard's settings from the `ai` settings row, defaults filled in.
    pub(crate) fn of_ai(ai: &Value) -> Self {
        let row = &ai[SETTINGS_KEY];
        Self {
            no_native_rust_build: row["no_native_rust_build"] == true,
            block_ppm_db: row["block_ppm_db"] != false,
            allow: row["allow"]
                .as_array()
                .map(|list| list.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect())
                .unwrap_or_default(),
        }
    }

    /// Whether any rule is on: Codex then brings its Bypass commands to PPM so they can be refused.
    pub(crate) fn any_on(&self) -> bool {
        self.no_native_rust_build || self.block_ppm_db
    }

    /// Checks a value for `ai.machine_guard` as the settings route receives it (a partial object).
    pub(crate) fn validate_patch(patch: &Value) -> Result<(), String> {
        let map = patch.as_object().ok_or("machine_guard must be an object")?;
        for (key, value) in map {
            match key.as_str() {
                "no_native_rust_build" | "block_ppm_db" if value.is_boolean() => {}
                "no_native_rust_build" | "block_ppm_db" => return Err(format!("machine_guard.{key} must be a boolean")),
                "allow" => {
                    let list = value.as_array().ok_or("machine_guard.allow must be a list of strings")?;
                    if list.len() > ALLOW_MAX_ITEMS {
                        return Err(format!("machine_guard.allow holds at most {ALLOW_MAX_ITEMS} entries"));
                    }
                    if !list.iter().all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= ALLOW_MAX_LENGTH)) {
                        return Err(format!("machine_guard.allow entries must be non-empty strings of at most {ALLOW_MAX_LENGTH} characters"));
                    }
                }
                other => return Err(format!("machine_guard has no setting named \"{other}\"")),
            }
        }
        Ok(())
    }
}

/// Where PPM keeps what the database rule protects, on this machine.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    pub home: Option<PathBuf>,
    /// The running PPM's data folder: what `$PPM_RS_HOME` and friends mean in a chat it opened.
    pub live_data: Option<PathBuf>,
    /// Folders whose `ppm*.db*` files are protected (normalized).
    data_dirs: Vec<String>,
    /// Folders protected whole (normalized).
    backup_trees: Vec<String>,
}

impl Places {
    /// The places for a PPM whose data folder is `data`, for the user whose home is `home`.
    pub(crate) fn new(home: Option<&Path>, data: Option<&Path>) -> Self {
        let mut data_dirs: Vec<PathBuf> = Vec::new();
        let mut trees: Vec<PathBuf> = Vec::new();
        if let Some(h) = home {
            data_dirs.extend([h.join(".ppm"), h.join(".ppm-rs")]);
            trees.extend([h.join(".ppm-backups"), h.join(".ppm-rs-backups")]);
        }
        if let Some(d) = data {
            data_dirs.push(d.to_path_buf());
        }
        trees.extend(data_dirs.iter().map(|d| d.join("backups")));
        let norm_all = |list: Vec<PathBuf>| {
            let mut out: Vec<String> = list.iter().map(|p| paths::norm(p)).collect();
            out.sort();
            out.dedup();
            out
        };
        Self {
            home: home.map(Path::to_path_buf),
            live_data: data.map(Path::to_path_buf),
            data_dirs: norm_all(data_dirs),
            backup_trees: norm_all(trees),
        }
    }

    /// The live places of the PPM serving from `data`.
    pub(crate) fn live(data: &Path) -> Self {
        Self::new(crate::platform::user_home_dir().as_deref(), Some(data))
    }

    /// Whether a resolved, normalized path is the live database (or a glob that could name it) or in its backups.
    fn protects(&self, path: &str) -> bool {
        self.protects_as(path, Glob::Expands)
    }

    /// `protects`, where `glob` says whether a `*`, `?` or `[` in the name is a pattern the shell expands or plain text.
    fn protects_as(&self, path: &str, glob: Glob) -> bool {
        // Git Bash's `/c/…` names the same file as `c:/…` (on Windows `norm_str` has already turned it).
        if let Some(drive) = paths::git_bash_drive(path) {
            if self.protects_exact(&drive, glob) {
                return true;
            }
        }
        self.protects_exact(path, glob)
    }

    fn protects_exact(&self, path: &str, glob: Glob) -> bool {
        if self.backup_trees.iter().any(|t| paths::within(path, t)) {
            return true;
        }
        let Some((parent, name)) = path.rsplit_once('/') else { return false };
        if !self.data_dirs.iter().any(|d| d == parent) {
            return false;
        }
        if glob == Glob::Expands && name.contains(['*', '?', '[']) {
            return glob_could_name_database(name);
        }
        is_database_name(name)
    }
}

/// Whether the glob characters of a path are a pattern (what the shell or the program expands) or plain text (a word in
/// quotes the shell leaves alone, such as a `sed` expression).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Glob {
    Expands,
    Text,
}

/// Programs that expand a pattern themselves, quoted or not (`find . -name 'ppm.d*'`, `copy "x\ppm.d*"`, archivers
/// given `'x/ppm.d*'`).
fn expands_patterns(program: &str) -> bool {
    matches!(
        program,
        "find" | "fd" | "fdfind" | "copy" | "xcopy" | "robocopy" | "type" | "del" | "erase" | "move" | "forfiles" | "where" | "zip" | "7z"
            | "7za" | "7zr" | "rar" | "winrar"
    ) || runs_inline_code(program)
}

/// Interpreters whose quoted words may be code that globs for itself (`python -c "glob.glob('…/ppm.d*')"`, `node -e`,
/// `perl -e`): the quotes keep the shell from expanding the pattern, not the program.
fn runs_inline_code(program: &str) -> bool {
    matches!(program, "py" | "node" | "nodejs" | "deno" | "bun" | "perl" | "ruby" | "php" | "lua" | "rscript" | "osascript")
        || program.starts_with("python")
}

/// `ppm.db`, `ppm-rs.db`, `ppm.dev.db`, and their `-wal`/`-shm`/`-journal` files.
fn is_database_name(name: &str) -> bool {
    name.starts_with("ppm") && name.contains(".db")
}

fn glob_could_name_database(pattern: &str) -> bool {
    // A pattern the shell cannot read (`[^` with no `]`) stays the literal text in bash and PowerShell.
    let Ok(glob) = globset::Glob::new(pattern) else { return is_database_name(pattern) };
    let matcher = glob.compile_matcher();
    ["ppm.db", "ppm-rs.db", "ppm.dev.db", "ppm-rs.db-wal", "ppm.db-shm"].iter().any(|n| matcher.is_match(n))
}

/// Why a call is refused; `message` is what the agent reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NativeRustBuild,
    LiveDatabase,
    /// Dropping the shell's AI-chat mark or chat token, or writing the memory guard's settings straight to the API
    /// (`memory_bypass`).
    MemoryGuardBypass,
    /// `ppm token` or `ppm init`: showing or changing PPM's access token (`token_and_script_rules`).
    AccessToken,
}

impl Refusal {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NativeRustBuild => "PPM refused this command: this machine is set to never build ppm-server natively (cargo build/check/test/clippy on ppm-server takes ~14 GB, which this machine's live chats need). Build and test ppm-server on the build Mac instead: ssh to it, in your own worktree and target dir. If it truly has to run here, ask your manager chat; the user can allow it in Settings (ai.machine_guard).",
            Self::LiveDatabase => "PPM refused this: it opens PPM's live database (ppm.db, ppm-rs.db) or its backups, which no chat may open. One stray write there once wiped every project. Use PPM's own tools or the `ppm` CLI, or a scratch copy under a temporary PPM_RS_HOME and HOME. If you need something from the live database, ask your manager chat.",
            Self::AccessToken => "PPM refused this: it changes or shows PPM's access token (`ppm token`, `ppm init`), which only the user may do from their own terminal.",
            Self::MemoryGuardBypass => "PPM refused this: it would get past PPM's limits on this chat (it drops or changes the PPM_AI_CHAT or PPM_CHAT_TOKEN this shell carries, runs `ppm` in a cleared environment, or writes the memory floor, the heavy-job switch or the heavy-job limit straight to PPM's settings API). Only the user changes those: lowering the memory floor, switching the heavy-job queue off or letting more heavy jobs run at once is done in Settings → AI Provider or through the PPM Assistant's card. Ask them there, or wait for memory (call memory_wait with the free_gb the refusal names and end your turn).",
        }
    }

    pub(crate) fn rule(self) -> &'static str {
        match self {
            Self::NativeRustBuild => "no_native_rust_build",
            Self::LiveDatabase => "block_ppm_db",
            Self::MemoryGuardBypass => "memory_guard_bypass",
            Self::AccessToken => "access_token",
        }
    }
}

/// Programs that only name files, never open them.
fn only_lists(program: &str) -> bool {
    matches!(program, "ls" | "dir" | "get-childitem" | "gci" | "stat" | "du" | "test-path" | "get-item" | "gi")
}

/// Programs that read every file under a folder they are given (finders included: what they find, they hand on).
fn searches(program: &str) -> bool {
    matches!(
        program,
        "grep" | "rg" | "ag" | "findstr" | "select-string" | "sls" | "tar" | "zip" | "7z" | "robocopy" | "xcopy" | "cp" | "copy-item" | "find" | "fd" | "fdfind" | "forfiles"
    )
}

/// Cargo subcommands that compile the crate.
fn compiles(sub: &str) -> bool {
    matches!(
        sub,
        "build" | "b" | "check" | "c" | "test" | "t" | "clippy" | "run" | "r" | "bench" | "nextest" | "doc" | "d" | "rustc" | "fix" | "install" | "zigbuild" | "llvm-cov" | "miri"
    )
}

/// Cargo's flags that take a separate value, in front of the subcommand.
fn cargo_flag_takes_value(flag: &str) -> bool {
    matches!(flag, "--manifest-path" | "-C" | "--config" | "-Z" | "--color" | "--target-dir" | "--package" | "-p")
}

/// Whether a simple command is cargo compiling ppm-server. `is_ppm_server_dir(dir, workspace)` answers whether cargo
/// run in `dir` builds ppm-server (`workspace`: with `--workspace`/`--all`).
fn builds_ppm_server(simple: &command::Simple, home: Option<&Path>, is_ppm_server_dir: &dyn Fn(&Path, bool) -> bool) -> bool {
    let words = &simple.words;
    let program = command::program_name(&words[0]);
    let mut dir = simple.dir.clone();
    let sub = match program.as_str() {
        "cargo" => {
            let mut i = 1;
            let mut sub = None;
            while i < words.len() {
                let w = words[i].as_str();
                if w.starts_with('+') {
                    i += 1; // a toolchain: `cargo +1.100.1 test`
                } else if w.starts_with('-') {
                    if w == "-C" {
                        if let Some(d) = words.get(i + 1) {
                            dir = paths::join(&dir, d, home);
                        }
                    }
                    i += if cargo_flag_takes_value(w) { 2 } else { 1 };
                } else {
                    sub = Some(w.to_ascii_lowercase());
                    break;
                }
            }
            sub
        }
        "cargo-clippy" | "clippy-driver" => Some("clippy".to_owned()),
        "cargo-nextest" => Some("nextest".to_owned()),
        _ => None,
    };
    if !sub.as_deref().is_some_and(compiles) {
        return false;
    }
    if words.iter().any(|w| w.to_ascii_lowercase().contains("ppm-server")) {
        return true;
    }
    if let Some(at) = words.iter().position(|w| w == "--manifest-path" || w.starts_with("--manifest-path=")) {
        let value = words[at].strip_prefix("--manifest-path=").map(str::to_owned).or_else(|| words.get(at + 1).cloned());
        if let Some(manifest) = value {
            let path = paths::join(&dir, &manifest, home);
            dir = path.parent().map(Path::to_path_buf).unwrap_or(dir);
        }
    }
    let workspace = words.iter().any(|w| w == "--workspace" || w == "--all");
    is_ppm_server_dir(&dir, workspace)
}

/// Whether cargo run in `dir` builds ppm-server: `dir` is in the ppm-server crate, or the nearest manifest is a
/// workspace root holding it (the repository root), or `workspace` and some manifest above is that root.
pub(crate) fn is_ppm_server_dir(dir: &Path, workspace: bool) -> bool {
    let mut nearest = true;
    for at in dir.ancestors() {
        if !at.join("Cargo.toml").is_file() {
            continue;
        }
        let is_crate = at.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ppm-server"));
        let is_root = at.join("ppm-server").join("Cargo.toml").is_file();
        if (nearest && (is_crate || is_root)) || (workspace && is_root) {
            return true;
        }
        nearest = false;
        if !workspace {
            return false;
        }
    }
    false
}

/// Whether a simple command is exempt: `allow` text in it, or PPM's own CLI for the database rule.
fn allowed(simple: &command::Simple, allow: &[String]) -> bool {
    if allow.is_empty() {
        return false;
    }
    let text = simple.words.join(" ").to_lowercase();
    allow.iter().any(|a| text.contains(&a.to_lowercase()))
}

/// The command assigns one of PPM's data-folder variables itself: then that variable names a scratch folder.
fn sets_ppm_home(command: &str) -> bool {
    let lower = command.to_lowercase();
    paths::PPM_HOME_VARS.iter().any(|v| {
        let v = v.to_lowercase();
        lower.contains(&format!("{v}=")) || lower.contains(&format!("{v} ="))
    })
}

/// Whether one word of a command names a path the database rule protects. `literal`: the word is text the shell and the
/// program leave alone (`Simple::is_quoted`, and no program that expands patterns itself), so its glob characters are
/// text; a piece of any other word is judged as a glob.
fn path_protected(places: &Places, raw: &str, literal: bool, dir: &Path, ppm_data: Option<&Path>) -> bool {
    let glob = if literal { Glob::Text } else { Glob::Expands };
    paths::candidates(raw)
        .iter()
        .filter_map(|c| paths::resolve(c, dir, places.home.as_deref(), ppm_data))
        .any(|p| places.protects_as(&p, glob))
}

/// Judges a shell command line run in `cwd` (a POSIX shell's; tests).
#[cfg(test)]
pub(crate) fn check_command(
    settings: &GuardSettings,
    places: &Places,
    cwd: &Path,
    command: &str,
    is_ppm_server_dir: &dyn Fn(&Path, bool) -> bool,
) -> Option<Refusal> {
    check_command_in(settings, places, cwd, command, false, is_ppm_server_dir)
}

/// `check_command` for a line a PowerShell shell runs when `powershell` (its quotes do not stop a wildcard).
pub(crate) fn check_command_in(
    settings: &GuardSettings,
    places: &Places,
    cwd: &Path,
    command: &str,
    powershell: bool,
    is_ppm_server_dir: &dyn Fn(&Path, bool) -> bool,
) -> Option<Refusal> {
    if !settings.any_on() || command.trim().is_empty() {
        return None;
    }
    // Whatever the rules: no chat gets past the memory guard from its own shell.
    if memory_bypass::bypasses(command) {
        return Some(Refusal::MemoryGuardBypass);
    }
    let home = places.home.as_deref();
    let ppm_data = if sets_ppm_home(command) { None } else { places.live_data.as_deref() };
    for simple in command::simple_commands_in(command, cwd, home, powershell) {
        if simple.words.is_empty() || allowed(&simple, &settings.allow) {
            continue;
        }
        if settings.no_native_rust_build && builds_ppm_server(&simple, home, is_ppm_server_dir) {
            return Some(Refusal::NativeRustBuild);
        }
        if settings.block_ppm_db {
            if token_and_script_rules::touches_access_token(&simple) {
                return Some(Refusal::AccessToken);
            }
            if token_and_script_rules::script_names_database(&simple, ppm_data.is_none()) {
                return Some(Refusal::LiveDatabase);
            }
        }
        let program = command::program_name(&simple.words[0]);
        if settings.block_ppm_db && program != "ppm" && !only_lists(&program) {
            let program_globs = expands_patterns(&program);
            if simple.words.iter().chain(&simple.assigns).any(|w| path_protected(places, w, !program_globs && simple.is_quoted(w), &simple.dir, ppm_data)) {
                return Some(Refusal::LiveDatabase);
            }
            // A search over a whole data folder reads its database too.
            if searches(&program)
                && simple.words[1..].iter().filter_map(|w| paths::resolve(w, &simple.dir, home, ppm_data)).any(|p| places.data_dirs.contains(&p))
            {
                return Some(Refusal::LiveDatabase);
            }
        }
    }
    None
}

/// The shell command a Codex approval request carries, as one line (an argv array is joined, quoting what holds spaces).
pub(crate) fn codex_command_line(raw: &Value) -> String {
    match raw.as_array() {
        Some(argv) => command::join_words(&argv.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>()),
        None => raw.as_str().unwrap_or("").to_owned(),
    }
}

/// The call an Antigravity permission request (`session/request_permission`) asks about, as the guard judges it: its
/// tool card (`acp_tool_card`), with a command it carries under another tool name (`run_command`, a bare title) judged
/// as a shell command.
pub(crate) fn acp_call(tool: &str, input: &Value) -> (String, Value) {
    if crate::memory_guard::heavy_gate::is_shell_tool(tool) {
        return (tool.to_owned(), input.clone());
    }
    match ["command", "CommandLine"].iter().find_map(|k| input[*k].as_str()).filter(|c| !c.trim().is_empty()) {
        Some(command) => ("Bash".to_owned(), serde_json::json!({ "command": command })),
        None => (tool.to_owned(), input.clone()),
    }
}

/// Judges one tool call: a shell tool's command, or the path a file tool reads or writes.
pub(crate) fn check_tool(settings: &GuardSettings, places: &Places, cwd: &Path, tool: &str, input: &Value) -> Option<Refusal> {
    if crate::memory_guard::heavy_gate::is_shell_tool(tool) {
        let command = input["command"].as_str().unwrap_or("");
        return check_command_in(settings, places, cwd, command, tool == "PowerShell", &is_ppm_server_dir);
    }
    if !settings.block_ppm_db {
        return None;
    }
    let fields: &[&str] = match tool {
        "Read" | "Write" | "Edit" | "MultiEdit" => &["file_path"],
        "NotebookEdit" => &["notebook_path"],
        "Grep" => &["path"],
        _ => return None,
    };
    let path_text = fields.iter().filter_map(|f| input[*f].as_str()).collect::<Vec<_>>();
    if path_text.iter().any(|p| settings.allow.iter().any(|a| p.to_lowercase().contains(&a.to_lowercase()))) {
        return None;
    }
    let data = places.live_data.as_deref();
    for raw in path_text {
        let Some(resolved) = paths::resolve(raw, cwd, places.home.as_deref(), data) else { continue };
        // A search over a data folder reads its database too.
        let searched_folder = tool == "Grep" && places.data_dirs.iter().any(|d| d == &resolved);
        if searched_folder || places.protects(&resolved) {
            return Some(Refusal::LiveDatabase);
        }
    }
    None
}

/// The guard's settings as stored in the database now (the raw `ai` row: no provider probing per call).
pub(crate) fn settings_in(db: &rusqlite::Connection) -> GuardSettings {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional().ok().flatten();
    GuardSettings::of_ai(&raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null))
}

/// `settings_in` on the server's database; unreadable settings are the defaults (the database rule on).
pub(crate) fn settings_now(server: &crate::Server) -> GuardSettings {
    crate::storage::open_known(&server.home, Some(server.db_id)).map(|db| settings_in(&db)).unwrap_or_default()
}

/// The refusal for a call in a chat of this PPM, with the settings read now, or `None` to let it through.
pub(crate) async fn refusal_for(server: &crate::Server, tool: &str, input: &Value, cwd: &Path) -> Option<Refusal> {
    let settings = crate::api::db(server.clone(), |db| Ok(settings_in(db))).await.unwrap_or_default();
    if !settings.any_on() {
        return None;
    }
    let places = Places::live(&server.home);
    let (tool, input, cwd) = (tool.to_owned(), input.clone(), cwd.to_path_buf());
    tokio::task::spawn_blocking(move || check_tool(&settings, &places, &cwd, &tool, &input)).await.ok().flatten()
}

#[cfg(test)]
mod tests;
