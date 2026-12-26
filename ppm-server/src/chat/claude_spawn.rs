//! What a chat's Claude CLI is spawned with: its arguments and the MCP accesses behind them (TS `buildQueryOptions`).
//! A turn and a warm spare (`claude_spare.rs`) both build it here, so a spare is adopted only when it is exactly the
//! process the turn would have started.

use crate::Server;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

/// The environment a chat's CLI gets beside the server's own (`chat_child_env` + the entrypoint label), with the chat's
/// own token for the `ppm` its shells run (`chat_cli_token`). The token stays the same while a process of the session
/// holds it, so a kept CLI's fingerprint still matches the next turn's.
pub(crate) fn child_env(server: &Server, project: &str, chat_token: &crate::chat_cli_token::ChatCliToken) -> Vec<(&'static str, String)> {
    let mut env = server.chat_child_env(project);
    env.push(("CLAUDE_CODE_ENTRYPOINT", "ppm".to_owned()));
    env.push(chat_token.env());
    env
}

/// Whether the chat's turns carry PPM's session tools server (collaboration, schedules, vault, tasks, org, and the tools
/// that replace the `ppm` commands a chat's shell cannot run, which attach it for every chat: see `collab::any_enabled`).
pub(crate) fn sessions_on(db: &rusqlite::Connection, ai: &Value, project: &str, id: &str, design: bool, ext_bound: bool) -> bool {
    crate::assistant::report_tools::is_reporting_manager(db, id).unwrap_or(false)
        || crate::org::enabled(db).unwrap_or(false)
        || crate::collab::any_enabled(ai)
        || (project != "__assistant__" && crate::collab::schedules::any_enabled(ai))
        || crate::vault::tools::any_enabled(ai, project == "__assistant__", ext_bound)
        || crate::tasks::mcp_create::attach_for(db, ai, project, design, ext_bound)
}

/// Whether an Antigravity chat's turn carries the session tools server: the collaboration, schedule, task and org
/// switches as before, and (ppm/140) the vault tools, which are served on that same server. `ppm_tools` is false for
/// a design chat, an extension turn and the Assistant, none of which gets it.
pub(crate) fn antigravity_sessions_on(ai: &Value, ppm_tools: bool, org_on: bool, task_attach: bool, project: &str, extension: bool) -> bool {
    ppm_tools
        && (org_on
            || crate::collab::any_enabled(ai)
            || crate::collab::schedules::any_enabled(ai)
            || crate::vault::tools::any_enabled(ai, project == "__assistant__", extension)
            || task_attach)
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
///
/// An Assistant CLI is fingerprinted by its startup switches only (TS `startupPermissionsChanged`): TS keeps an open
/// Assistant chat's CLI across every other settings save (instructions, persona, MCP servers), and the CLI keeps the
/// prompt it started with, so neither the settings nor the appended prompt they build may make the next turn cold. A
/// change of the switches tears the CLI down as `assistant_permissions` and is still part of the fingerprint.
pub(crate) fn print(args: &[&str], paths: &[String], facts: Facts<'_>) -> super::claude_warm::SpawnPrint {
    let Facts { cwd, env, restricted, assistant_cfg, binding, design, specs, config_dir, init } = facts;
    // The chat's token is per session, as `--session-id` is: masked, so a spare started under another id still matches.
    let env: Vec<(&str, &str)> =
        env.iter().map(|(k, v)| (*k, if *k == crate::chat_cli_token::ENV { "<chat-token>" } else { v.as_str() })).collect();
    let assistant = if restricted {
        use crate::assistant::save_listeners::{act_on_own, full_mode};
        json!({"actOnOwn": act_on_own(assistant_cfg), "full": full_mode(assistant_cfg)})
    } else {
        assistant_cfg.clone()
    };
    let facts = json!({"cwd": cwd, "env": env, "restricted": restricted, "assistant": assistant, "binding": binding, "design": design,
        "specs": specs, "configDir": config_dir, "init": init});
    let args: Vec<&str> = if restricted {
        let after_prompt_flag = |i: usize| i > 0 && args[i - 1] == "--append-system-prompt";
        args.iter().enumerate().map(|(i, a)| if after_prompt_flag(i) { "<assistant-instructions>" } else { *a }).collect()
    } else {
        args.to_vec()
    };
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    super::claude_warm::SpawnPrint::new(&args, &paths, facts)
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
    /// PPM's own MCP servers (tab, database, design, sessions/specs). Off for an agent proxy turn, which TS sends
    /// straight to the provider without `prepareSend` (`proxy-agent-turn.ts`); the user's own servers still load.
    pub(crate) ppm_tools: bool,
    /// A new chat asked to run in a worktree of its own with this name (`--worktree`, TS `extraArgs.worktree`). The CLI
    /// creates it and, from then on, resumes the session there by itself, so only the session's first spawn carries it.
    pub(crate) worktree: Option<&'a str>,
    /// The turn's own `oneMContext` (an internal caller's); None follows the provider's `context_1m` switch.
    pub(crate) one_m: Option<bool>,
}

/// The model name a chat's CLI is started with (`--model`, the SDK host's `model`). The CLI gives a model its 1M-token
/// context window when the name carries the `[1m]` suffix, so "1M context" (the turn's own `oneMContext`, else the
/// provider's `context_1m` switch) is carried by the name, on the argv path as on the SDK host's: before this the argv
/// named the model bare and the switch never reached the CLI (ppm/441). PPM adds the suffix only to the models known to
/// take it (`takes_1m`) and never behind a gateway (`via_gateway`), whose model ids and betas it cannot vouch for. A
/// chat's own pick that already names `[1m]` keeps it, unless the turn turned 1M off. The name differs with the switch,
/// so a warm or spare CLI started under the other setting is never reused for the turn (its fingerprint holds the argv).
pub(crate) fn cli_model(model: &str, one_m: Option<bool>, provider: &Value) -> String {
    let base_url = std::env::var("ANTHROPIC_BASE_URL").ok();
    cli_model_with(model, one_m, provider, base_url.as_deref())
}

/// `cli_model` with the server's `ANTHROPIC_BASE_URL` given.
fn cli_model_with(model: &str, one_m: Option<bool>, provider: &Value, env_base_url: Option<&str>) -> String {
    let bare = strip_1m(model);
    let picked_1m = bare.len() != model.len();
    let on = one_m.unwrap_or_else(|| picked_1m || one_m_switch(provider));
    if on && (picked_1m || (takes_1m(bare) && !via_gateway(provider, env_base_url))) {
        format!("{bare}[1m]")
    } else {
        bare.to_owned()
    }
}

/// Whether 1M is on for a CLI: the turn's own `oneMContext`, else the provider's switch.
pub(crate) fn window_on(one_m: Option<bool>, provider: &Value) -> bool {
    one_m.unwrap_or_else(|| one_m_switch(provider))
}

/// Claude goes through a gateway rather than Anthropic's API: a base URL in the provider's settings, or one in the
/// server's own environment (`env_base_url`) other than PPM's own proxy (which forwards to Anthropic, as
/// `claude_env::build` treats it). Anthropic's own API address named outright is no gateway.
fn via_gateway(provider: &Value, env_base_url: Option<&str>) -> bool {
    let gateway = |u: &str| {
        let u = u.trim().to_ascii_lowercase();
        !u.is_empty() && !u.contains("://api.anthropic.com")
    };
    provider["base_url"].as_str().is_some_and(gateway) || env_base_url.is_some_and(|u| gateway(u) && !u.contains("/proxy"))
}

/// The provider's "1M context" switch: on unless someone switched it off. PPM writes `context_1m` only when the switch
/// is turned (Settings, the Assistant's settings tools), so a fresh config and an upgraded one that never touched it have
/// no value, and both mean on; `false` is a choice and stays.
pub(crate) fn one_m_switch(provider: &Value) -> bool {
    match &provider["context_1m"] {
        Value::Null => true,
        v => truthy(v),
    }
}

/// `model` without the `[1m]` context suffix, whatever its case.
pub(crate) fn strip_1m(model: &str) -> &str {
    let lower = model.to_ascii_lowercase();
    if lower.ends_with("[1m]") { &model[..model.len() - 4] } else { model }
}

/// The models PPM adds `[1m]` to: the ones whose 1M window CLI 2.1.357 names (its changelog: Opus 5.6 and Sonnet 5.6
/// "1M context"; Opus 5.5 and Sonnet 5.5 measured at 1,000,000 with `[1m]`), and the `opus` / `sonnet` aliases, which
/// the CLI resolves to one of them and accepts as `opus[1m]` / `sonnet[1m]`. Anything else (Haiku, Fable, an older or a
/// gateway's id) keeps its bare name: a substring match sent `[1m]` to every `claude-opus-4-*` a client named.
const TAKES_1M: &[&str] = &["claude-opus-5-6", "claude-opus-5-5", "claude-sonnet-5-6", "claude-sonnet-5-5", "opus", "sonnet"];

/// Whether PPM may add `[1m]` to `model`: one of `TAKES_1M`, by id (a dated id such as `claude-opus-5-6-20261201`
/// counts) or alias, in any case.
fn takes_1m(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    let undated = match m.rsplit_once('-') {
        Some((head, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => m.as_str(),
    };
    TAKES_1M.contains(&undated)
}

/// Where a 1M chat auto-compacts. `true`: near 1M (`CLAUDE_CODE_AUTO_COMPACT_WINDOW=1000000`), so a long chat keeps all of
/// its window. `false`: wherever the CLI puts it by itself (near 400K for a 1M model from 2.1.334), which sends fewer
/// tokens on each late turn and leaves a user's own `autoCompactWindow` or `/autocompact` in force. The user chose the
/// CLI's own point ("Để claude tự nén", 23/12/2026); this is the one line to change for the other.
const COMPACT_AT_1M: bool = false;

/// The CLI's auto-compaction window, in tokens: a 1M chat's (`COMPACT_AT_1M`), and the 200K a chat with 1M off is held to.
const ONE_M_WINDOW: &str = "1000000";
const OFF_WINDOW: &str = "200000";

/// What the CLI's environment says about the context window, for a CLI started with `cli_model` (the name `cli_model`
/// gave it) and 1M `on` or off (`window_on`). The name alone does not decide it on a current CLI: Opus 5.6 and Sonnet 5.6
/// have a 1M window under their bare names, and from 2.1.334 the CLI auto-compacts a 1M model near 400K.
/// - `[1m]`: compact at 1M when `COMPACT_AT_1M`, else nothing (the CLI's own threshold).
/// - Off: `CLAUDE_CODE_DISABLE_1M_CONTEXT=1` and `CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000`, whatever the model, so the
///   chat and any subagent on a natively-1M model are held to 200K: the CLI says the first alone does not hold a model
///   whose own window is above 200K ("To enforce it, set CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000").
/// - On with a model that takes no `[1m]` (Haiku, Fable, a gateway's): nothing, as before.
///
/// The entries are part of the CLI's fingerprint, so a CLI started under the other setting is never reused.
///
/// A window the user set themselves at 200K or below (`user_compact_window`) is left in force with 1M off: the CLI ranks
/// the environment above the user's `autoCompactWindow`, so PPM's 200K would raise it.
pub(crate) fn context_env(cli_model: &str, on: bool) -> Vec<(&'static str, String)> {
    context_env_with(cli_model, on, user_compact_window())
}

/// `context_env` with the user's own auto-compact window given.
fn context_env_with(cli_model: &str, on: bool, user_window: Option<u64>) -> Vec<(&'static str, String)> {
    if strip_1m(cli_model).len() != cli_model.len() {
        if COMPACT_AT_1M { vec![("CLAUDE_CODE_AUTO_COMPACT_WINDOW", ONE_M_WINDOW.to_owned())] } else { Vec::new() }
    } else if !on {
        let mut env = vec![("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1".to_owned())];
        if !user_window.is_some_and(|w| w <= OFF_WINDOW_TOKENS) {
            env.push(("CLAUDE_CODE_AUTO_COMPACT_WINDOW", OFF_WINDOW.to_owned()));
        }
        env
    } else {
        Vec::new()
    }
}

const OFF_WINDOW_TOKENS: u64 = 200_000;

/// The auto-compact window the user set for Claude Code themselves, the lower of: `CLAUDE_CODE_AUTO_COMPACT_WINDOW` in
/// the server's environment (which the CLI inherits) and `autoCompactWindow` in their `settings.json` (in
/// `CLAUDE_CONFIG_DIR`, else `~/.claude`). A project's own settings and a window saved per model with `/autocompact`
/// are not read.
fn user_compact_window() -> Option<u64> {
    let from_env = std::env::var("CLAUDE_CODE_AUTO_COMPACT_WINDOW").ok().and_then(|v| parse_window(&Value::String(v)));
    let from_settings = crate::platform::claude_config_dir()
        .and_then(|dir| std::fs::read(dir.join("settings.json")).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|s| parse_window(&s["autoCompactWindow"]));
    [from_env, from_settings].into_iter().flatten().min()
}

/// A window as the CLI takes it: a number of tokens, or text with an optional `k` or `M` suffix ("150k", "1M").
fn parse_window(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim().to_ascii_lowercase();
    let (digits, scale) = match s.strip_suffix('k') {
        Some(d) => (d, 1_000.0),
        None => match s.strip_suffix('m') {
            Some(d) => (d, 1_000_000.0),
            None => (s.as_str(), 1.0),
        },
    };
    let n: f64 = digits.trim().parse().ok()?;
    (n.is_finite() && n > 0.0).then(|| (n * scale) as u64)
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
    /// What the SDK host's options carry where the argv has flags (`host_options`).
    pub(crate) allowed_tools: Vec<String>,
    pub(crate) disallowed_tools: Vec<String>,
    /// The session's own instructions (design or Assistant) and the extension binding's, in TS's order.
    pub(crate) session_instructions: Option<String>,
    pub(crate) extension_instructions: Option<String>,
    /// The worktree the first spawn asked for, which the SDK host's options carry as `extraArgs` (the argv has `--worktree`).
    pub(crate) worktree: Option<String>,
    /// The context window the CLI's environment names for the model (`context_env`): spawned with it and fingerprinted.
    pub(crate) context_env: Vec<(&'static str, String)>,
    /// The chat's token for the `ppm` its shells run, held as long as the process it is put in.
    pub(crate) chat_token: crate::chat_cli_token::ChatCliToken,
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

    /// The per-process MCP config files, written only while a CLI started from `args` starts (`mcp_handoff`).
    pub(crate) fn config_files(&self) -> crate::mcp_handoff::ConfigFiles {
        crate::mcp_handoff::ConfigFiles::of(
            [
                self.extension_access.as_ref().map(|a| a.config_file()),
                self.spec_access.as_ref().map(|a| a.config_file()),
                self.db_access.as_ref().map(|a| a.config_file()),
                self.design_access.as_ref().map(|a| a.config_file()),
                self.tab_access.as_ref().and_then(|a| a.config_file()),
                self.assistant_access.as_ref().map(|a| a.config_file()),
            ]
            .into_iter()
            .flatten(),
        )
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

/// `LivePermissionMode.switchable`: the chat's mode may change while its CLI runs. A PPM Assistant chat's mode is its
/// policy's and so is an extension-bound chat's: both fixed when the CLI starts.
pub(crate) fn mode_switchable(restricted: bool, extension_policy: bool) -> bool {
    !restricted && !extension_policy
}

pub(crate) async fn plan(i: Inputs<'_>) -> io::Result<Plan> {
    let Inputs { server, project, id, started, mode, model, effort, binding, extension_turn, restricted, design, sessions_on, tabs_on, ai, assistant_cfg, limit, ppm_tools, worktree, one_m } = i;
    let provider = &ai["providers"]["claude"];
    let policy = binding.get("toolPolicy").filter(|v| !v.is_null());
    let model = cli_model(model, one_m, provider);
    let mut args = vec![
        "--include-partial-messages",
        if started { "--resume" } else { "--session-id" },
        id,
        "--permission-mode",
        mode,
        "--model",
        model.as_str(),
    ];
    // The thinking flags the reference's SDK puts on the CLI's command line from `thinking` (`host_options`), in its
    // order: without `--thinking-display` the CLI asks for `display: "updates"` and its `thinking_delta`s come back empty.
    // A chat's mode can change while its CLI runs (`set_permission_mode`). The CLI refuses a switch to Bypass unless it was
    // started allowing it ("Cannot set permission mode to bypassPermissions because the session was not launched with
    // --dangerously-skip-permissions", measured), so such a CLI is started with the allowance: it permits the switch and
    // makes none. The Assistant and a chat an extension bound by tool policy never switch.
    if mode_switchable(restricted, policy.is_some()) {
        args.push("--allow-dangerously-skip-permissions");
    }
    let thinking_flags = thinking_args(&thinking_config(provider));
    args.extend(thinking_flags.iter().map(String::as_str));
    if let Some(effort) = effort {
        args.extend(["--effort", effort]);
    }
    args.extend(settings_scope_args(project == "__assistant__", policy.is_some()));
    let extension_access=if binding["toolsets"].as_array().is_some_and(|v|!v.is_empty()){
        Some(crate::extensions::mcp::Access::new(server,id,binding["extensionId"].as_str().ok_or_else(||io::Error::other("Invalid extension binding"))?,if extension_turn{"extension"}else{"ws"})?)
    }else{None};
    let spec_access = if restricted {
        Some(crate::specs::mcp::Access::new_scoped(server,project,id,false,true)?)
    } else if !ppm_tools {
        None
    } else if !design && binding.is_null() {
        Some(crate::specs::mcp::Access::new(server,project,id,sessions_on)?)
    } else { None };
    let db_access = if spec_access.as_ref().is_some_and(|a| a.has_specs()) { crate::database::mcp::Access::offered(server,project,id).await? } else {None};
    let design_access=if ppm_tools && design && !restricted && binding.is_null(){Some(crate::design_mcp::Access::new(server,project,id).await?)}else{None};
    if let Some(access)=&design_access{args.extend(["--mcp-config",access.path(),"--append-system-prompt",&access.instructions]);}
    if let Some(access)=&db_access{args.extend(["--mcp-config",access.path()]);}
    let tab_access=if ppm_tools && tabs_on && !restricted && !design && binding.is_null(){Some(crate::tab_tools::Access::new(server,id)?)}else{None};
    if let Some(access)=&tab_access{args.extend(["--mcp-config",access.path()]);}
    if let Some(access)=&spec_access{args.extend(["--mcp-config",access.path()]);}
    let assistant_access=if project=="__assistant__"{Some(crate::assistant::mcp::Access::new_with_servers(server,id,assistant_cfg)?)}else{None};
    let design_policy = !restricted && policy.is_none() && design && mode == "acceptEdits";
    let design_check_tool = (!restricted && policy.is_none() && design && design_access.is_some())
        .then_some(super::allowed_tools::CLAUDE_DESIGN_CHECK_TOOL);
    let allowed_list = super::allowed_tools::allowed_tools_for(super::allowed_tools::AllowedToolsParams {
        is_bypass: mode == "bypassPermissions",
        agent_teams: provider["agent_teams"] == true,
        design_policy,
        design_check_tool,
        assistant_policy: restricted,
        extension_policy: policy.is_some(),
    });
    let allowed_tools_csv = allowed_list.join(",");
    let allowed_tools: Vec<String> = allowed_list.iter().map(|t| (*t).to_owned()).collect();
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
    let disallowed_list = super::allowed_tools::disallowed_tools_for(
        ai,
        attached_ppm_mcp.session_collab,
        restricted,
        assistant_cfg,
    );
    let disallowed_csv = disallowed_list.join(",");
    let disallowed_tools: Vec<String> = disallowed_list.iter().map(|t| t.to_string()).collect();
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
    let worktree=worktree.filter(|name|!started&&super::session_worktree::name_ok(name));
    if let Some(name)=worktree{args.extend(["--worktree",name]);}
    let worktree=worktree.map(str::to_owned);
    let session_instructions = assistant_instructions.clone().or_else(|| design_access.as_ref().map(|a| a.instructions.clone()));
    let extension_instructions = binding["instructions"].as_str().map(str::to_owned);
    let args = args.into_iter().map(str::to_owned).collect();
    let context_env = context_env(&model, window_on(one_m, provider));
    let chat_token = server.chat_cli_tokens.open(id, project);
    Ok(Plan { args, extension_access, spec_access, db_access, design_access, tab_access, assistant_access, attached_ppm_mcp, design_policy, design_check_tool,
        allowed_tools, disallowed_tools, session_instructions, extension_instructions, worktree, context_env, chat_token })
}

/// TS `resolveThinkingConfig` over the provider's `thinking_budget_tokens`: 0 turns thinking off, a budget enables it,
/// anything else is adaptive. Shown thinking is always asked for as a summary.
pub(crate) fn thinking_config(provider: &Value) -> Value {
    match provider["thinking_budget_tokens"].as_f64() {
        Some(b) if b == 0.0 => json!({"type": "disabled"}),
        Some(b) if b > 0.0 => json!({"type": "enabled", "budgetTokens": provider["thinking_budget_tokens"], "display": "summarized"}),
        _ => json!({"type": "adaptive", "display": "summarized"}),
    }
}

/// The SDK's command-line form of a `thinking` option (`sdk.mjs`, the `--thinking` switch in its argv builder).
pub(crate) fn thinking_args(thinking: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match thinking["type"].as_str() {
        Some("enabled") if thinking["budgetTokens"].is_null() => out.push("--thinking=adaptive".to_owned()),
        Some("enabled") => out.push(format!("--max-thinking-tokens={}", thinking["budgetTokens"])),
        Some("disabled") => out.push("--thinking=disabled".to_owned()),
        Some("adaptive") => out.push("--thinking=adaptive".to_owned()),
        _ => {}
    }
    if thinking["type"] != "disabled" {
        if let Some(display) = thinking["display"].as_str() {
            out.push(format!("--thinking-display={display}"));
        }
    }
    out
}

/// What the SDK host's options take beside the plan.
pub(crate) struct OptionInputs<'a> {
    pub(crate) cli: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) id: &'a str,
    pub(crate) started: bool,
    pub(crate) mode: &'a str,
    /// TS `opts.model ?? config.model`: the turn's or the Assistant's model, else the provider's, else none.
    pub(crate) model: Option<&'a str>,
    pub(crate) effort: Option<&'a str>,
    pub(crate) provider: &'a Value,
    /// An Assistant session (`assistantPolicy`): no setting sources, strict MCP config.
    pub(crate) restricted: bool,
    /// The chat has an extension tool policy (`extensionPolicy`).
    pub(crate) extension_policy: bool,
    /// `buildQueryEnv`'s environment (`claude_env::query_env`).
    pub(crate) env: &'a std::collections::HashMap<String, String>,
    /// The user's servers (`resolveMcpServers`), for an ordinary chat.
    pub(crate) user_servers: Value,
    pub(crate) limit: &'a str,
    /// The turn's own `oneMContext` (TS `opts.oneMContext ?? config.context_1m`); None follows the provider's setting.
    pub(crate) one_m: Option<bool>,
    /// Claude's own next-message suggestions (`claudeNativeSuggestionsOn`): opt-in, read when the CLI starts.
    pub(crate) prompt_suggestions: bool,
}

/// What a chat's Claude CLI is initialized with: the file-change hooks, and Claude's own next-message suggestions when
/// they are switched on (the SDK's `promptSuggestions`, which it sends in `initialize`). Read when the CLI starts and
/// never again: once on, every turn of that CLI pays for one.
pub(crate) fn chat_init(ai: &Value) -> Value {
    let mut init = crate::basic::file_changes::capture::hooks();
    if crate::suggestions::settings::claude_native_on(ai) {
        init["promptSuggestions"] = json!(true);
    }
    init
}

/// TS `buildQueryOptions` (`claude-agent-sdk.ts:1070-1151`) as the call site fills it (`:1879-1896`), for `query.open`.
pub(crate) fn host_options(plan: &Plan, i: OptionInputs<'_>) -> io::Result<Value> {
    let p = i.provider;
    // `buildSystemPromptOption`: the Assistant gets its instructions only; any other chat the provider's
    // additional instructions, its design instructions and its extension's, each trimmed, empty ones dropped.
    let parts: Vec<String> = if i.restricted {
        vec![plan.session_instructions.clone()]
    } else {
        vec![p["system_prompt"].as_str().map(str::to_owned), plan.session_instructions.clone(), plan.extension_instructions.clone()]
    }
    .into_iter()
    .flatten()
    .map(|s| crate::basic::appearance::js_trim(&s).to_owned())
    .filter(|s| !s.is_empty())
    .collect();
    let system_prompt = if parts.is_empty() {
        json!({"type": "preset", "preset": "claude_code"})
    } else {
        json!({"type": "preset", "preset": "claude_code", "append": parts.join("\n\n")})
    };
    // `mcpServers` in the call site's order: the user's, design, tab tools, database, sessions/specs, extension;
    // the Assistant its own servers; an extension-bound chat its extension's only. Each access's config holds them; the
    // host writes its own file of them and removes it once the CLI is initialized, so no file is written here.
    let mut servers = serde_json::Map::new();
    if !i.restricted && !i.extension_policy {
        for (name, server) in i.user_servers.as_object().into_iter().flatten() {
            servers.insert(name.clone(), server.clone());
        }
    }
    let mut merge = |file: Option<&crate::mcp_handoff::McpConfigFile>| {
        let Some(file) = file else { return };
        for (name, server) in file.config()["mcpServers"].as_object().into_iter().flatten() {
            servers.insert(name.clone(), server.clone());
        }
    };
    if i.restricted {
        merge(plan.assistant_access.as_ref().map(|a| a.config_file()));
        merge(plan.spec_access.as_ref().map(|a| a.config_file()));
    } else if i.extension_policy {
        merge(plan.extension_access.as_ref().map(|a| a.config_file()));
    } else {
        merge(plan.design_access.as_ref().map(|a| a.config_file()));
        merge(plan.tab_access.as_ref().and_then(|a| a.config_file()));
        merge(plan.db_access.as_ref().map(|a| a.config_file()));
        merge(plan.spec_access.as_ref().map(|a| a.config_file()));
        merge(plan.extension_access.as_ref().map(|a| a.config_file()));
    }
    // `buildModelQueryOptions`: the [1m] suffix (`cli_model`, the argv's rule), effort, thinking.
    let model = i.model.filter(|m| !m.is_empty()).map(|m| cli_model(m, i.one_m, p));
    let use_1m = model.as_deref().is_some_and(|m| m.to_ascii_lowercase().ends_with("[1m]"));
    let mut env = i.env.clone();
    let window = context_env(model.as_deref().unwrap_or(""), window_on(i.one_m, p));
    env.extend(window.into_iter().map(|(k, v)| (k.to_owned(), v)));
    let thinking = thinking_config(p);
    let mut o = serde_json::Map::new();
    let cli = i.cli.to_string_lossy();
    if cfg!(windows) && [".js", ".cjs", ".mjs"].iter().any(|e| cli.to_ascii_lowercase().ends_with(e)) {
        o.insert("executable".into(), json!("node"));
    }
    o.insert("pathToClaudeCodeExecutable".into(), json!(cli));
    if i.started {
        o.insert("resume".into(), json!(i.id));
    } else {
        o.insert("sessionId".into(), json!(i.id));
    }
    o.insert("cwd".into(), json!(i.cwd));
    o.insert("systemPrompt".into(), system_prompt);
    o.insert("settingSources".into(), if i.restricted { json!([]) } else { json!(["user", "project"]) });
    o.insert("env".into(), json!(env));
    o.insert("settings".into(), json!({"permissions": {"allow": [], "deny": []}}));
    o.insert("allowedTools".into(), json!(plan.allowed_tools));
    if !plan.disallowed_tools.is_empty() {
        o.insert("disallowedTools".into(), json!(plan.disallowed_tools));
    }
    if !servers.is_empty() {
        o.insert("mcpServers".into(), Value::Object(servers));
    }
    if i.restricted || i.extension_policy {
        o.insert("strictMcpConfig".into(), json!(true));
    }
    o.insert("permissionMode".into(), json!(i.mode));
    // `allowDangerouslySkipPermissions: bypass || modeSwitchable` (see `plan`).
    o.insert("allowDangerouslySkipPermissions".into(), json!(i.mode == "bypassPermissions" || mode_switchable(i.restricted, i.extension_policy)));
    if let Some(model) = model {
        o.insert("model".into(), json!(model));
    }
    if let Some(effort) = i.effort {
        o.insert("effort".into(), json!(effort));
    }
    if let Ok(turns) = i.limit.parse::<u64>() {
        if turns > 0 {
            o.insert("maxTurns".into(), json!(turns));
        }
    }
    if p["max_budget_usd"].as_f64().is_some_and(|v| v != 0.0) {
        o.insert("maxBudgetUsd".into(), p["max_budget_usd"].clone());
    }
    o.insert("thinking".into(), thinking);
    if use_1m && i.env.get("ANTHROPIC_API_KEY").is_some_and(|k| !k.is_empty()) {
        o.insert("betas".into(), json!(["context-1m-2025-08-07"]));
    }
    o.insert("includePartialMessages".into(), json!(true));
    // Claude's own next-message suggestions, opt-in: once on, every turn of this subprocess pays for one.
    if i.prompt_suggestions {
        o.insert("promptSuggestions".into(), json!(true));
    }
    if let Some(name) = &plan.worktree {
        o.insert("extraArgs".into(), json!({"worktree": name}));
    }
    Ok(Value::Object(o))
}

type Boxed<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<T>> + Send + 'a>>;

/// What a turn's host query is built from (kept out of the turn's own future, which is already very large).
pub(crate) struct TurnHost<'a> {
    pub(crate) server: &'a Server,
    pub(crate) project: &'a str,
    pub(crate) cwd: &'a Path,
    pub(crate) id: &'a str,
    pub(crate) cli: &'a std::ffi::OsStr,
    pub(crate) started: bool,
    pub(crate) mode: &'a str,
    pub(crate) model: Option<&'a str>,
    pub(crate) effort: Option<&'a str>,
    pub(crate) ai: &'a Value,
    pub(crate) restricted: bool,
    pub(crate) extension_policy: bool,
    pub(crate) token: Option<&'a str>,
    pub(crate) limit: &'a str,
    pub(crate) one_m: Option<bool>,
}

/// A turn's `query.open` options: `buildQueryEnv`, the user's MCP servers, `buildQueryOptions`.
pub(crate) fn turn_host_options<'a>(plan: &'a Plan, t: TurnHost<'a>) -> Boxed<'a, Value> {
    Box::pin(async move {
        let env = super::claude_env::query_env(super::claude_env::EnvInputs {
            server: t.server,
            project: t.project,
            assistant: t.restricted,
            token: t.token,
            ai: t.ai,
            config_dir: None,
            session_id: Some(t.id),
            chat_token: Some(&plan.chat_token),
        });
        let user_servers = if t.restricted || t.extension_policy {
            Value::Null
        } else {
            crate::basic::mcp_auth::servers_for(t.server, &t.cwd.to_string_lossy()).await
        };
        host_options(plan, OptionInputs {
            cli: Path::new(t.cli),
            cwd: t.cwd,
            id: t.id,
            started: t.started,
            mode: t.mode,
            model: t.model,
            effort: t.effort,
            provider: &t.ai["providers"]["claude"],
            restricted: t.restricted,
            extension_policy: t.extension_policy,
            env: &env,
            user_servers,
            limit: t.limit,
            one_m: t.one_m,
            prompt_suggestions: crate::suggestions::settings::claude_native_on(t.ai),
        })
    })
}

/// Opens a turn's CLI on the SDK host. `again`: a retry, whose env follows the token now in use and which resumes
/// once the conversation exists (`resume`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_turn_host(
    server: &Server,
    project: &str,
    id: &str,
    ai: &Value,
    restricted: bool,
    token: Option<&str>,
    options: &Value,
    hooks_init: &Value,
    again: Option<bool>,
) -> Boxed<'static, crate::claude::Connection> {
    let options = match again {
        None => options.clone(),
        Some(resume) => {
            let env = super::claude_env::query_env(super::claude_env::EnvInputs {
                server,
                project,
                assistant: restricted,
                token,
                ai,
                config_dir: None,
                session_id: Some(id),
                // The CLI opened again keeps the token the first open carried (`respawn_options`).
                chat_token: None,
            });
            respawn_options(options, env, &ai["providers"]["claude"], resume)
        }
    };
    let (session, hooks_init) = (id.to_owned(), hooks_init.clone());
    Box::pin(async move {
        let host = super::sdk_host::host().map_err(io::Error::other)?;
        crate::claude::Connection::open_host(crate::claude_host::Open { host, session, options, hooks_init: Some(hooks_init), prompt: None }).await
    })
}

/// The options of a CLI started again (a crash retry, a new account or token): `buildQueryEnv` for the token it now
/// uses, the `betas` that depend on it, and `resume` once the conversation exists (TS `rebuildQuery`).
pub(crate) fn respawn_options(options: &Value, mut env: std::collections::HashMap<String, String>, _provider: &Value, resume: bool) -> Value {
    let mut o = options.clone();
    let api_key = env.get("ANTHROPIC_API_KEY").is_some_and(|k| !k.is_empty());
    // The window the CLI was opened with (`context_env`) holds for the CLI started again: its entries are carried over.
    for key in WINDOW_KEYS {
        if let Some(v) = options["env"][key].as_str() {
            env.insert(key.to_owned(), v.to_owned());
        }
    }
    // So does the chat's token: the turn that opened the CLI still holds it.
    if let Some(v) = options["env"][crate::chat_cli_token::ENV].as_str() {
        env.insert(crate::chat_cli_token::ENV.to_owned(), v.to_owned());
    }
    o["env"] = json!(env);
    if let Some(map) = o.as_object_mut() {
        map.remove("betas");
        if resume {
            if let Some(id) = map.remove("sessionId") {
                map.insert("resume".into(), id);
            }
        }
    }
    // The beta follows the model's own name, as on the first open (`host_options`): `[1m]` and an API key.
    let one_m = o["model"].as_str().is_some_and(|m| m.to_ascii_lowercase().ends_with("[1m]"));
    if one_m && api_key {
        o["betas"] = json!(["context-1m-2025-08-07"]);
    }
    o
}

/// The environment entries `context_env` can set.
const WINDOW_KEYS: [&str; 2] = ["CLAUDE_CODE_AUTO_COMPACT_WINDOW", "CLAUDE_CODE_DISABLE_1M_CONTEXT"];

/// A command line's `--model` without `[1m]`: the turn goes without 1M (an account with no long-context access).
pub(crate) fn args_without_1m(args: &mut [String]) {
    if let Some(at) = args.iter().position(|a| a == "--model").map(|i| i + 1).filter(|i| *i < args.len()) {
        args[at] = strip_1m(&args[at]).to_owned();
    }
}

/// An SDK host's options without 1M: the bare model, the window held to 200K (`context_env` off) and no `context-1m` beta.
pub(crate) fn host_options_without_1m(options: &mut Value) {
    let Some(o) = options.as_object_mut() else { return };
    let model = o.get("model").and_then(Value::as_str).map(|m| strip_1m(m).to_owned());
    if let Some(model) = model {
        o.insert("model".into(), json!(model));
    }
    o.remove("betas");
    let env = o.entry("env").or_insert_with(|| json!({}));
    if let Some(env) = env.as_object_mut() {
        for key in WINDOW_KEYS {
            env.remove(key);
        }
        for (k, v) in context_env("", false) {
            env.insert(k.to_owned(), json!(v));
        }
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod cli_model_tests {
    use super::strip_1m;
    use serde_json::json;

    /// `cli_model` as if the server's environment named no `ANTHROPIC_BASE_URL`, whatever the shell running the tests has.
    fn cli_model(model: &str, one_m: Option<bool>, provider: &serde_json::Value) -> String {
        super::cli_model_with(model, one_m, provider, None)
    }

    /// `context_env` as if the user had set no auto-compact window of their own.
    fn context_env(model: &str, on: bool) -> Vec<(&'static str, String)> {
        super::context_env_with(model, on, None)
    }

    #[test]
    fn the_1m_switch_reaches_the_model_argument() {
        let on = json!({"context_1m": true});
        let off = json!({"context_1m": false});
        let unset = json!({});
        for model in ["claude-opus-5-6", "claude-opus-5-5", "claude-sonnet-5-6", "claude-sonnet-5-5", "opus", "sonnet"] {
            assert_eq!(cli_model(model, None, &on), format!("{model}[1m]"), "{model} with the switch on");
            assert_eq!(cli_model(model, None, &off), model, "{model} with the switch off");
            assert_eq!(cli_model(model, None, &unset), format!("{model}[1m]"), "{model} with no switch saved: on by default");
        }
        // Haiku and Fable never get the suffix, whatever the switch says.
        for model in ["claude-haiku-5-5", "haiku", "claude-fable-5-2", "fable"] {
            assert_eq!(cli_model(model, None, &on), model);
            assert_eq!(cli_model(model, None, &off), model);
            assert_eq!(cli_model(model, None, &unset), model);
        }
    }

    /// "1M context" is on unless the user switched it off: a fresh config and an upgraded one that never saved the
    /// switch have no `context_1m` at all (PPM writes it only when the switch is turned, in Settings or by the
    /// Assistant); `false` is a choice someone made, and stays.
    #[test]
    fn the_1m_switch_is_on_unless_switched_off() {
        use super::one_m_switch;
        // A fresh install's provider (`ppm init`, `ensure_codex_config_entry_db`): no `context_1m`.
        let fresh = json!({"type": "agent-sdk", "model": "claude-opus-5-6", "effort": "high", "max_turns": 1000,
            "permission_mode": "acceptEdits", "inherit_claude_mcp": true});
        // An upgraded machine that kept its settings and never touched the switch.
        let upgraded = json!({"type": "agent-sdk", "api_key_env": "", "model": "claude-opus-5-5", "effort": "high", "max_turns": 1000});
        let mut chose_off = upgraded.clone();
        chose_off["context_1m"] = json!(false);
        let mut chose_on = upgraded.clone();
        chose_on["context_1m"] = json!(true);
        assert!(one_m_switch(&fresh));
        assert!(one_m_switch(&upgraded));
        assert!(!one_m_switch(&chose_off));
        assert!(one_m_switch(&chose_on));
        assert_eq!(cli_model("claude-opus-5-6", None, &fresh), "claude-opus-5-6[1m]");
        assert_eq!(cli_model("claude-opus-5-5", None, &upgraded), "claude-opus-5-5[1m]");
        assert_eq!(cli_model("claude-opus-5-6", None, &chose_off), "claude-opus-5-6");
        assert_eq!(cli_model("claude-haiku-5-5", None, &fresh), "claude-haiku-5-5");
    }

    #[test]
    fn a_turn_s_own_choice_wins_over_the_switch() {
        let on = json!({"context_1m": true});
        let off = json!({"context_1m": false});
        // An internal caller that turned 1M off (the group-chat router) gets the bare name, an own `[1m]` pick included.
        assert_eq!(cli_model("claude-opus-5-6", Some(false), &on), "claude-opus-5-6");
        assert_eq!(cli_model("claude-sonnet-5-5[1m]", Some(false), &on), "claude-sonnet-5-5");
        assert_eq!(cli_model("claude-opus-5-6", Some(true), &off), "claude-opus-5-6[1m]");
        // A chat's own pick that names `[1m]` keeps it with the switch off, and is never doubled with it on.
        assert_eq!(cli_model("claude-sonnet-5-5[1m]", None, &off), "claude-sonnet-5-5[1m]");
        assert_eq!(cli_model("claude-sonnet-5-5[1m]", None, &on), "claude-sonnet-5-5[1m]");
        assert_eq!(cli_model("claude-opus-5-6[1M]", None, &on), "claude-opus-5-6[1m]");
    }

    #[test]
    fn the_suffix_is_not_part_of_the_model_s_name() {
        assert_eq!(strip_1m("claude-opus-5-6[1m]"), "claude-opus-5-6");
        assert_eq!(strip_1m("claude-opus-5-6[1M]"), "claude-opus-5-6");
        assert_eq!(strip_1m("claude-opus-5-6"), "claude-opus-5-6");
        assert_eq!(strip_1m("1m"), "1m");
    }

    #[test]
    fn the_switch_names_the_window_in_the_cli_s_environment_too() {
        use super::window_on;
        let on = json!({"context_1m": true});
        let off = json!({"context_1m": false});
        let window = |model: &str, provider: &serde_json::Value| context_env(&cli_model(model, None, provider), window_on(None, provider));
        let held_to_200k = vec![("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1".to_owned()), ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "200000".to_owned())];
        for model in ["claude-opus-5-6", "claude-opus-5-5", "claude-sonnet-5-6", "claude-sonnet-5-5", "opus", "sonnet"] {
            // On: the `[1m]` name alone; the CLI picks its own compaction point (`COMPACT_AT_1M` is off).
            assert!(window(model, &on).is_empty(), "{model} on");
            // Off: held to 200K by both entries; the first alone does not hold a model whose own window is above 200K.
            assert_eq!(window(model, &off), held_to_200k, "{model} off");
        }
        for model in ["claude-haiku-5-5", "haiku", "claude-fable-5-2"] {
            assert!(window(model, &on).is_empty(), "{model} on: no window said");
            // Off holds the chat's subagents too, which may run on a natively-1M model.
            assert_eq!(window(model, &off), held_to_200k, "{model} off");
        }
        // A turn that turned 1M off is held to 200K whatever the switch says.
        assert_eq!(context_env("claude-opus-5-6", window_on(Some(false), &on)), held_to_200k);
    }

    /// `[1m]` goes only to the models known to take it: a substring match gave it to every `claude-opus-4-*` a client named.
    #[test]
    fn only_the_known_1m_models_get_the_suffix() {
        let on = json!({"context_1m": true});
        for model in ["claude-opus-5-6", "CLAUDE-OPUS-5-6", "claude-opus-5-6-20261201", "claude-sonnet-5-5", "Opus", "sonnet"] {
            assert!(cli_model(model, None, &on).ends_with("[1m]"), "{model}");
        }
        for model in ["claude-opus-4-1", "claude-opus-4-8", "claude-opus-5", "claude-sonnet-5", "opusplan", "claude-sonnet-5-6-latest",
            "anthropic/claude-opus-5-6", "us.anthropic.claude-opus-5-6-v1:0", "claude-haiku-5-5", "claude-fable-5-2"] {
            assert_eq!(cli_model(model, None, &on), model, "{model}");
        }
    }

    /// Behind a gateway (`base_url` set) PPM adds no `[1m]`: the gateway's model ids and betas are its own. A chat's own
    /// `[1m]` pick is still the user's.
    #[test]
    fn a_gateway_gets_no_1m_suffix() {
        let gateway = json!({"context_1m": true, "base_url": "https://gw.example"});
        assert_eq!(cli_model("claude-opus-5-6", None, &gateway), "claude-opus-5-6");
        assert_eq!(cli_model("claude-opus-5-6[1m]", None, &gateway), "claude-opus-5-6[1m]");
        assert_eq!(cli_model("claude-opus-5-6", None, &json!({"base_url": "  "})), "claude-opus-5-6[1m]", "a blank URL is no gateway");
        assert_eq!(cli_model("claude-opus-5-6", None, &json!({"base_url": "https://api.anthropic.com"})), "claude-opus-5-6[1m]", "Anthropic's own API");
        // The server's own environment: a gateway there counts, PPM's own proxy and Anthropic's API do not.
        let with_env = |url| super::cli_model_with("claude-opus-5-6", None, &json!({}), Some(url));
        assert_eq!(with_env("https://llm-gateway.corp.example/v1"), "claude-opus-5-6");
        assert_eq!(with_env("http://127.0.0.1:8080/proxy"), "claude-opus-5-6[1m]");
        assert_eq!(with_env("https://API.anthropic.com"), "claude-opus-5-6[1m]");
    }

    /// With 1M off, a window the user set at 200K or below stays theirs: the CLI ranks PPM's environment above their
    /// `autoCompactWindow`, so PPM's 200K would raise it. A higher one is held down to 200K.
    #[test]
    fn one_m_off_keeps_a_lower_window_the_user_set() {
        use super::{context_env_with, parse_window};
        assert_eq!(context_env_with("claude-opus-5-6", false, Some(150_000)), vec![("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1".to_owned())]);
        assert_eq!(context_env_with("claude-opus-5-6", false, Some(200_000)), vec![("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1".to_owned())]);
        assert_eq!(
            context_env_with("claude-opus-5-6", false, Some(400_000)),
            vec![("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1".to_owned()), ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "200000".to_owned())]
        );
        assert!(context_env_with("claude-opus-5-6[1m]", true, Some(150_000)).is_empty(), "1M on says nothing either way");
        for (raw, tokens) in [(json!(150000), Some(150_000)), (json!("150k"), Some(150_000)), (json!("1M"), Some(1_000_000)),
            (json!(" 200000 "), Some(200_000)), (json!("lots"), None), (json!(null), None)] {
            assert_eq!(parse_window(&raw), tokens, "{raw}");
        }
    }

    /// The SDK-host side of the no-1M fallback: the options the turn is opened again with name the bare model, hold the
    /// window to 200K and send no `context-1m` beta, and a respawn from them keeps all three.
    #[test]
    fn the_no_1m_fallback_on_the_sdk_host_drops_the_suffix_the_beta_and_the_window() {
        use super::{host_options_without_1m, respawn_options};
        let mut options = json!({"model": "claude-opus-5-6[1m]", "sessionId": "s", "betas": ["context-1m-2025-08-07"],
            "env": {"PATH": "/bin", "ANTHROPIC_API_KEY": "k"}});
        host_options_without_1m(&mut options);
        assert_eq!(options["model"], "claude-opus-5-6");
        assert!(options.get("betas").is_none());
        assert_eq!(options["env"]["CLAUDE_CODE_DISABLE_1M_CONTEXT"], "1");
        assert_eq!(options["env"]["PATH"], "/bin", "the rest of the environment is kept");
        let env = [("ANTHROPIC_API_KEY".to_owned(), "k".to_owned())].into_iter().collect();
        let again = respawn_options(&options, env, &json!({}), true);
        assert_eq!((again["model"].as_str(), again.get("betas")), (Some("claude-opus-5-6"), None));
        assert_eq!(again["env"]["CLAUDE_CODE_DISABLE_1M_CONTEXT"], "1");
        assert_eq!(again["resume"], "s");
    }

    /// The `context-1m` beta of an SDK host CLI opened again follows its model's own name, as the first open's does.
    #[test]
    fn an_sdk_host_cli_opened_again_keeps_the_1m_beta_of_its_model() {
        use super::respawn_options;
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let key = || env(&[("ANTHROPIC_API_KEY", "k")]);
        let never_saved = respawn_options(&json!({"model": "claude-opus-5-6[1m]"}), key(), &json!({}), false);
        assert_eq!(never_saved["betas"], json!(["context-1m-2025-08-07"]));
        let own_pick_switch_off = respawn_options(&json!({"model": "claude-opus-5-6[1m]"}), key(), &json!({"context_1m": false}), false);
        assert_eq!(own_pick_switch_off["betas"], json!(["context-1m-2025-08-07"]));
        let chose_off = respawn_options(&json!({"model": "claude-opus-5-6"}), key(), &json!({"context_1m": false}), false);
        assert!(chose_off.get("betas").is_none());
        let no_key = respawn_options(&json!({"model": "claude-opus-5-6[1m]"}), env(&[]), &json!({}), false);
        assert!(no_key.get("betas").is_none(), "a subscription login sends no beta header");
    }

    #[test]
    fn a_cli_opened_again_on_the_sdk_host_keeps_its_chat_token() {
        use super::respawn_options;
        let opened = json!({"model": "claude-opus-5-6", "env": {"PPM_CHAT_TOKEN": "chat-token"}});
        let again = respawn_options(&opened, [("PATH".to_owned(), "/bin".to_owned())].into_iter().collect(), &json!({}), false);
        assert_eq!(again["env"]["PPM_CHAT_TOKEN"], "chat-token");
        let none = respawn_options(&json!({"model": "claude-opus-5-6"}), Default::default(), &json!({}), false);
        assert!(none["env"].get("PPM_CHAT_TOKEN").is_none());
    }

    #[test]
    fn a_cli_opened_again_on_the_sdk_host_keeps_its_window() {
        use super::respawn_options;
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let opened_on = json!({"model": "claude-opus-5-6[1m]", "sessionId": "s", "env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "1000000"}});
        let on = respawn_options(&opened_on, env(&[("PATH", "/bin")]), &json!({}), true);
        assert_eq!(on["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "1000000");
        assert_eq!(on["resume"], "s");
        let opened_off = json!({"model": "claude-opus-5-6", "env": {"CLAUDE_CODE_DISABLE_1M_CONTEXT": "1", "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "200000"}});
        let off = respawn_options(&opened_off, env(&[]), &json!({}), false);
        assert_eq!(off["env"]["CLAUDE_CODE_DISABLE_1M_CONTEXT"], "1");
        assert_eq!(off["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "200000");
    }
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

    /// Every chat's CLI starts with `ppm-sessions`, even with every switch off: it serves the tools that replace the `ppm`
    /// commands a chat's shell can no longer run (`ext_run`, `git_worktree`, `session_stop`...). TS attached it only for a
    /// manager, the Assistant, a session/vault/task tool or the org chart.
    #[test]
    fn a_default_chat_gets_the_sessions_server_for_the_cli_tools() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        let id = "c1";
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'demo','Chat','2026-12-02T00:00:00.000Z')", [id]).unwrap();
        assert!(sessions_on(&db, &json!({}), "demo", id, false, false), "the CLI tools attach ppm-sessions");
        let off = json!({"ppm_tools": {"session_status": false, "send_to_session": false, "create_session": false}});
        assert!(sessions_on(&db, &off, "demo", id, false, false));
    }

    /// ppm/140: with the vault tools on and no other session tool, an Antigravity chat still gets `ppm-sessions`.
    #[test]
    fn an_antigravity_chat_gets_the_sessions_server_for_the_vault_tools_alone() {
        let only = |name: &str| json!({"ppm_tools": {"session_status": false, "send_to_session": false, "create_session": false, name: true}});
        assert!(antigravity_sessions_on(&only("vault_read"), true, false, false, "demo", false));
        assert!(antigravity_sessions_on(&only("vault_list"), true, false, false, "demo", false));
        assert!(antigravity_sessions_on(&only("session_status"), true, false, false, "demo", false));
        assert!(!antigravity_sessions_on(&only("vault_read"), false, false, false, "demo", false), "no ppm tools, no server");
        // Every switch off still attaches it, for the tools that replace the `ppm` commands.
        assert!(antigravity_sessions_on(&json!({"ppm_tools": {"vault_list": false, "vault_read": false, "vault_propose": false, "session_status": false, "send_to_session": false, "create_session": false}}), true, false, false, "demo", false));
    }
}

#[cfg(test)]
mod print_tests {
    use super::*;
    use serde_json::json;

    fn digest(restricted: bool, prompt: &str, cfg: &Value) -> String {
        let args = ["--resume", "c1", "--model", "m", "--append-system-prompt", prompt];
        let facts = Facts { cwd: Path::new("/tmp/w"), env: &[], restricted, assistant_cfg: cfg, binding: &Value::Null, design: false,
            specs: None, config_dir: &None, init: &Value::Null };
        print(&args, &[], facts).digest(Some("k"))
    }

    /// TS restarts an open Assistant chat's CLI only when `startupPermissionsChanged` (`onAssistantSettingsSaved`): a
    /// save of its instructions, persona or MCP servers keeps the live CLI, which keeps the prompt it started with.
    #[test]
    fn an_assistant_cli_is_kept_across_settings_that_ts_does_not_restart_for() {
        let before = json!({"permission_mode": "ask", "act_on_own": false, "instructions": "Keep answers short.",
            "persona": {"name": "Mi"}, "mcp_servers": []});
        let after = json!({"permission_mode": "ask", "act_on_own": false, "instructions": "Slightly updated.",
            "persona": {"name": "Ti"}, "mcp_servers": [{"name": "x", "enabled": true}]});
        assert_eq!(digest(true, "# PPM Assistant\n\nKeep answers short.", &before), digest(true, "# PPM Assistant\n\nSlightly updated.", &after));
        // A startup switch still changes the process: Edit/Write and the mode section are fixed when it starts.
        let own = json!({"permission_mode": "ask", "act_on_own": true, "instructions": "Keep answers short."});
        assert_ne!(digest(true, "p", &before), digest(true, "p", &own));
        let full = json!({"permission_mode": "full", "act_on_own": true, "instructions": "Keep answers short."});
        assert_ne!(digest(true, "p", &own), digest(true, "p", &full));
        // Full includes acting on its own: dropping the switch under Full is the same process.
        let full_off = json!({"permission_mode": "full", "act_on_own": false});
        assert_eq!(digest(true, "p", &full), digest(true, "p", &full_off));
        // Any other chat's appended prompt is still part of what it was started with.
        assert_ne!(digest(false, "a", &Value::Null), digest(false, "b", &Value::Null));
    }
}

#[cfg(test)]
mod switchable_tests {
    use super::*;

    /// Only a chat whose mode its policy does not fix may be switched: the Assistant's and an extension-bound chat's CLI is
    /// started without the allowance to move into Bypass.
    #[test]
    fn a_policy_chat_is_never_switchable() {
        assert!(mode_switchable(false, false));
        assert!(!mode_switchable(true, false), "the PPM Assistant");
        assert!(!mode_switchable(false, true), "an extension tool policy");
        assert!(!mode_switchable(true, true));
    }
}
