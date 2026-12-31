//! Permission policy for a PPM Assistant session's Claude/Codex tools.
//! Reference: `services/design/design-tool-policy.ts` + `services/assistant/assistant-tool-policy.ts` (pin `b22b8718`).
use super::private_paths::{canonical_path, is_inside, is_private_path, private_root_within, private_roots, Places};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolDecision {
    Allow,
    Ask,
}

/// Tools that touch nothing outside the conversation and are always allowed.
fn is_always_allowed(tool_name: &str) -> bool {
    matches!(tool_name, "ToolSearch" | "TodoWrite")
}

/// The Assistant's own MCP tools and PPM's session/vault/task/org MCP tools, matched whole.
/// A prefix check would also pass a user server named `ppm-assistant_`, whose tools Claude spells
/// `mcp__ppm-assistant___<tool>`.
pub(crate) static OWN_MCP_TOOLS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        // ASSISTANT_TOOLS (mcp__ppm-assistant__*)
        "mcp__ppm-assistant__projects_list",
        "mcp__ppm-assistant__remote_desktop_passkeys_list",
        "mcp__ppm-assistant__remote_desktop_passkey_remove",
        "mcp__ppm-assistant__remote_desktop_admin_unlock_get",
        "mcp__ppm-assistant__remote_desktop_admin_unlock_set",
        "mcp__ppm-assistant__remote_desktop_show_desktop",
        "mcp__ppm-assistant__project_add",
        "mcp__ppm-assistant__chat_list_sessions",
        "mcp__ppm-assistant__chat_search",
        "mcp__ppm-assistant__chat_read_messages",
        "mcp__ppm-assistant__ai_messages_read",
        "mcp__ppm-assistant__db_list_connections",
        "mcp__ppm-assistant__db_query",
        "mcp__ppm-assistant__ui_get_state",
        "mcp__ppm-assistant__ui_open_tab",
        "mcp__ppm-assistant__ui_open_waiting",
        "mcp__ppm-assistant__ui_focus_tab",
        "mcp__ppm-assistant__ui_switch_project",
        "mcp__ppm-assistant__ui_close_tab",
        "mcp__ppm-assistant__ui_move_tab",
        "mcp__ppm-assistant__ui_reveal_path",
        "mcp__ppm-assistant__ui_open_file_browser",
        "mcp__ppm-assistant__ui_read_tab",
        "mcp__ppm-assistant__ui_list_commands",
        "mcp__ppm-assistant__ui_run_command",
        "mcp__ppm-assistant__chats_attention",
        "mcp__ppm-assistant__chat_answer_approval",
        "mcp__ppm-assistant__card_withdraw",
        "mcp__ppm-assistant__card_dismiss_reports",
        "mcp__ppm-assistant__card_restore_reports",
        "mcp__ppm-assistant__card_snooze",
        "mcp__ppm-assistant__card_lookup",
        "mcp__ppm-assistant__card_replies_list",
        "mcp__ppm-assistant__card_reply_control",
        "mcp__ppm-assistant__card_offer",
        "mcp__ppm-assistant__rules_change_decide",
        "mcp__ppm-assistant__manager_rules_propose",
        "mcp__ppm-assistant__agent_rules_get",
        "mcp__ppm-assistant__agent_rules_propose",
        "mcp__ppm-assistant__ppm_cli_reference",
        "mcp__ppm-assistant__chat_watch",
        "mcp__ppm-assistant__chat_unwatch",
        "mcp__ppm-assistant__chat_list_watches",
        "mcp__ppm-assistant__notebook_add",
        "mcp__ppm-assistant__notebook_edit",
        "mcp__ppm-assistant__notebook_delete",
        // GIT_TOOLS
        "mcp__ppm-assistant__git_status",
        "mcp__ppm-assistant__git_log",
        "mcp__ppm-assistant__git_diff",
        "mcp__ppm-assistant__git_branches",
        "mcp__ppm-assistant__git_stage",
        "mcp__ppm-assistant__git_discard",
        "mcp__ppm-assistant__git_undo",
        "mcp__ppm-assistant__git_commit",
        "mcp__ppm-assistant__git_sync",
        "mcp__ppm-assistant__git_branch",
        "mcp__ppm-assistant__git_stash",
        "mcp__ppm-assistant__git_history",
        // SCHEDULE_TOOLS
        "mcp__ppm-assistant__schedules_list",
        "mcp__ppm-assistant__schedule_get",
        "mcp__ppm-assistant__schedule_save",
        "mcp__ppm-assistant__schedule_delete",
        "mcp__ppm-assistant__schedule_run_now",
        "mcp__ppm-assistant__schedule_propose_script",
        // TUNNEL_TOOLS
        "mcp__ppm-assistant__tunnels_status",
        "mcp__ppm-assistant__port_forward_start",
        "mcp__ppm-assistant__port_forward_stop",
        "mcp__ppm-assistant__public_link_set",
        // SYSTEM_TOOLS
        "mcp__ppm-assistant__ppm_status",
        "mcp__ppm-assistant__ppm_logs_search",
        "mcp__ppm-assistant__ppm_memory_report",
        "mcp__ppm-assistant__system_resources",
        "mcp__ppm-assistant__machines_status",
        "mcp__ppm-assistant__jira_config_get",
        // What `ppm console-host off`, `ppm accounts enable/disable/pick` and `ppm jira config test` did: the service's
        // stop always asks on its own card, the account changes ask on theirs, the test only reads.
        "mcp__ppm-assistant__console_host_off",
        "mcp__ppm-assistant__account_set_enabled",
        "mcp__ppm-assistant__account_pick",
        "mcp__ppm-assistant__jira_config_test",
        "mcp__ppm-assistant__codex_quota_status",
        "mcp__ppm-assistant__codex_usage_curve",
        "mcp__ppm-assistant__background_work",
        "mcp__ppm-assistant__heavy_queue",
        "mcp__ppm-assistant__browser_grants",
        "mcp__ppm-assistant__browser_grant_revoke",
        // PROJECT_TOOLS
        "mcp__ppm-assistant__project_update",
        "mcp__ppm-assistant__project_remove",
        // CHAT_TOOLS
        "mcp__ppm-assistant__chat_account_status",
        "mcp__ppm-assistant__chat_switch_account",
        "mcp__ppm-assistant__chat_send_media",
        "mcp__ppm-assistant__chat_stop",
        "mcp__ppm-assistant__chat_organize",
        "mcp__ppm-assistant__chat_delete",
        "mcp__ppm-assistant__chat_changes",
        "mcp__ppm-assistant__chat_changes_answer",
        // DB_CONNECTION_TOOLS
        "mcp__ppm-assistant__db_connection_save",
        "mcp__ppm-assistant__db_connection_delete",
        "mcp__ppm-assistant__db_connection_test",
        // MANAGER_TOOLS
        "mcp__ppm-assistant__manager_assign",
        "mcp__ppm-assistant__manager_unassign",
        // TERMINAL_TYPE_TOOL
        "mcp__ppm-assistant__terminal_type",
        // SETTINGS_TOOLS
        "mcp__ppm-assistant__settings_get",
        "mcp__ppm-assistant__settings_set",
        "mcp__ppm-assistant__settings_history",
        "mcp__ppm-assistant__settings_undo",
        "mcp__ppm-assistant__settings_install",
        "mcp__ppm-assistant__settings_install_status",
        "mcp__ppm-assistant__settings_run",
        // Signed papers (`papers::tools`): proposing one always shows the user a card at the endpoint.
        "mcp__ppm-assistant__paper_propose",
        "mcp__ppm-assistant__paper_use",
        "mcp__ppm-assistant__paper_list",
        "mcp__ppm-assistant__paper_revoke",
        // ORG_ASSISTANT_TOOLS
        "mcp__ppm-assistant__org_overview",
        // SESSION_COLLAB_TOOLS (mcp__ppm-sessions__*)
        "mcp__ppm-sessions__create_session",
        "mcp__ppm-sessions__send_to_session",
        "mcp__ppm-sessions__session_status",
        "mcp__ppm-sessions__work_notes_read",
        "mcp__ppm-sessions__design_screenshot",
        // Review links of a design: creating one asks the user on a card inside the tool.
        "mcp__ppm-sessions__design_share_create",
        "mcp__ppm-sessions__design_share_list",
        "mcp__ppm-sessions__design_share_revoke",
        // VAULT_TOOLS
        "mcp__ppm-sessions__vault_list",
        "mcp__ppm-sessions__vault_read",
        "mcp__ppm-sessions__vault_propose",
        // PPM_TASK_TOOLS
        "mcp__ppm-sessions__ppm_task_list",
        "mcp__ppm-sessions__ppm_task_get",
        "mcp__ppm-sessions__ppm_task_project",
        "mcp__ppm-sessions__ppm_task_create",
        "mcp__ppm-sessions__ppm_task_update",
        "mcp__ppm-sessions__ppm_task_close",
        "mcp__ppm-sessions__ppm_task_reorder",
        "mcp__ppm-sessions__ppm_task_undo",
        "mcp__ppm-sessions__ppm_task_project_update",
        "mcp__ppm-sessions__ppm_task_notify_manager",
        // ORG_SESSION_TOOLS
        "mcp__ppm-sessions__org_rules_propose",
        "mcp__ppm-sessions__org_member_update",
        "mcp__ppm-sessions__org_member_add",
        // MEMORY_WAIT_TOOLS
        "mcp__ppm-sessions__memory_wait",
        // CHAT_MODE_TOOLS: TS pre-approves it with every SESSION_SERVER_TOOLS name, and a raise asks on its own card
        "mcp__ppm-sessions__session_set_mode",
        "mcp__ppm-sessions__session_set_model",
        // CLI replacements: running or installing an extension and the worktree actions that change something ask on a
        // card inside the tool unless Full mode lets the same `ppm` command through. `session_stop`/`session_delete` are not the Assistant's: it has chat_stop/chat_delete.
        "mcp__ppm-sessions__ext_list",
        "mcp__ppm-sessions__ext_run",
        "mcp__ppm-sessions__ext_install",
        "mcp__ppm-sessions__git_worktree",
        "mcp__ppm-sessions__design_create",
    ])
});

/// How PPM's own install root is resolved for one policy evaluation.
/// Matches `ReadPathContext.installRoot` in `readonly-path-check.ts`:
/// `Discover` (TS `undefined`) runs `discover_ppm_install_root()`, `None` (TS `null`) disables
/// the install root, and `Path` uses an explicit path (tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InstallRoot {
    Discover,
    None,
    Path(PathBuf),
}

const PPM_PACKAGE_NAME: &str = "@hienlh/ppm";
const MAX_PACKAGE_JSON_BYTES: u64 = 256 * 1024;

fn read_package_name(file: &Path) -> Option<String> {
    let bytes = super::report_tools::read_bounded_regular_file(file, MAX_PACKAGE_JSON_BYTES)?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    parsed.get("name").and_then(Value::as_str).map(str::to_owned)
}

/// The package root of the running PPM: the nearest folder above `start_dir` whose `package.json`
/// is PPM's (`@hienlh/ppm`), and only when it ships its `src/` folder.
/// Exact port of `readonly-path-check.ts:findPpmInstallRoot`.
pub(crate) fn find_ppm_install_root(start_dir: &Path) -> Option<PathBuf> {
    let mut dir = Some(start_dir);
    while let Some(cur) = dir {
        if read_package_name(&cur.join("package.json")).as_deref() == Some(PPM_PACKAGE_NAME) {
            return cur.join("src").is_dir().then(|| cur.to_path_buf());
        }
        dir = cur.parent();
    }
    None
}

/// Resolves the qualifying PPM install root strictly from the running binary's location
/// (`current_exe()` ancestor walk), matching `readonly-path-check.ts:findPpmInstallRoot()`.
/// Never falls back to process `cwd`: starting the server from an unrelated directory that
/// happens to look like a PPM checkout must not grant unasked read access to that folder.
pub(crate) fn discover_ppm_install_root_from_exe(exe: Option<&Path>) -> Option<PathBuf> {
    exe.and_then(Path::parent).and_then(find_ppm_install_root)
}

/// Discovers this running PPM binary's qualifying installation folder (cached per process).
pub(crate) fn discover_ppm_install_root() -> Option<PathBuf> {
    static DISCOVERED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DISCOVERED
        .get_or_init(|| {
            discover_ppm_install_root_from_exe(std::env::current_exe().ok().as_deref())
        })
        .clone()
}

/// Context evaluated per call — never cached.
#[derive(Clone, Debug)]
pub(crate) struct PolicyContext {
    pub cwd: Option<PathBuf>,
    pub project_roots: Vec<PathBuf>,
    pub places: Places,
    /// PPM's install folder: `Discover` in live calls, `None` to disable, `Path` to override.
    pub install_root: InstallRoot,
    /// Platform name for path/argv rules (`"linux"`, `"darwin"`, `"win32"`); host default when `None`.
    pub platform: Option<String>,
    /// Real paths of the files the user sent this session from Telegram (`sent_file_grants.rs`):
    /// a Read of exactly one of them, or a plain read-only command naming it, is allowed though it
    /// lies in PPM's private folder. Glob, Grep and folder walks never count.
    pub granted_files: Vec<PathBuf>,
}

impl PolicyContext {
    pub(crate) fn effective_platform(&self) -> &str {
        self.platform.as_deref().unwrap_or(if cfg!(windows) {
            "win32"
        } else if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        })
    }
}

/// Whether a Glob pattern could match outside the folder it is rooted at: an absolute or
/// drive-qualified pattern, `~`, a `..` segment, or a brace expression that could spell one.
/// Exact port of `design-tool-policy.ts:patternLeavesRoot`.
pub(crate) fn pattern_leaves_root(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    if pattern.starts_with('/') || pattern.starts_with('\\') || pattern.starts_with('~') {
        return true;
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    if pattern.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }
    brace_group_could_leave(pattern)
}

fn brace_group_could_leave(pattern: &str) -> bool {
    let mut depth = 0usize;
    let mut inside = String::new();
    for ch in pattern.chars() {
        if ch == '{' {
            depth += 1;
            continue;
        }
        if ch == '}' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                if inside.chars().any(|c| matches!(c, '.' | '/' | '\\' | '~' | ':')) {
                    return true;
                }
                inside.clear();
            }
            continue;
        }
        if depth > 0 {
            inside.push(ch);
        }
    }
    depth > 0
}

/// The path the Claude Code CLI will actually open for a Read/Glob/Grep/Write target:
/// surrounding whitespace dropped, `~` and `~/…` taken as the home folder. None for blank.
pub(crate) fn cli_path(raw: &str, home: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return Some(home.to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

/// Registered projects plus PPM's install root when it qualifies, each as its real canonical path.
pub(crate) fn assistant_read_roots(
    project_roots: &[PathBuf],
    places: &Places,
    install_root: &InstallRoot,
) -> Vec<PathBuf> {
    let mut projects: Vec<PathBuf> = project_roots.iter().filter_map(|p| canonical_path(p)).collect();
    let candidate = match install_root {
        InstallRoot::Discover => discover_ppm_install_root(),
        InstallRoot::None => None,
        InstallRoot::Path(p) => Some(p.clone()),
    };
    let Some(install) = candidate.as_deref().and_then(canonical_path) else {
        return projects;
    };
    let fixed = private_roots(places);
    if fixed.iter().any(|r| is_inside(&install, r)) || private_root_within(&install, places).is_some() {
        return projects;
    }
    projects.push(install);
    projects
}

/// The folders a Codex turn acting on its own may write in: each registered project as its real
/// path, minus any that is, lies inside, or holds a private root.
pub(crate) fn assistant_writable_roots(project_roots: &[PathBuf], places: &Places) -> Vec<PathBuf> {
    let mut real: Vec<PathBuf> = Vec::new();
    for p in project_roots {
        if let Some(c) = canonical_path(p) {
            if !real.contains(&c) {
                real.push(c);
            }
        }
    }
    real.iter()
        .filter(|root| !is_private_path(root, places, &real) && private_root_within(root, places).is_none())
        .cloned()
        .collect()
}

struct ResolvedTarget {
    resolved: PathBuf,
    roots: Vec<PathBuf>,
    recursive: bool,
}

fn read_spec(tool_name: &str) -> Option<(&'static str, bool)> {
    match tool_name {
        "Read" => Some(("file_path", false)),
        "Glob" | "Grep" => Some(("path", true)),
        _ => None,
    }
}

fn write_field(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "Write" | "Edit" | "MultiEdit" => Some("file_path"),
        "NotebookEdit" => Some("notebook_path"),
        _ => None,
    }
}

fn read_target(tool_name: &str, input: &Value, ctx: &PolicyContext) -> Option<ResolvedTarget> {
    let (field, optional) = read_spec(tool_name)?;
    let obj = input.as_object()?;
    if tool_name != "Read" && ctx.places.env.get("RIPGREP_CONFIG_PATH").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    if tool_name == "Glob" {
        let pattern = obj.get("pattern").and_then(Value::as_str)?;
        if pattern.is_empty() || pattern_leaves_root(pattern) {
            return None;
        }
    }
    resolve_target(obj.get(field), optional, tool_name != "Read", ctx)
}

fn write_target(field: &str, input: &Value, ctx: &PolicyContext) -> Option<ResolvedTarget> {
    let obj = input.as_object()?;
    resolve_target(obj.get(field), false, false, ctx)
}

fn resolve_target(raw: Option<&Value>, optional: bool, recursive: bool, ctx: &PolicyContext) -> Option<ResolvedTarget> {
    let target = match raw {
        None | Some(Value::Null) => {
            if !optional {
                return None;
            }
            ctx.cwd.clone()?
        }
        Some(Value::String(s)) => match cli_path(s, &ctx.places.home) {
            Some(p) => p,
            None => {
                if !optional {
                    return None;
                }
                ctx.cwd.clone()?
            }
        },
        Some(_) => return None,
    };
    let joined = if target.is_absolute() {
        target
    } else {
        ctx.cwd.as_ref()?.join(target)
    };
    let resolved = canonical_path(&joined)?;
    let roots = assistant_read_roots(&ctx.project_roots, &ctx.places, &ctx.install_root);
    Some(ResolvedTarget { resolved, roots, recursive })
}

pub(crate) fn assistant_tool_decision(tool_name: &str, input: &Value, ctx: &PolicyContext) -> ToolDecision {
    if is_always_allowed(tool_name) || OWN_MCP_TOOLS.contains(tool_name) {
        return ToolDecision::Allow;
    }
    let Some(target) = read_target(tool_name, input, ctx) else {
        return ToolDecision::Ask;
    };
    if is_granted_file_read(tool_name, &target.resolved, ctx) {
        return ToolDecision::Allow;
    }
    if is_private_path(&target.resolved, &ctx.places, &target.roots) {
        return ToolDecision::Ask;
    }
    if target.recursive && private_root_within(&target.resolved, &ctx.places).is_some() {
        return ToolDecision::Ask;
    }
    if target.roots.iter().any(|root| is_inside(&target.resolved, root)) {
        ToolDecision::Allow
    } else {
        ToolDecision::Ask
    }
}

/// Whether a Read, Glob, Grep or file write may reach a private root: what still asks when the
/// user has let the Assistant act on its own. True for every other tool and for any unresolvable target.
pub(crate) fn assistant_tool_touches_private(tool_name: &str, input: &Value, ctx: &PolicyContext) -> bool {
    let field = write_field(tool_name);
    let target = match field {
        Some(field) => write_target(field, input, ctx),
        None => read_target(tool_name, input, ctx),
    };
    let Some(target) = target else {
        return true;
    };
    if field.is_none() && is_granted_file_read(tool_name, &target.resolved, ctx) {
        return false;
    }
    is_private_path(&target.resolved, &ctx.places, &target.roots)
        || (target.recursive && private_root_within(&target.resolved, &ctx.places).is_some())
}

/// A Read of exactly one file the user sent this session; never a folder search.
fn is_granted_file_read(tool_name: &str, resolved: &Path, ctx: &PolicyContext) -> bool {
    tool_name == "Read"
        && !super::sent_file_grants::names_alternate_stream(resolved)
        && ctx.granted_files.iter().any(|g| g == resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, Places) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let proj = home.join("work/app");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".ppm")).unwrap();
        let places = Places {
            home: home.clone(),
            ppm_dir: home.join(".ppm"),
            backups: vec![home.join(".ppm-backups")],
            env: HashMap::new(),
        };
        (tmp, home, proj, places)
    }

    #[test]
    fn read_glob_grep_inside_project_allow_and_private_or_escapes_ask() {
        let (_tmp, home, proj, places) = setup();
        std::fs::write(proj.join("hello.txt"), "hi").unwrap();
        std::fs::write(home.join(".ssh/id_rsa"), "key").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.join(".ssh/id_rsa"), proj.join("leak")).unwrap();
            std::os::unix::fs::symlink(home.join(".aws/missing"), proj.join("dangling")).unwrap();
        }
        let ctx = PolicyContext { granted_files: Vec::new(),
            cwd: Some(home.join(".ppm/assistant")),
            project_roots: vec![proj.clone()],
            places,
            install_root: InstallRoot::None,
            platform: None,
        };
        assert_eq!(assistant_tool_decision("Read", &json!({"file_path": proj.join("hello.txt")}), &ctx), ToolDecision::Allow);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": proj, "pattern": "**/*.{ts,tsx}"}), &ctx), ToolDecision::Allow);
        assert_eq!(assistant_tool_decision("Grep", &json!({"path": proj, "pattern": "hi"}), &ctx), ToolDecision::Allow);
        // Escapes and private paths
        assert_eq!(assistant_tool_decision("Read", &json!({"file_path": "~/.ssh/id_rsa"}), &ctx), ToolDecision::Ask);
        #[cfg(unix)]
        {
            assert_eq!(assistant_tool_decision("Read", &json!({"file_path": proj.join("leak")}), &ctx), ToolDecision::Ask);
            assert_eq!(assistant_tool_decision("Read", &json!({"file_path": proj.join("dangling")}), &ctx), ToolDecision::Ask);
        }
        assert_eq!(assistant_tool_decision("Read", &json!({"file_path": "/proc/self/environ"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Read", &json!({"file_path": home.join(".ppm/ppm.db")}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": proj, "pattern": "{..,src}/**"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": proj, "pattern": "src/{a"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": proj, "pattern": "../**"}), &ctx), ToolDecision::Ask);
        // Own MCP tools match whole name only
        assert_eq!(assistant_tool_decision("mcp__ppm-assistant__projects_list", &json!({}), &ctx), ToolDecision::Allow);
        assert_eq!(assistant_tool_decision("mcp__ppm-assistant___evil", &json!({}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("WebFetch", &json!({"url": "https://example.com"}), &ctx), ToolDecision::Ask);
    }

    #[test]
    fn a_file_the_user_sent_is_readable_by_its_exact_path_and_nothing_wider() {
        use crate::assistant::readonly_shell::classify_bash_command;
        let (_tmp, home, proj, places) = setup();
        let uploads = home.join(".ppm/uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let sent = uploads.join("0123abcd-tg-notes.db");
        std::fs::write(&sent, "data").unwrap();
        let other = uploads.join("0123abcd-tg-other.txt");
        std::fs::write(&other, "x").unwrap();
        let mut ctx = PolicyContext { granted_files: Vec::new(), cwd: None, project_roots: vec![proj], places, install_root: InstallRoot::None, platform: None };
        let read = |ctx: &PolicyContext, p: &Path| assistant_tool_decision("Read", &json!({"file_path": p}), ctx);
        assert_eq!(read(&ctx, &sent), ToolDecision::Ask, "with no grant PPM's folder is private");
        ctx.granted_files = vec![canonical_path(&sent).unwrap()];
        assert_eq!(read(&ctx, &sent), ToolDecision::Allow);
        assert!(!assistant_tool_touches_private("Read", &json!({"file_path": sent}), &ctx));
        assert!(assistant_tool_touches_private("Write", &json!({"file_path": sent, "content": ""}), &ctx), "a grant is never a write");
        assert_eq!(read(&ctx, &other), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Grep", &json!({"path": uploads, "pattern": "x"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": uploads, "pattern": "*"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Grep", &json!({"path": sent, "pattern": "x"}), &ctx), ToolDecision::Ask, "Grep never counts");
        let shell = |cmd: String| classify_bash_command(&cmd, &ctx).is_ask();
        let s = sent.display();
        assert!(!shell(format!("cat {s}")), "a plain read of that file");
        assert!(!shell(format!("head -n 5 {s}")));
        assert!(shell(format!("cat {}", other.display())));
        assert!(shell(format!("grep -r x {}", uploads.display())), "a walk of the folder still asks");
        assert!(shell(format!("file {s}")), "libmagic parses it");
        assert!(shell(format!("sqlite3 {s} 'SELECT 1'")), "SQLite parses it and runs its views");
    }

    #[test]
    fn ripgrep_config_path_forces_glob_and_grep_to_ask() {
        let (_tmp, _home, proj, mut places) = setup();
        places.env.insert("RIPGREP_CONFIG_PATH".into(), "/tmp/rg.conf".into());
        let ctx = PolicyContext { granted_files: Vec::new(), cwd: None, project_roots: vec![proj.clone()], places, install_root: InstallRoot::None, platform: None };
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": proj, "pattern": "*.txt"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Grep", &json!({"path": proj, "pattern": "hi"}), &ctx), ToolDecision::Ask);
    }

    #[test]
    fn home_registered_as_project_still_keeps_dot_entries_and_recursive_home_private() {
        let (_tmp, home, proj, places) = setup();
        std::fs::create_dir_all(home.join(".mozilla")).unwrap();
        let ctx = PolicyContext { granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![home.clone(), proj.clone()],
            places: places.clone(),
            install_root: InstallRoot::None,
            platform: None,
        };
        assert_eq!(assistant_tool_decision("Read", &json!({"file_path": home.join(".mozilla/logins.json")}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_tool_decision("Glob", &json!({"path": home, "pattern": "*"}), &ctx), ToolDecision::Ask);
        assert_eq!(assistant_writable_roots(&[home.clone(), proj.clone()], &places), vec![proj]);
    }

    #[test]
    fn install_root_discovery_allows_qualifying_tree_refuses_sibling_and_private_overlaps() {
        let (tmp, home, proj, places) = setup();
        let root = tmp.path().canonicalize().unwrap();

        // 1. Qualifying unregistered install root + unrelated sibling
        let install = root.join("ppm-install");
        std::fs::create_dir_all(install.join("src")).unwrap();
        std::fs::create_dir_all(install.join("dist")).unwrap();
        std::fs::write(install.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        std::fs::write(install.join("src/fixture.txt"), "ok").unwrap();
        let sibling = root.join("unrelated-sibling");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("note.txt"), "nope").unwrap();

        assert_eq!(find_ppm_install_root(&install.join("dist")), Some(install.clone()));
        assert_eq!(
            discover_ppm_install_root_from_exe(Some(&install.join("dist/ppm-server"))),
            Some(install.clone())
        );
        // Binary outside any PPM checkout must NOT fall back to a PPM repo in cwd.
        let outside_bin = sibling.join("ppm-server");
        assert_eq!(discover_ppm_install_root_from_exe(Some(&outside_bin)), None);
        assert_eq!(discover_ppm_install_root_from_exe(None), None);
        let ctx_cwd_only = PolicyContext { granted_files: Vec::new(),
            cwd: Some(install.clone()),
            project_roots: vec![proj.clone()],
            places: places.clone(),
            install_root: InstallRoot::Discover,
            platform: None,
        };
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": install.join("src/fixture.txt")}), &ctx_cwd_only),
            ToolDecision::Ask
        );

        // Non-qualifying: wrong package name or missing src/
        let wrong_pkg = root.join("other-pkg");
        std::fs::create_dir_all(wrong_pkg.join("src")).unwrap();
        std::fs::write(wrong_pkg.join("package.json"), r#"{"name":"other"}"#).unwrap();
        assert_eq!(find_ppm_install_root(&wrong_pkg), None);
        let no_src = root.join("ppm-no-src");
        std::fs::create_dir_all(&no_src).unwrap();
        std::fs::write(no_src.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        assert_eq!(find_ppm_install_root(&no_src), None);

        let ctx_ok = PolicyContext { granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![proj.clone()],
            places: places.clone(),
            install_root: InstallRoot::Path(install.clone()),
            platform: None,
        };
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": install.join("src/fixture.txt")}), &ctx_ok),
            ToolDecision::Allow
        );
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": sibling.join("note.txt")}), &ctx_ok),
            ToolDecision::Ask
        );

        // 2. Private-root overlap: install root inside ~/.ssh is rejected
        let ssh_install = home.join(".ssh/ppm-install");
        std::fs::create_dir_all(ssh_install.join("src")).unwrap();
        std::fs::write(ssh_install.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        std::fs::write(ssh_install.join("src/leak.txt"), "secret").unwrap();
        assert_eq!(find_ppm_install_root(&ssh_install), Some(ssh_install.clone()));
        let ctx_ssh = PolicyContext { granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![proj.clone()],
            places: places.clone(),
            install_root: InstallRoot::Path(ssh_install.clone()),
            platform: None,
        };
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": ssh_install.join("src/leak.txt")}), &ctx_ssh),
            ToolDecision::Ask
        );

        // 3. Private-root overlap: install root holding ppm_dir is rejected
        let overlap_install = root.join("overlap-install");
        let nested_ppm = overlap_install.join("ppm-data");
        std::fs::create_dir_all(overlap_install.join("src")).unwrap();
        std::fs::create_dir_all(&nested_ppm).unwrap();
        std::fs::write(overlap_install.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        std::fs::write(overlap_install.join("src/in-overlap.txt"), "nope").unwrap();
        let mut overlap_places = places.clone();
        overlap_places.ppm_dir = nested_ppm;
        let ctx_overlap = PolicyContext { granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![proj.clone()],
            places: overlap_places,
            install_root: InstallRoot::Path(overlap_install.clone()),
            platform: None,
        };
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": overlap_install.join("src/in-overlap.txt")}), &ctx_overlap),
            ToolDecision::Ask
        );

        // 4. Home-state rule: qualifying install under ~/.bun stays readable while sibling ~/.bun/other stays private
        let bun_install = home.join(".bun/install/ppm");
        std::fs::create_dir_all(bun_install.join("src")).unwrap();
        std::fs::write(bun_install.join("package.json"), r#"{"name":"@hienlh/ppm"}"#).unwrap();
        std::fs::write(bun_install.join("src/ok.txt"), "ok").unwrap();
        std::fs::write(home.join(".bun/other.txt"), "private").unwrap();
        let ctx_bun = PolicyContext { granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![home.clone()],
            places,
            install_root: InstallRoot::Path(bun_install.clone()),
            platform: None,
        };
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": bun_install.join("src/ok.txt")}), &ctx_bun),
            ToolDecision::Allow
        );
        assert_eq!(
            assistant_tool_decision("Read", &json!({"file_path": home.join(".bun/other.txt")}), &ctx_bun),
            ToolDecision::Ask
        );
    }

    #[test]
    fn package_json_read_enforces_256kib_limit_and_regular_file_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let make_padded_pkg = |total_bytes: usize| -> String {
            let prefix = r#"{"name":"@hienlh/ppm","pad":""#;
            let suffix = r#""}"#;
            let pad_len = total_bytes - prefix.len() - suffix.len();
            format!("{prefix}{}{suffix}", "a".repeat(pad_len))
        };

        // Exactly 256 KiB regular file -> accepted
        let exact_dir = root.join("exact-256k");
        std::fs::create_dir_all(exact_dir.join("src")).unwrap();
        let exact_body = make_padded_pkg(MAX_PACKAGE_JSON_BYTES as usize);
        assert_eq!(exact_body.len() as u64, MAX_PACKAGE_JSON_BYTES);
        std::fs::write(exact_dir.join("package.json"), &exact_body).unwrap();
        assert_eq!(find_ppm_install_root(&exact_dir), Some(exact_dir.clone()));

        // 256 KiB + 1 byte regular file -> rejected
        let over_dir = root.join("over-256k");
        std::fs::create_dir_all(over_dir.join("src")).unwrap();
        let over_body = make_padded_pkg(MAX_PACKAGE_JSON_BYTES as usize + 1);
        assert_eq!(over_body.len() as u64, MAX_PACKAGE_JSON_BYTES + 1);
        std::fs::write(over_dir.join("package.json"), &over_body).unwrap();
        assert_eq!(find_ppm_install_root(&over_dir), None);

        // Non-regular file: directory named package.json -> rejected
        let dir_pkg = root.join("dir-pkg");
        std::fs::create_dir_all(dir_pkg.join("src")).unwrap();
        std::fs::create_dir_all(dir_pkg.join("package.json")).unwrap();
        assert_eq!(find_ppm_install_root(&dir_pkg), None);

        #[cfg(unix)]
        {
            // Non-regular file: symlink named package.json -> rejected (O_NOFOLLOW)
            let sym_dir = root.join("sym-pkg");
            std::fs::create_dir_all(sym_dir.join("src")).unwrap();
            std::os::unix::fs::symlink(exact_dir.join("package.json"), sym_dir.join("package.json")).unwrap();
            assert_eq!(find_ppm_install_root(&sym_dir), None);

            // Non-regular file: FIFO named package.json -> rejected immediately without blocking (O_NONBLOCK)
            let fifo_dir = root.join("fifo-pkg");
            std::fs::create_dir_all(fifo_dir.join("src")).unwrap();
            let fifo_path = fifo_dir.join("package.json");
            let status = std::process::Command::new("mkfifo").arg(&fifo_path).status().unwrap();
            assert!(status.success(), "mkfifo failed");
            assert_eq!(find_ppm_install_root(&fifo_dir), None);
        }
    }
}
