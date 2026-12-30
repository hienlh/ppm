use super::*;
use crate::mcp_http::{bearer, err, message, text_result};
use axum::{
    extract::Request,
    response::{IntoResponse, Response},
};
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{Arc, Mutex},
};

/// Token → (project, session), and the tokens handed to an Antigravity chat: such a caller gets a deadline on its
/// cards and waits (`crate::collab::ANSWER_BY`). It no longer loses the vault tools (ppm/140 lifted ppm/88: PPM scrubs
/// agy's own store after every turn).
#[derive(Clone, Default)]
pub(crate) struct Tokens(Arc<Mutex<HashMap<String, (String, String)>>>, Arc<Mutex<HashSet<String>>>);

#[cfg(test)]
impl Tokens {
    pub(crate) fn insert_test(&self, token: &str, project: &str, session: &str) {
        self.0.lock().unwrap().insert(token.to_owned(), (project.to_owned(), session.to_owned()));
    }
    pub(crate) fn insert_antigravity_test(&self, token: &str, project: &str, session: &str) {
        self.insert_test(token, project, session);
        self.1.lock().unwrap().insert(token.to_owned());
    }
    pub(crate) fn contains_test(&self, token: &str) -> bool {
        self.0.lock().unwrap().contains_key(token)
    }
}

pub(crate) fn any_spec_enabled(ai: &Value) -> bool {
    let defs: Vec<Value> = serde_json::from_str(include_str!("mcp-tools.json")).unwrap();
    defs.iter()
        .filter_map(|d| d["name"].as_str())
        .any(|name| ai["ppm_tools"][name] != false)
}

/// Claude's own per-call timeout for `ppm-specs` (`SPEC_TOOLS_TIMEOUT_MS` in the TS PPM): `task_green`
/// can run the whole suite (20 minutes at most) after the task's own tests. Without it the CLI
/// falls back to 60 s and drops a long `task_green`/`task_red`/`suite_check` mid-run.
pub(crate) const SPEC_TOOLS_TIMEOUT_MS: u64 = 30 * 60_000;
/// `SESSION_COLLAB_TOOLS_TIMEOUT_MS` in the TS PPM: approval wait (60 min) + the longest
/// `waitTimeoutMinutes` (60) + 2 min margin.
pub(crate) const SESSION_COLLAB_TOOLS_TIMEOUT_MS: u64 = 60 * 60_000 + 60 * 60_000 + 2 * 60_000;
pub(crate) struct Access {
    tokens: Tokens,
    token: String,
    url: String,
    specs_on: bool,
    sessions_token: String,
    sessions_url: String,
    sessions_on: bool,
    sessions_store: Tokens,
    session: String,
    /// The id the chat had when this was made (PPM's own). `rekey_session` moves `session` to the provider's id, but cards and
    /// waits of the session tools are keyed by the chat's own id, so a drop clears both.
    origin: String,
    approvals:crate::collab::approvals::Approvals,
    waits:crate::collab::waits::Waits,
    vault_broker:Arc<crate::vault::broker::VaultUnlockBroker>,
    file: crate::mcp_handoff::McpConfigFile,
}
impl Access {
    pub(crate) fn new(s: &Server, project: &str, session: &str, sessions_on:bool) -> io::Result<Self> {
        Self::new_scoped(s, project, session, true, sessions_on)
    }
    pub(crate) fn new_scoped(s: &Server, project: &str, session: &str, specs_on: bool, sessions_on: bool) -> io::Result<Self> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let port = s.loopback_port();
        let url = format!("http://127.0.0.1:{port}/api/specs-mcp");
        let sessions_token = uuid::Uuid::new_v4().simple().to_string();
        let sessions_url = format!("http://127.0.0.1:{port}/api/sessions-mcp");
        let mut servers = serde_json::Map::new();
        if specs_on {
            servers.insert("ppm-specs".into(), json!({"type":"http","url":url,"headers":{"Authorization":format!("Bearer {token}")},"timeout":SPEC_TOOLS_TIMEOUT_MS}));
        }
        if sessions_on {
            servers.insert("ppm-sessions".into(), json!({"type":"http","url":sessions_url,"headers":{"Authorization":format!("Bearer {sessions_token}")},"timeout":SESSION_COLLAB_TOOLS_TIMEOUT_MS}));
        }
        let file = crate::mcp_handoff::McpConfigFile::new(&s.home, json!({"mcpServers": servers}))?;
        if specs_on {
            let mut store = s.spec_tokens.0.lock().unwrap();
            if store.len() >= 256 {
                return Err(io::Error::other("Too many active spec MCP sessions"));
            }
            store.insert(token.clone(), (project.into(), session.into()));
        }
        if sessions_on {
            s.sessions_tokens.0.lock().unwrap().insert(sessions_token.clone(), (project.into(), session.into()));
        }
        Ok(Self {
            session:session.into(),origin:session.into(),approvals:s.collab_approvals.clone(),waits:s.collab_waits.clone(),
            vault_broker:s.vault.broker.clone(),
            sessions_token, sessions_url, sessions_on, sessions_store:s.sessions_tokens.clone(),
            tokens: s.spec_tokens.clone(),
            token,
            url,
            specs_on,
            file,
        })
    }
    pub(crate) fn acp_descriptors(&self) -> Vec<Value> {
        let mut out = Vec::new();
        if self.sessions_on {
            out.push(json!({
                "type": "http",
                "name": "ppm-sessions",
                "url": self.sessions_url,
                "headers": [{"name": "Authorization", "value": format!("Bearer {}", self.sessions_token)}],
            }));
        }
        if self.specs_on {
            out.push(json!({
                "type": "http",
                "name": "ppm-specs",
                "url": self.url,
                "headers": [{"name": "Authorization", "value": format!("Bearer {}", self.token)}],
            }));
        }
        out
    }
    pub(crate) fn rekey_session(&mut self, new_session: &str) {
        self.session = new_session.to_owned();
        if self.specs_on {
            if let Some(entry) = self.tokens.0.lock().unwrap().get_mut(&self.token) {
                entry.1 = new_session.to_owned();
            }
        }
        if self.sessions_on {
            if let Some(entry) = self.sessions_store.0.lock().unwrap().get_mut(&self.sessions_token) {
                entry.1 = new_session.to_owned();
            }
        }
    }
    /// Marks this chat's session-tools token as an Antigravity caller's. Call it before handing the
    /// descriptors to agy.
    pub(crate) fn mark_antigravity(&self) {
        if self.sessions_on {
            self.sessions_store.1.lock().unwrap().insert(self.sessions_token.clone());
        }
    }
    pub(crate) fn has_specs(&self) -> bool {
        self.specs_on
    }
    pub(crate) fn has_sessions(&self) -> bool {
        self.sessions_on
    }
    pub(crate) fn configure_cursor_child(&self, cmd: &mut tokio::process::Command) {
        if self.specs_on {
            cmd.env("PPM_SPEC_URL", &self.url);
            cmd.env("PPM_SPEC_TOKEN", &self.token);
        }
    }
    /// The token travels as a header over the app-server's pipe (`mcp_handoff::codex_http_headers`), as in `sessions_config`.
    pub(crate) fn thread_config(&self) -> Value {
        let tools: Vec<Value> = serde_json::from_str(include_str!("mcp-tools.json")).unwrap();
        let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
        json!({"url":self.url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.token),"enabled_tools":names,
               "default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":1800})
    }
    pub(crate) fn sessions_config(&self) -> Value {
        let tools: Vec<Value> = serde_json::from_str(include_str!("../collab/tools.json")).unwrap();
        let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
        json!({"url":self.sessions_url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.sessions_token),"enabled_tools":names,"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":SESSION_COLLAB_TOOLS_TIMEOUT_MS.div_ceil(1000)})
    }
    pub(crate) fn path(&self) -> &str {
        self.file.path()
    }
    pub(crate) fn config_file(&self) -> &crate::mcp_handoff::McpConfigFile {
        &self.file
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.sessions_store.0.lock().unwrap().remove(&self.sessions_token);
        self.sessions_store.1.lock().unwrap().remove(&self.sessions_token);
        self.vault_broker.cancel_session(&self.session, "The call was cancelled before the user answered.");
        for id in [&self.origin, &self.session] {
            self.approvals.cancel(id);
            self.waits.settle(id,None,json!({"replied":false,"reason":"cancelled"}));
        }
        if self.origin != self.session {
            self.vault_broker.cancel_session(&self.origin, "The call was cancelled before the user answered.");
        }
        self.tokens.0.lock().unwrap().remove(&self.token);
    }
}

pub(crate) async fn handle(State(s): State<Server>, req: Request) -> Response {
    endpoint(s,req,false).await
}
pub(crate) async fn sessions(State(s): State<Server>, req: Request) -> Response {
    endpoint(s,req,true).await
}
async fn endpoint(s:Server, req:Request, sessions:bool)->Response {
    let token = match bearer(&req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let store=if sessions { &s.sessions_tokens } else { &s.spec_tokens };
    let binding = token.and_then(|t| store.0.lock().unwrap().get(t).cloned());
    let antigravity = sessions && token.is_some_and(|t| store.1.lock().unwrap().contains(t));
    // agy ends the call after 3 minutes: its cards and waits must answer before that (TS `answerBy`).
    let answer_by = antigravity.then(|| tokio::time::Instant::now() + crate::collab::AGY_ANSWER_WITHIN);
    let Some((project, session)) = binding else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"A chat session token is required"})),
        )
            .into_response();
    };
    let msg = match message(req).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = &msg["id"];
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap() {
        "initialize" => {
            json!({"protocolVersion":match params["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":if sessions {"ppm-sessions"}else{"ppm-specs"},"version":"1.0.0"}})
        }
        "ping" => json!({}),
        method @ ("tools/list" | "tools/call") => {
            let defs: Vec<Value> = serde_json::from_str(if sessions {include_str!("../collab/tools.json")} else {include_str!("mcp-tools.json")}).unwrap();
            let is_assistant = project == "__assistant__";
            let canonical_lookup = if is_assistant {
                s.chats.assistant_canonical(&session)
            } else {
                s.chats.canonical_of(&session)
            };
            let (proj_lookup, sess_lookup) = (project.clone(), session.clone());
            let gate = api::db(s.clone(), move |db| {
                SessionToolGate::load(db, &proj_lookup, &sess_lookup, &canonical_lookup, antigravity, sessions)
            })
            .await;
            let gate = match gate {
                Ok(gate) => gate,
                Err(failure) => {
                    return Json(err(id, -32603, &super::mcp_failure::report(method, &failure))).into_response();
                }
            };
            let (ai, is_manager, task_tools_off) = (&gate.ai, gate.is_manager, &gate.task_tools_off);
            let enabled = |name: &str| gate.enabled(name);
            if method == "tools/list" {
                json!({"tools":defs.iter().filter(|d|enabled(d["name"].as_str().unwrap())).collect::<Vec<_>>()})
            } else {
                let tool = params["name"].as_str().unwrap_or("undefined");
                if !defs.iter().any(|d| d["name"] == tool) {
                    return Json(err(
                        id,
                        -32602,
                        &format!(
                            "Unknown tool: {}",
                            tool.chars().take(60).collect::<String>()
                        ),
                    ))
                    .into_response();
                }
                if !enabled(tool) {
                    if sessions && (tool == "report_to_assistant" || ((tool == "report_withdraw" || tool == "report_reply" || tool == crate::assistant::report_update::REPORT_UPDATE_TOOL) && (!is_manager || is_assistant))) {
                        text_result(crate::assistant::report_tools::NOT_A_MANAGER, true)
                    } else if sessions && (tool == crate::ai_messages::message_assistant::TOOL || tool == crate::collab::message_manager::TOOL) {
                        text_result(
                            if !is_manager || is_assistant {
                                crate::assistant::report_tools::NOT_A_MANAGER
                            } else if tool == crate::collab::message_manager::TOOL && gate.ai_messages_on {
                                crate::ai_messages::guard::NOT_BETWEEN_MANAGERS
                            } else {
                                crate::ai_messages::guard::OFF_REFUSAL
                            },
                            true,
                        )
                    } else if sessions && tool == crate::assistant::open_for_user::OPEN_FOR_USER_TOOL && crate::collab::enabled(&ai, tool) {
                        text_result(crate::assistant::open_for_user::NOT_A_MANAGER, true)
                    } else if sessions && crate::collab::org_tools::is_org_tool(tool) {
                        text_result(crate::collab::org_tools::ORG_OFF_MESSAGE, true)
                    } else if sessions && super::manager_actions::is_tool(tool) {
                        text_result(super::manager_actions::NOT_THE_MANAGER, true)
                    } else if sessions && crate::overnight::tools::is_tool(tool) {
                        text_result("Only this project's manager chat plans its nights.", true)
                    } else if sessions && crate::tasks::mcp_tools::is_task_tool(tool) {
                        text_result(
                            task_tools_off
                                .get(tool)
                                .map(String::as_str)
                                .unwrap_or("This task tool is not available in this chat."),
                            true,
                        )
                    } else if sessions && tool == crate::collab::set_mode::SESSION_SET_MODE_TOOL {
                        text_result(&crate::collab::set_mode::off_message(&ai, is_assistant, is_manager), true)
                    } else if sessions && tool == crate::collab::set_model::SESSION_SET_MODEL_TOOL {
                        text_result(&crate::collab::set_model::off_message(&ai, is_assistant, is_manager), true)
                    } else if sessions && crate::work_notes::tools::is_tool(tool) {
                        text_result("Work notes are not available in this chat: they are off for this project, and the Assistant only reads them.", true)
                    } else if sessions && crate::collab::cli_tools::is_tool(tool) {
                        text_result(crate::collab::cli_tools::ASSISTANT_STOPS_WITH_ITS_OWN, true)
                    } else {
                        text_result(&format!("The user turned off {tool} in PPM's settings (Settings → Tools), so it did nothing."),true)
                    }
                } else {
                    let args=params["arguments"].clone();
                    let result=if sessions { crate::collab::ANSWER_BY.scope(answer_by, async {
                        if crate::vault::tools::is_vault_tool(tool) {
                            crate::vault::tools::call(s,project,session,tool,args).await
                        } else if let Some(leaked) = s.vault.scrubber.find_in(&args, None) {
                            Ok(text_result(
                                &format!("Refused: this contains the value of the vault item \"{leaked}\". Vault values never go to another chat, a report or a schedule; refer to the item by name instead."),
                                true,
                            ))
                        } else if crate::collab::schedules::is_tool(tool) {
                            crate::collab::schedules::call(s, session, tool, args).await
                        } else if tool == "report_to_assistant" {
                            crate::ai_messages::blocked::report_to_assistant(s, session, args).await
                        } else if tool == crate::ai_messages::message_assistant::TOOL {
                            crate::ai_messages::message_assistant::call(s, session, args).await
                        } else if tool == crate::collab::message_manager::TOOL {
                            crate::collab::message_manager::call(s, session, args).await
                        } else if tool == "report_reply" {
                            crate::assistant::report_reply::call(s, session, args).await
                        } else if tool == "report_withdraw" {
                            crate::assistant::report_tools::call_withdraw(s, session, args).await
                        } else if tool == crate::assistant::report_update::REPORT_UPDATE_TOOL {
                            crate::assistant::report_update::call_update(s, session, args).await
                        } else if tool == crate::assistant::open_for_user::OPEN_FOR_USER_TOOL {
                            crate::assistant::open_for_user::call(s, project, session, args).await
                        } else if crate::collab::org_tools::is_org_tool(tool) {
                            crate::collab::org_tools::call(s, project, session, tool, args).await
                        } else if super::manager_actions::is_tool(tool) {
                            super::manager_actions::call(s, project, session, tool, args).await
                        } else if crate::overnight::tools::is_tool(tool) {
                            crate::overnight::tools::call(s, project, session, args).await
                        } else if crate::tasks::mcp_tools::is_task_tool(tool) {
                            crate::tasks::mcp_tools::call(s, project, session, tool, args).await
                        } else if crate::work_notes::tools::is_tool(tool) {
                            crate::work_notes::tools::call(s, project, session, tool, args).await
                        } else if tool == crate::memory_guard::config::MEMORY_WAIT_TOOL {
                            crate::memory_guard::waits::call_memory_wait_tool(s, project, session, args).await
                        } else if tool == crate::collab::set_mode::SESSION_SET_MODE_TOOL {
                            crate::collab::set_mode::call(s, project, session, args).await
                        } else if tool == crate::collab::set_model::SESSION_SET_MODEL_TOOL {
                            crate::collab::set_model::call(s, project, session, args).await
                        } else if crate::papers::tools::SESSION_TOOLS.contains(&tool) {
                            Ok(match crate::papers::tools::call_session(&s, &session, tool, &args).await {
                                Ok(v) => text_result(&serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                                Err(e) => text_result(&e, true),
                            })
                        } else if crate::collab::cli_tools::is_tool(tool) {
                            crate::collab::cli_tools::call(s, project, session, tool, args).await
                        } else {
                            crate::collab::call(s,project,session,tool,args).await
                        }
                    }).await } else {call(s,project,session,tool,args).await};
                    match result {
                        Ok(v) => v,
                        Err(Failure(status, reason)) if status.is_client_error() => {
                            text_result(&reason, true)
                        }
                        Err(failure) => text_result(&super::mcp_failure::report(tool, &failure), true),
                    }
                }
            }
        }
        _ => return Json(err(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
/// Which tools `/api/sessions-mcp` (or, with `sessions` false, `/api/specs-mcp`) lists and lets a caller run: one
/// decision shared by the endpoint and the "PPM features" entry (`chat::feature_hints`), so the entry can never name a
/// tool the endpoint would hide.
pub(crate) struct SessionToolGate {
    pub(crate) ai: Value,
    pub(crate) is_manager: bool,
    pub(crate) task_tools_off: HashMap<&'static str, String>,
    bound: bool,
    is_assistant: bool,
    sessions: bool,
    org: (bool, bool, bool),
    /// The user's AI-message level (`ai_messages::guard`): managers may write to the Assistant, and to each other.
    ai_messages_on: bool,
    ai_messages_between_managers: bool,
    /// Work notes are on: for this project, or for any project when the caller is the Assistant.
    notes_on: bool,
}

impl SessionToolGate {
    /// `canonical`: the session's canonical id (`chats.canonical_of`, or `assistant_canonical` for the Assistant).
    pub(crate) fn load(
        db: &rusqlite::Connection,
        project: &str,
        session: &str,
        canonical: &str,
        antigravity: bool,
        sessions: bool,
    ) -> Result<Self, Failure> {
        let is_assistant = project == "__assistant__";
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .optional()?;
        let bound = crate::tasks::mcp_create::is_extension_bound_for(db, session, canonical)?;
        let is_manager = crate::assistant::report_tools::is_reporting_manager(db, session)?;
        let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        if !ai.is_object() {
            return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "Invalid ai settings".into()));
        }
        let task_tools_off = if sessions {
            crate::tasks::mcp_tools::off_reasons(db, &ai, project, session, canonical, is_assistant)?
        } else {
            HashMap::new()
        };
        let org = if sessions {
            use crate::collab::org_tools::{tool_on_for, ORG_MEMBER_ADD_TOOL, ORG_MEMBER_UPDATE_TOOL, ORG_RULES_PROPOSE_TOOL};
            let org_sid = crate::org::members::canonical(db, canonical)?;
            (
                tool_on_for(db, ORG_MEMBER_UPDATE_TOOL, &org_sid, is_assistant)?,
                tool_on_for(db, ORG_RULES_PROPOSE_TOOL, &org_sid, is_assistant)?,
                tool_on_for(db, ORG_MEMBER_ADD_TOOL, &org_sid, is_assistant)?,
            )
        } else {
            (false, false, false)
        };
        let level = if sessions { crate::ai_messages::guard::settings(db).0 } else { crate::ai_messages::guard::Level::Off };
        let ai_messages_on = level >= crate::ai_messages::guard::Level::Assistant;
        let ai_messages_between_managers = level >= crate::ai_messages::guard::Level::Managers;
        let notes_on = sessions && if is_assistant { crate::work_notes::on_anywhere(db)? } else { crate::work_notes::on_for(db, project)? };
        // An Antigravity chat is offered the same tools since ppm/140, the vault's included; the flag is kept for the callers.
        let _ = antigravity;
        Ok(Self { ai, is_manager, task_tools_off, bound, is_assistant, sessions, org, ai_messages_on, ai_messages_between_managers, notes_on })
    }

    /// Whether `name` is listed and may run.
    pub(crate) fn enabled(&self, name: &str) -> bool {
        let (ai, is_manager, is_assistant) = (&self.ai, self.is_manager, self.is_assistant);
        if !self.sessions {
            return ai["ppm_tools"][name] != false;
        }
        if name == crate::collab::org_tools::ORG_MEMBER_UPDATE_TOOL {
            self.org.0
        } else if name == crate::collab::org_tools::ORG_RULES_PROPOSE_TOOL {
            self.org.1
        } else if name == crate::collab::org_tools::ORG_MEMBER_ADD_TOOL {
            self.org.2
        } else if name == "report_to_assistant" {
            is_manager && !is_assistant
        } else if name == crate::ai_messages::message_assistant::TOOL {
            is_manager && !is_assistant && self.ai_messages_on
        } else if name == crate::collab::message_manager::TOOL {
            is_manager && !is_assistant && self.ai_messages_between_managers
        } else if name == "report_reply" {
            is_manager && !is_assistant
        } else if name == "report_withdraw" {
            is_manager && !is_assistant && crate::assistant::report_tools::withdraw_on(ai)
        } else if name == crate::assistant::report_update::REPORT_UPDATE_TOOL {
            is_manager && !is_assistant && crate::assistant::settings_entries::ppm_tool_on(ai, name)
        } else if name == crate::assistant::open_for_user::OPEN_FOR_USER_TOOL {
            // A project's manager chat only, while the user has it on: the Assistant has `ui_open_tab`.
            is_manager && !is_assistant && crate::collab::enabled(ai, name)
        } else if super::manager_actions::is_tool(name) || crate::overnight::tools::is_tool(name) {
            is_manager && !is_assistant
        } else if crate::tasks::mcp_tools::is_task_tool(name) {
            !self.task_tools_off.contains_key(name)
        } else if crate::collab::schedules::is_tool(name) {
            !is_assistant && crate::collab::enabled(ai, name)
        } else if crate::vault::tools::is_vault_tool(name) {
            crate::vault::tools::tool_enabled(ai, name, is_assistant, self.bound)
        } else if crate::work_notes::tools::is_tool(name) {
            self.notes_on && !(is_assistant && name == crate::work_notes::tools::ADD_TOOL) && ai["ppm_tools"][name] != false
        } else if name == crate::memory_guard::config::MEMORY_WAIT_TOOL {
            crate::memory_guard::config::memory_wait_tool_on(ai)
        } else if name == crate::collab::set_mode::SESSION_SET_MODE_TOOL {
            crate::collab::set_mode::tool_on(ai, is_assistant, is_manager)
        } else if name == crate::collab::set_model::SESSION_SET_MODEL_TOOL {
            crate::collab::set_model::tool_on(ai, is_assistant, is_manager)
        } else if crate::papers::tools::SESSION_TOOLS.contains(&name) {
            // A paper does nothing until the user signs one, so these are on unless the user turned them off. The
            // Assistant has `paper_use` on its own server.
            !is_assistant && ai["ppm_tools"][name] != false
        } else if crate::collab::cli_tools::is_tool(name) {
            // The commands these replace were never switchable; the Assistant keeps its own stop and delete.
            crate::collab::cli_tools::tool_on(name, is_assistant)
        } else {
            crate::collab::enabled(ai, name)
        }
    }

    /// The names `tools/list` returns on `/api/sessions-mcp`.
    pub(crate) fn listed_session_tools(&self) -> Vec<String> {
        session_tool_names().into_iter().filter(|n| self.enabled(n)).collect()
    }
}

/// Every tool `/api/sessions-mcp` defines, in its order.
pub(crate) fn session_tool_names() -> Vec<String> {
    let defs: Vec<Value> = serde_json::from_str(include_str!("../collab/tools.json")).unwrap();
    defs.iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect()
}

async fn call(
    s: Server,
    project: String,
    session: String,
    tool: &str,
    args: Value,
) -> Result<Value, Failure> {
    let create = tool == "spec_create";
    let submit = tool == "spec_submit";
    let open_design = tool == "spec_open_design";
    let start = tool == "task_start";
    let finish = tool == "task_done";
    let suite=tool=="suite_check";
    let test=match tool {"task_red"=>Some("red"),"task_green"=>Some("green"),_=>None};
    let schedule=tool=="spec_run_sessions";
    let runner=s.clone();
    let data=api::db(s.clone(),move|db|{
        let path=api::project_path(db,&project)?;
        let session=db.query_row("SELECT c.thread_id FROM codex_sessions c JOIN chat_sessions s ON s.id=c.id WHERE c.id=? AND s.project=? AND c.thread_id IS NOT NULL",rusqlite::params![session,project],|r|r.get::<_,String>(0)).optional()?.unwrap_or(session);
        let bound:Option<(String,Option<String>)>=db.query_row("SELECT slug,task_id FROM spec_session_bindings WHERE project=?1 AND session_id IN (?2,(SELECT id FROM codex_sessions WHERE thread_id=?2))",rusqlite::params![project,session],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if create{
            if let Some((slug,_))=bound{return Ok(text_result(&format!("This chat already works on spec \"{slug}\"; finish it, or ask the user to start a new chat for another."),true));}
            let title:String=field(&args,"title").chars().take(120).collect();
            if title.is_empty(){return Ok(text_result("A spec needs a title.",true));}
            let body=json!({"sessionId":session,"kind":args["kind"],"workflow":args["workflow"],"checks":args["checks"]});
            let v=create_in_project(db,&s,&project,&path,&body,&title)?;
            let first=&v["phases"][v["order"][0].as_str().unwrap()]["file"];
            Ok(text_result(&format!("Spec \"{title}\" started in {}/ ({}, checks: {}). Next: write {} — the template is already there.",v["folder"].as_str().unwrap(),v["kind"].as_str().unwrap(),v["checks"].as_str().unwrap(),first.as_str().unwrap()),false))
        }else if let Some((slug,task))=bound{
            if open_design {
                if task.is_some(){return Ok(text_result("A task chat does not open the drawing; the spec's own chat does.",true));}
                let state_lock=super::lock_state();
                let mut input=read::load(&s,&project,&path,&slug)?;
                let view=tokio::runtime::Handle::current().block_on(read::view(input.clone()))?;
                if view["needsDrawing"]!=true{return Ok(text_result("The requirements do not say \"UI: yes\", so this spec has no drawing.",true));}
                let existing=args.get("design");
                let drawing=if let Some(value)=existing {
                    let Some(design)=value.as_str() else{return Ok(text_result("design must be the slug of a design in this project.",true))};
                    if crate::design_comments::resolve_design_dir(&s,&path,design).and_then(|dir|crate::design_crud::store::get(&dir,design)).is_err(){
                        return Ok(text_result(&format!("There is no design \"{design}\" in this project (designs/<slug>/)."),true));
                    }
                    design.to_owned()
                }else if let Some(design)=view["designSlug"].as_str(){design.to_owned()}else{
                    let body=json!({"title":format!("{} — screens",view["title"].as_str().unwrap_or_default()),"kind":"page"});
                    let design=crate::design_crud::store::create(&s,&path,body.as_object().unwrap()).map_err(|e|internal(e.message))?;
                    design["slug"].as_str().ok_or_else(||internal("Missing design slug"))?.to_owned()
                };
                if view["designSlug"]!=drawing {
                    input["state"]["designSlug"]=json!(drawing);
                    input["state"]["updatedAt"]=json!(format!("{:.3}",jiff::Timestamp::now()));
                    tasks::persist(&s,&path,&slug,&input["state"])?;
                    let _=s.events.send(json!({"type":"spec:changed","projectName":project,"slug":slug}).to_string());
                }
                drop(state_lock);
                let _=s.events.send(json!({"type":"spec:open-design","projectName":project,"slug":slug,"designSlug":drawing}).to_string());
                // ppm-rs improvement (docs/deviations.md): with a manager chat that manages specs, the
                // drawing goes to it like a document; an existing drawing is ready at once.
                if super::manager_hold::approving_manager_for_path(db,&path).is_some() {
                    if existing.is_some() {
                        if let Ok(Ok(_))=super::submit::submit_drawing(&s,&project,&path,&slug) {
                            return Ok(text_result(&format!("The spec's drawing is now the existing design designs/{drawing}/, open in PPM. Do not redraw it: PPM sent it for approval to the project's manager chat (or the user), and design.md waits for that."),false));
                        }
                    }
                    return Ok(text_result(&if existing.is_some(){format!("The spec's drawing is now the existing design designs/{drawing}/, open in PPM. Do not redraw it; submit it with spec_submit {{\"phase\":\"drawing\"}} when it has its screens: the project's manager chat or the user approves it, and design.md waits for that.")}else{format!("The drawing is designs/{drawing}/ and is open in PPM for the user. Draw the screens in designs/{drawing}/index.html as one self-contained page (no network requests). When it is ready, submit it with spec_submit {{\"phase\":\"drawing\"}}: the project's manager chat or the user approves it, and design.md waits for that.")},false));
                }
                return Ok(text_result(&if existing.is_some(){format!("The spec's drawing is now the existing design designs/{drawing}/, open in PPM for the user. Do not redraw it; tell the user to approve the drawing in the Spec pane, and design.md waits for that.")}else{format!("The drawing is designs/{drawing}/ and is open in PPM for the user. Draw the screens in designs/{drawing}/index.html as one self-contained page (no network requests). When it is ready, tell the user: they approve the drawing in the Spec pane, and design.md waits for that.")},false));
            }
            if schedule {
                if task.is_some(){return Ok(text_result("A task chat does not start a run; the spec's own chat does.",true));}
                // Each task chat runs on this chat's provider, as the Run all of the old pane did (TS spec-mcp-endpoint.ts:145).
                let Some(provider)=crate::basic::sessions::chat_provider(db,&session) else {return Ok(text_result("PPM cannot tell which provider this chat runs on.",true));};
                return Ok(json!({"runProject":project,"slug":slug,"provider":provider}));
            }
            if suite {return Ok(json!({"suiteProject":project,"slug":slug}));}
            if start || finish || test.is_some() {
                let requested=field(&args,"task");
                let id=if requested.is_empty(){task.as_deref().unwrap_or("")}else{requested};
                if id.is_empty(){return Ok(text_result(r#"Name the task: {"task": "<number>"}."#,true));}
                if let Some(own)=task.as_deref() {
                    if own!=id {return Ok(text_result(&format!("This chat runs task {own} only; task {id} belongs to another chat."),true));}
                    if start {
                    let input=read::load(&s,&project,&path,&slug)?;
                    let view=tokio::runtime::Handle::current().block_on(read::view(input))?;
                    if let Some(t)=view["tasks"].as_array().and_then(|rows|rows.iter().find(|t|t["id"]==id)) {
                        if matches!(t["status"].as_str(),Some("running"|"red")) {
                            return Ok(text_result(&format!("Task {id} is already started for this chat; next: {}.",t["next"].as_str().unwrap()),false));
                        }
                    }
                }
                    }
                if let Some(kind)=test {return Ok(json!({"testProject":project,"slug":slug,"id":id,"kind":kind}));}
                if finish {
                    let result=tasks::finish_in_project(db,&s,&project,&slug,id,field(&args,"summary"))?;
                    return Ok(text_result(result["message"].as_str().unwrap(),false));
                }
                let result=tasks::start_in_project(db,&s,&project,&slug,id,&session)?;
                let mut message=result["message"].as_str().unwrap().to_owned();
                if let Some(news)=crate::work_notes::announcements(db,&project,&slug)? { message=format!("{message}\n\n{news}"); }
                return Ok(text_result(&message,false));
            }
            if submit {
                if task.is_some() { return Ok(text_result("A task chat does not submit documents; the spec's own chat does.",true)); }
                let phase=field(&args,"phase");
                if phase=="drawing" {
                    return Ok(match super::submit::submit_drawing(&s,&project,&path,&slug)? {Ok(m)=>text_result(&m,false),Err(m)=>text_result(&m,true)});
                }
                if !matches!(phase,"requirements"|"design"|"tasks") {return Ok(text_result(r#"phase must be "requirements", "design", "tasks" or "drawing"."#,true));}
                let result=super::submit::apply(db,&s,&project,&slug,phase,false)?;
                let message=result["message"].as_str().unwrap();
                return Ok(if message==format!("{phase} approved.") {
                    text_result(&format!("{phase} approved (Quick spec). Continue with the next document."),false)
                } else {text_result(message,false)});
            }
            let mut input=read::load(&s,&project,&path,&slug)?;
            input["format"]=json!("status");
            Ok(input)
        }else{Ok(text_result("This chat is not in Spec mode. Start a spec with spec_create when the user asks for one.",true))}
    }).await?;
    if let Some(name)=data["runProject"].as_str() {
        let result=scheduler::start(runner,name.into(),data["slug"].as_str().unwrap().into(),data["provider"].as_str().unwrap().into(),String::new()).await?;
        return Ok(text_result(&format!("{} PPM opens a chat per task and finishes them wave by wave; the Spec pane shows each one. Wait for the run instead of working on the tasks here.",result["message"].as_str().unwrap()),false));
    }
    if let Some(name)=data["testProject"].as_str(){
        let value=testing::task_check(runner,name.into(),data["slug"].as_str().unwrap().into(),data["id"].as_str().unwrap().into(),data["kind"].as_str().unwrap().into()).await?;
        return Ok(text_result(value["message"].as_str().unwrap(),false));
    }
    if let Some(name)=data["suiteProject"].as_str() {
        let result=testing::suite(runner,name.into(),data["slug"].as_str().unwrap().into()).await?;
        return Ok(text_result(result["message"].as_str().unwrap(),result["ok"]!=true));
    }
    if data["format"] == "status" {
        let text = read::view(data).await?;
        Ok(text_result(
            text.as_str()
                .ok_or_else(|| internal("Invalid spec status"))?,
            false,
        ))
    } else {
        Ok(data)
    }
}

#[cfg(test)]
mod codex_timeout_tests {
    use super::*;

    // Codex: `Math.ceil(SESSION_COLLAB_TOOLS_TIMEOUT_MS / 1000)` (codex-thread-params.ts:260), not 1800: a
    // `send_to_session { wait: true }` holds the call for up to an hour after its card.
    #[test]
    fn codex_sessions_server_names_the_ts_tool_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let access = Access::new_scoped(&s, "p", "sess", false, true).unwrap();
        assert_eq!(access.sessions_config()["tool_timeout_sec"], json!(7320));
    }
}

#[cfg(test)]
mod antigravity_vault_tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        routing::post,
        Router,
    };
    use tower::ServiceExt;

    async fn post_mcp(app: &Router, token: &str, body: Value) -> Value {
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/sessions-mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn tool_names(list: &Value) -> Vec<String> {
        list["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{list}"))
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// ppm/140 (lifts ppm/88): PPM now scrubs agy's own store after every turn (ppm/92, 129, 139), so an Antigravity
    /// chat is offered the vault tools and a call reaches the vault like a Claude chat's. The token's agy mark stays:
    /// it carries the 165 s deadline.
    #[tokio::test]
    async fn an_antigravity_chat_gets_the_vault_tools() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            let path = s.home.join("alpha").to_string_lossy().into_owned();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?,0)", [path]).unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [r#"{"ppm_tools":{"vault_list":true,"vault_read":true,"vault_propose":true,"send_to_session":true}}"#],
            )
            .unwrap();
        }
        s.sessions_tokens.insert_test("tok-claude", "alpha", "claude-1");
        s.sessions_tokens.insert_antigravity_test("tok-agy", "alpha", "agy-1");
        let app = Router::new().route("/api/sessions-mcp", post(sessions)).with_state(s.clone());
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});

        let claude = tool_names(&post_mcp(&app, "tok-claude", list.clone()).await);
        let agy = tool_names(&post_mcp(&app, "tok-agy", list).await);
        for tool in ["vault_list", "vault_read", "vault_propose"] {
            assert!(claude.iter().any(|n| n == tool), "claude lacks {tool}: {claude:?}");
            assert!(agy.iter().any(|n| n == tool), "agy lacks {tool}: {agy:?}");
        }
        assert!(agy.iter().any(|n| n == "send_to_session"), "agy keeps its session tools: {agy:?}");

        // A call is served by the vault, not refused for the provider.
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"vault_list","arguments":{}}});
        let answered = post_mcp(&app, "tok-agy", call).await;
        let text = answered["result"]["content"][0]["text"].as_str().unwrap_or_default();
        assert!(!text.contains("Antigravity"), "{answered}");
        assert!(!text.contains("turned off"), "{answered}");
    }

    /// The tools that replace the `ppm` commands a chat's shell can no longer run are listed with every switch off; the
    /// Assistant gets them but stop and delete, and a call of those is answered with its own chat tools' names.
    #[tokio::test]
    async fn every_chat_lists_the_cli_tools_and_the_assistant_keeps_its_own_stop_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            let path = s.home.join("alpha").to_string_lossy().into_owned();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?,0)", [path]).unwrap();
        }
        s.sessions_tokens.insert_test("tok-chat", "alpha", "chat-1");
        s.sessions_tokens.insert_test("tok-asst", "__assistant__", "asst-1");
        let app = Router::new().route("/api/sessions-mcp", post(sessions)).with_state(s.clone());
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
        let chat = tool_names(&post_mcp(&app, "tok-chat", list.clone()).await);
        let assistant = tool_names(&post_mcp(&app, "tok-asst", list).await);
        for tool in crate::collab::cli_tools::TOOLS {
            assert!(chat.iter().any(|n| n == tool), "a default chat lacks {tool}: {chat:?}");
            let stop_or_delete = matches!(tool, "session_stop" | "session_delete");
            assert_eq!(assistant.iter().any(|n| n == tool), !stop_or_delete, "{tool}: {assistant:?}");
        }
        let stop = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"session_stop","arguments":{"session_id":"chat-1"}}});
        let refused = post_mcp(&app, "tok-asst", stop).await;
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert!(refused["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("chat_stop"), "{refused}");
    }

    /// ppm/186 (Codex round 2): `rekey_session` moves an Access from the chat's own id to the provider's, but the session
    /// tools key a card and a wait by the chat's own id. Dropping the Access must still end both, or a call still waiting
    /// is left behind and the same pair cannot wait again.
    #[tokio::test]
    async fn dropping_a_rekeyed_access_ends_the_cards_and_waits_of_the_chats_own_id() {
        let (own, acp) = ("ppm-id-1", "acp-id-1");
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let mut access = Access::new_scoped(&s, "alpha", own, false, true).unwrap();
        access.rekey_session(acp);
        // The chat is open, so its card can be shown.
        let _open = s.chats.insert_test_handle(&s, "alpha", dir.path().to_path_buf(), own, "idle");
        let s2 = s.clone();
        let card = tokio::spawn(async move {
            crate::collab::approvals::request(&s2, "alpha", own, json!({"kind": "pair_limit", "target": "elsewhere"}), false).await
        });
        for _ in 0..500 {
            if s.collab_approvals.pending_id_for(own).is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(s.collab_approvals.pending_id_for(own).is_some(), "the card waits under the chat's own id");
        let wait = s.collab_waits.start(own, "target-chat", "hi").unwrap();
        assert!(s.collab_waits.start(own, "target-chat", "again").is_err(), "one wait per pair");

        drop(access);

        assert!(s.collab_approvals.pending_id_for(own).is_none(), "no card is left pending");
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), wait.outcome(std::time::Duration::from_secs(60))).await.expect("the wait ended at once");
        assert_eq!(outcome["reason"], "cancelled", "{outcome}");
        let card = tokio::time::timeout(std::time::Duration::from_secs(5), card).await.expect("the card call ended").unwrap();
        assert!(matches!(card, crate::collab::approvals::Outcome::Refused { .. }));
        assert!(s.collab_waits.start(own, "target-chat", "again").is_ok(), "the pair can wait again");
    }

    /// ppm/186: the token of a real Antigravity chat names its ACP id, a different id from the one PPM stores the chat
    /// under. The session tools must still know the chat: its relations, and a send to a chat of its project.
    #[tokio::test]
    async fn an_antigravity_token_with_its_acp_id_reaches_the_session_tools() {
        let (agy, acp, child) = ("aaaaaaaa-0000-4000-8000-000000000001", "acpacpac-0000-4000-8000-0000000000a1", "bbbbbbbb-0000-4000-8000-000000000002");
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let alpha = s.home.join("alpha");
        std::fs::create_dir_all(&alpha).unwrap();
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?,0)", [alpha.to_string_lossy()]).unwrap();
            for id in [agy, child] {
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'alpha','Chat','2026-12-16T00:00:00.000Z')", [id]).unwrap();
            }
            db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?2)", [agy, acp]).unwrap();
            db.execute("INSERT INTO chat_spawns(child,parent) VALUES(?1,?2)", [child, agy]).unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [r#"{"ppm_tools":{"send_to_session":true,"session_status":true}}"#],
            )
            .unwrap();
        }
        let (mut commands, _state) = s.chats.insert_test_handle(&s, "alpha", alpha.clone(), child, "idle");
        s.sessions_tokens.insert_antigravity_test("tok-agy", "alpha", acp);
        let app = Router::new().route("/api/sessions-mcp", post(sessions)).with_state(s.clone());
        let call = |id: u64, name: &str, arguments: Value| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let text = |answer: &Value| -> Value {
            assert_ne!(answer["result"]["isError"], true, "{answer}");
            serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{answer}"))).unwrap()
        };

        let status = text(&post_mcp(&app, "tok-agy", call(1, "session_status", json!({}))).await);
        assert_eq!(status["sessions"][0]["sessionId"], child, "{status}");
        let sent = text(&post_mcp(&app, "tok-agy", call(2, "send_to_session", json!({"session_id": child, "message": "hello"}))).await);
        assert_eq!(sent["delivered"], "started", "{sent}");
        assert!(commands.try_recv().is_ok(), "the message reached the chat");
        // The chat's own project is the token's; a name that is nobody's is still refused, and says so.
        let nobody = post_mcp(&app, "tok-agy", call(3, "send_to_session", json!({"session_id": "zzzzzzzz-0000-4000-8000-00000000ffff", "message": "hello"}))).await;
        assert_eq!(nobody["result"]["isError"], true, "{nobody}");
    }

    #[test]
    fn the_antigravity_mark_ends_with_the_chats_access() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let access = Access::new_scoped(&s, "p", "sess", false, true).unwrap();
        access.mark_antigravity();
        assert!(s.sessions_tokens.1.lock().unwrap().contains(&access.sessions_token));
        drop(access);
        assert!(s.sessions_tokens.1.lock().unwrap().is_empty());
    }
}

/// A tool call that fails inside PPM answers with a readable error result and a log line, never a bare "Internal error".
#[cfg(test)]
mod failure_text_tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        routing::post,
        Router,
    };
    use tower::ServiceExt;

    const CARD: &str = "12345678-1234-1234-1234-123456789012";

    /// A manager chat `manager` of project `/one` that has a card answered and one reply request on it.
    fn rig() -> (tempfile::TempDir, Router, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES('/one','/one','manager','claude','user',1)", []).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,project_key,session_id,created_at,updated_at) VALUES(?,'needs_decision','Review','','{}','answered','/one','manager',0,0)", [CARD]).unwrap();
        crate::assistant::card_reply_requests::create(&db, CARD, "reply", "manager", &json!({}), "Revise", 0).unwrap();
        s.sessions_tokens.insert_test("tok", "one", "manager");
        let app = Router::new().route("/api/sessions-mcp", post(sessions)).with_state(s);
        (dir, app, db)
    }

    async fn report_reply(app: &Router, card: &str, body: &str) -> Value {
        let args = json!({"card":card,"reply_id":"reply","body":body,"outcome":"result"});
        let call = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"report_reply","arguments":args}});
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/api/sessions-mcp")
            .header("authorization", "Bearer tok")
            .header("content-type", "application/json")
            .body(Body::from(call.to_string()))
            .unwrap();
        let bytes = to_bytes(app.clone().oneshot(req).await.unwrap().into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn text(reply: &Value) -> &str {
        reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no result text: {reply}"))
    }

    #[tokio::test]
    async fn a_reply_that_was_already_answered_is_not_an_error() {
        let (_dir, app, _db) = rig();
        let first = report_reply(&app, &CARD[..8], "Done").await;
        assert_ne!(first["result"]["isError"], true, "{first}");
        let again = report_reply(&app, &CARD[..8], "Done").await;
        assert_ne!(again["result"]["isError"], true, "{again}");
        assert!(text(&again).contains("\"changed\":false"), "{again}");
    }

    #[tokio::test]
    async fn a_card_that_was_replaced_says_so() {
        let (_dir, app, db) = rig();
        db.execute("DELETE FROM assistant_cards WHERE id=?", [CARD]).unwrap();
        let reply = report_reply(&app, &CARD[..8], "Done").await;
        assert!(reply["error"].is_null(), "{reply}");
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert_eq!(text(&reply), "No unique matching card");
    }

    #[tokio::test]
    async fn a_database_failure_names_the_tool_and_a_busy_one_says_to_retry() {
        let (_dir, app, db) = rig();
        let fail_with = |message: &str| {
            db.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS fake_failure;
                 CREATE TRIGGER fake_failure BEFORE UPDATE ON assistant_card_replies BEGIN SELECT RAISE(ABORT, '{message}'); END;"
            ))
            .unwrap();
        };
        fail_with("disk I/O error");
        let broken = report_reply(&app, &CARD[..8], "Done").await;
        assert!(broken["error"].is_null(), "no bare JSON-RPC error: {broken}");
        assert_eq!(broken["result"]["isError"], true, "{broken}");
        assert!(text(&broken).contains("report_reply") && text(&broken).contains("500"), "{broken}");

        fail_with("database is locked");
        let busy = report_reply(&app, &CARD[..8], "Done").await;
        assert_eq!(busy["result"]["isError"], true, "{busy}");
        assert!(text(&busy).contains("busy") && text(&busy).contains("again in a few seconds"), "{busy}");
    }
}
