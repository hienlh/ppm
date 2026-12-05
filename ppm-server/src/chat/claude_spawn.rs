//! What a chat's Claude CLI is spawned with: its arguments and the MCP accesses behind them (TS `buildQueryOptions`).
//! A turn and a warm spare (`claude_spare.rs`) both build it here, so a spare is adopted only when it is exactly the
//! process the turn would have started.

use crate::Server;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

/// The environment a chat's CLI gets beside the server's own (`chat_child_env` + the entrypoint label).
pub(crate) fn child_env(server: &Server, project: &str) -> Vec<(&'static str, String)> {
    let mut env = server.chat_child_env(project);
    env.push(("CLAUDE_CODE_ENTRYPOINT", "ppm".to_owned()));
    env
}

/// Whether the chat's turns carry PPM's session tools server (collaboration, schedules, vault, tasks, org; `memory_wait` alone does not attach it, as in TS).
pub(crate) fn sessions_on(db: &rusqlite::Connection, ai: &Value, project: &str, id: &str, design: bool, ext_bound: bool) -> bool {
    crate::assistant::report_tools::is_reporting_manager(db, id).unwrap_or(false)
        || crate::org::enabled(db).unwrap_or(false)
        || crate::collab::any_enabled(ai)
        || (project != "__assistant__" && crate::collab::schedules::any_enabled(ai))
        || crate::vault::tools::any_enabled(ai, project == "__assistant__", ext_bound)
        || crate::tasks::mcp_create::attach_for(db, ai, project, design, ext_bound)
}

/// What a CLI is started with beside its arguments, for its fingerprint.
pub(crate) struct Facts<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) env: &'a [(&'static str, String)],
    pub(crate) restricted: bool,
    pub(crate) assistant_cfg: &'a Value,
    pub(crate) binding: &'a Value,
    pub(crate) design: bool,
    pub(crate) specs: Option<[bool; 2]>,
    pub(crate) config_dir: &'a Option<PathBuf>,
    /// The hooks the CLI's `initialize` sends (`capture::hooks`).
    pub(crate) init: &'a Value,
}

/// The fingerprint of a process started with `args` (its MCP config `paths` masked) and `facts`.
pub(crate) fn print(args: &[&str], paths: &[String], facts: Facts<'_>) -> super::claude_warm::SpawnPrint {
    let Facts { cwd, env, restricted, assistant_cfg, binding, design, specs, config_dir, init } = facts;
    let facts = json!({"cwd": cwd, "env": env, "restricted": restricted, "assistant": assistant_cfg, "binding": binding, "design": design,
        "specs": specs, "configDir": config_dir, "init": init});
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    super::claude_warm::SpawnPrint::new(args, &paths, facts)
}

/// What the arguments are built from.
pub(crate) struct Inputs<'a> {
    pub(crate) server: &'a Server,
    pub(crate) project: &'a str,
    pub(crate) id: &'a str,
    /// The conversation exists already: `--resume` rather than `--session-id`.
    pub(crate) started: bool,
    pub(crate) mode: &'a str,
    pub(crate) model: &'a str,
    pub(crate) effort: Option<&'a str>,
    /// The chat's extension binding, or null.
    pub(crate) binding: &'a Value,
    /// The turn was sent by the bound extension rather than through the chat socket.
    pub(crate) extension_turn: bool,
    /// An Assistant session.
    pub(crate) restricted: bool,
    pub(crate) design: bool,
    pub(crate) sessions_on: bool,
    pub(crate) tabs_on: bool,
    pub(crate) ai: &'a Value,
    pub(crate) assistant_cfg: &'a Value,
    pub(crate) limit: &'a str,
}

/// The arguments, and the accesses that must live as long as the process they were minted for.
pub(crate) struct Plan {
    pub(crate) args: Vec<String>,
    pub(crate) extension_access: Option<crate::extensions::mcp::Access>,
    pub(crate) spec_access: Option<crate::specs::mcp::Access>,
    pub(crate) db_access: Option<crate::database::mcp::Access>,
    pub(crate) design_access: Option<crate::design_mcp::Access>,
    pub(crate) tab_access: Option<crate::tab_tools::Access>,
    pub(crate) assistant_access: Option<crate::assistant::mcp::Access>,
    pub(crate) attached_ppm_mcp: super::allowed_tools::AttachedPpmMcp,
    pub(crate) design_policy: bool,
    pub(crate) design_check_tool: Option<&'static str>,
}

impl Plan {
    /// The per-process MCP config paths, which a fingerprint masks.
    pub(crate) fn config_paths(&self) -> Vec<&str> {
        [
            self.extension_access.as_ref().map(|a| a.path()),
            self.spec_access.as_ref().map(|a| a.path()),
            self.db_access.as_ref().map(|a| a.path()),
            self.design_access.as_ref().map(|a| a.path()),
            self.tab_access.as_ref().map(|a| a.path()),
            self.assistant_access.as_ref().map(|a| a.path()),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// Which settings files and MCP servers of the user's the CLI loads (TS `buildQueryOptions`). The Assistant is isolated:
/// no settings file and none of the user's MCP servers. Every other chat loads `user` and `project` only (TS
/// `CLAUDE_SETTING_SOURCES`), never the project's `.claude/settings.local.json`, whose deny rules would hide tools and
/// whose `env` could move the chat onto another API key. A chat bound by an extension's tool policy also gets none of the
/// user's MCP servers (TS `strictMcpConfig: assistantPolicy || !!extensionPolicy`).
pub(crate) fn settings_scope_args(assistant: bool, extension_policy: bool) -> &'static [&'static str] {
    match (assistant, extension_policy) {
        (true, _) => &["--strict-mcp-config", "--setting-sources", ""],
        (false, true) => &["--strict-mcp-config", "--setting-sources", "user,project"],
        (false, false) => &["--setting-sources", "user,project"],
    }
}

pub(crate) async fn plan(i: Inputs<'_>) -> io::Result<Plan> {
    let Inputs { server, project, id, started, mode, model, effort, binding, extension_turn, restricted, design, sessions_on, tabs_on, ai, assistant_cfg, limit } = i;
    let provider = &ai["providers"]["claude"];
    let policy = binding.get("toolPolicy").filter(|v| !v.is_null());
    let mut args = vec![
        "--include-partial-messages",
        if started { "--resume" } else { "--session-id" },
        id,
        "--permission-mode",
        mode,
        "--model",
        model,
    ];
    if let Some(effort) = effort {
        args.extend(["--effort", effort]);
    }
    args.extend(settings_scope_args(project == "__assistant__", policy.is_some()));
    let extension_access=if binding["toolsets"].as_array().is_some_and(|v|!v.is_empty()){
        Some(crate::extensions::mcp::Access::new(server,id,binding["extensionId"].as_str().ok_or_else(||io::Error::other("Invalid extension binding"))?,if extension_turn{"extension"}else{"ws"})?)
    }else{None};
    let spec_access = if restricted {
        Some(crate::specs::mcp::Access::new_scoped(server,project,id,false,true)?)
    } else if !design && binding.is_null() {
        Some(crate::specs::mcp::Access::new(server,project,id,sessions_on)?)
    } else { None };
    let db_access = if spec_access.as_ref().is_some_and(|a| a.has_specs()) { crate::database::mcp::Access::offered(server,project,id).await? } else {None};
    let design_access=if design && !restricted && binding.is_null(){Some(crate::design_mcp::Access::new(server,project,id).await?)}else{None};
    if let Some(access)=&design_access{args.extend(["--mcp-config",access.path(),"--append-system-prompt",&access.instructions]);}
    if let Some(access)=&db_access{args.extend(["--mcp-config",access.path()]);}
    let tab_access=if tabs_on && !restricted && !design && binding.is_null(){Some(crate::tab_tools::Access::new(server,id)?)}else{None};
    if let Some(access)=&tab_access{args.extend(["--mcp-config",access.path()]);}
    if let Some(access)=&spec_access{args.extend(["--mcp-config",access.path()]);}
    let assistant_access=if project=="__assistant__"{Some(crate::assistant::mcp::Access::new_with_servers(server,id,assistant_cfg)?)}else{None};
    let design_policy = !restricted && policy.is_none() && design && mode == "acceptEdits";
    let design_check_tool = (!restricted && policy.is_none() && design && design_access.is_some())
        .then_some(super::allowed_tools::CLAUDE_DESIGN_CHECK_TOOL);
    let allowed_tools_csv = super::allowed_tools::allowed_tools_for(super::allowed_tools::AllowedToolsParams {
        is_bypass: mode == "bypassPermissions",
        agent_teams: provider["agent_teams"] == true,
        design_policy,
        design_check_tool,
        assistant_policy: restricted,
        extension_policy: policy.is_some(),
    })
    .join(",");
    if !allowed_tools_csv.is_empty() {
        args.extend(["--allowedTools", allowed_tools_csv.as_str()]);
    }
    let attached_ppm_mcp = super::allowed_tools::AttachedPpmMcp {
        design_check: design_check_tool.is_some(),
        tab_tools: !restricted && policy.is_none() && !design && tab_access.is_some(),
        db_tools: !restricted && policy.is_none() && !design && db_access.is_some(),
        session_collab: !restricted && policy.is_none() && !design && spec_access.as_ref().is_some_and(|a| a.has_sessions()),
        spec_tools: !restricted && policy.is_none() && !design && spec_access.as_ref().is_some_and(|a| a.has_specs()),
    };
    let disallowed_csv = super::allowed_tools::disallowed_tools_for(
        ai,
        attached_ppm_mcp.session_collab,
        restricted,
        assistant_cfg,
    )
    .join(",");
    let assistant_instructions = if restricted {
        Some(crate::assistant::persona::build_instructions(
            assistant_cfg,
            assistant_access.is_some(),
        ))
    } else {
        None
    };
    if let Some(access)=&assistant_access{args.extend(["--mcp-config",access.path()]);}
    if !disallowed_csv.is_empty() {
        args.extend(["--disallowedTools", disallowed_csv.as_str()]);
    }
    if let Some(instructions) = assistant_instructions.as_deref() {
        args.extend(["--append-system-prompt", instructions]);
    }
    if let Some(access)=&extension_access{args.extend(["--mcp-config",access.path()]);}
    if let Some(instructions)=binding["instructions"].as_str(){args.extend(["--append-system-prompt",instructions]);}
    if limit!="0"{args.extend(["--max-turns",limit]);}
    let args = args.into_iter().map(str::to_owned).collect();
    Ok(Plan { args, extension_access, spec_access, db_access, design_access, tab_access, assistant_access, attached_ppm_mcp, design_policy, design_check_tool })
}

#[cfg(test)]
mod settings_scope_tests {
    use super::settings_scope_args;

    fn value_of<'a>(args: &[&'a str], flag: &str) -> Option<&'a str> {
        args.iter().position(|a| *a == flag).map(|i| args[i + 1])
    }

    /// Victor M1 / L3: a normal chat never loads `local` settings, a bound chat starts none of the user's MCP servers,
    /// and the Assistant stays isolated (TS `CLAUDE_SETTING_SOURCES`, `strictMcpConfig`, `isolated`).
    #[test]
    fn every_chat_names_its_setting_sources_and_bound_chats_are_strict() {
        let normal = settings_scope_args(false, false);
        assert_eq!(value_of(normal, "--setting-sources"), Some("user,project"));
        assert!(!normal.contains(&"--strict-mcp-config"));

        let bound = settings_scope_args(false, true);
        assert_eq!(value_of(bound, "--setting-sources"), Some("user,project"));
        assert!(bound.contains(&"--strict-mcp-config"));

        for policy in [false, true] {
            let assistant = settings_scope_args(true, policy);
            assert_eq!(value_of(assistant, "--setting-sources"), Some(""));
            assert_eq!(assistant.iter().filter(|a| **a == "--strict-mcp-config").count(), 1);
        }
    }
}

#[cfg(test)]
mod sessions_on_tests {
    use super::*;
    use serde_json::json;

    /// TS `chat.service.ts` attaches the sessions server for a manager, the Assistant, a session/vault/task tool or the org chart,
    /// never for `memory_wait` alone: a default chat's CLI starts without `ppm-sessions`.
    #[test]
    fn a_default_chat_gets_no_sessions_server_and_a_session_tool_switch_adds_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        let id = "c1";
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Chat','2026-12-02T00:00:00.000Z')", [id]).unwrap();
        assert!(crate::memory_guard::config::memory_wait_tool_on(&json!({})), "memory_wait is on by default");
        assert!(!sessions_on(&db, &json!({}), "demo", id, false, false), "memory_wait alone must not attach ppm-sessions");
        assert!(sessions_on(&db, &json!({"ppm_tools": {"session_status": true}}), "demo", id, false, false));
    }
}
