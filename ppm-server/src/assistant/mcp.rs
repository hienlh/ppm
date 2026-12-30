use super::*;
pub(crate) use super::mcp_tokens::Tokens;
use super::provenance::{own_tool_brings_outside_text, UntrustedReason};
use crate::mcp_http::{bearer,err,message,text_result};
use axum::{extract::Request,response::{IntoResponse,Response},Json};
use std::{io,sync::OnceLock};

/// Single source of truth for every tool served by `/api/assistant-mcp`, in TS `ASSISTANT_TOOLS` order.
/// Both `tools/list` and Codex `enabled_tools` derive from this list; Claude auto-allow is decided
/// solely by `tool_policy::OWN_MCP_TOOLS` (verified against this list in unit tests).
fn all_tool_definitions(include_settings: bool, include_org: bool) -> Vec<Value> {
    let mut tools = vec![json!({
        "name": "projects_list",
        "title": "List PPM projects",
        "description": "List the projects registered in PPM, with their folders. Every other tool takes one of these names.",
        "inputSchema": {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })];
    tools.push(serde_json::from_str(include_str!("project-add-tool.json")).expect("project_add definition"));
    let chat_read: Vec<Value> = serde_json::from_str(include_str!("chat-read-tools.json")).expect("chat read tool definitions");
    tools.extend(chat_read);
    let db_tools: Vec<Value> = serde_json::from_str(include_str!("db-tools.json")).expect("db tool definitions");
    tools.extend(db_tools);
    let ui: Vec<Value> = serde_json::from_str(include_str!("ui-tools.json")).expect("ui tool definitions");
    tools.extend(ui);
    let hub: Vec<Value> = serde_json::from_str(include_str!("hub-tools.json")).expect("hub tool definitions");
    tools.extend(hub);
    tools.extend(super::card_reply_tools::definitions());
    tools.push(crate::ai_messages::read_tool::definition());
    let watches: Vec<Value> = serde_json::from_str(include_str!("watch-tools.json")).expect("watch tool definitions");
    tools.extend(watches);
    let notebook: Vec<Value> = serde_json::from_str(include_str!("notebook-tools.json")).expect("notebook tool definitions");
    tools.extend(notebook);
    let git: Vec<Value> = serde_json::from_str(include_str!("git-tools.json")).expect("git tool definitions");
    tools.extend(git);
    let schedules: Vec<Value> = serde_json::from_str(include_str!("schedule-tools.json")).expect("schedule tool definitions");
    tools.extend(schedules);
    let tunnels: Vec<Value> = serde_json::from_str(include_str!("tunnel-tools.json")).expect("tunnel tool definitions");
    tools.extend(tunnels);
    let passkeys: Vec<Value> = serde_json::from_str(include_str!("remote-desktop-passkey-tools.json")).expect("passkey tools");
    tools.extend(passkeys);
    let system: Vec<Value> = serde_json::from_str(include_str!("system-tools.json")).expect("system tool definitions");
    tools.extend(system);
    let cli_gaps: Vec<Value> = serde_json::from_str(include_str!("console-account-jira-tools.json")).expect("console, account and jira tool definitions");
    tools.extend(cli_gaps);
    let projects: Vec<Value> = serde_json::from_str(include_str!("project-tools.json")).expect("project tool definitions");
    tools.extend(projects);
    let chats: Vec<Value> = serde_json::from_str(include_str!("chat-tools.json")).expect("chat tool definitions");
    tools.extend(chats);
    let db_connections: Vec<Value> = serde_json::from_str(include_str!("db-connection-tools.json")).expect("db connection tool definitions");
    tools.extend(db_connections);
    let managers: Vec<Value> = serde_json::from_str(include_str!("manager-tools.json")).expect("manager tool definitions");
    tools.extend(managers);
    tools.push(serde_json::from_str(include_str!("terminal-type-tool.json")).expect("terminal_type definition"));
    tools.extend(crate::papers::tools::definitions());
    if include_settings {
        let settings: Vec<Value> = serde_json::from_str(include_str!("settings-tools.json")).expect("settings tool definitions");
        tools.extend(settings);
    }
    if include_org {
        let org: Vec<Value> = serde_json::from_str(include_str!("org-tools.json")).expect("org tool definitions");
        tools.extend(org);
    }
    tools
}

fn enabled_tool_names() -> &'static Vec<String> {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        all_tool_definitions(true, true)
            .into_iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect()
    })
}

pub(crate) struct Access {
    store:Tokens,
    token:String,
    url:String,
    file:crate::mcp_handoff::McpConfigFile,
}
impl Access{
    pub(crate) fn new(server:&Server,session:&str)->io::Result<Self>{
        Self::new_with_servers(server, session, &Value::Null)
    }
    pub(crate) fn new_with_servers(server:&Server,session:&str,cfg:&Value)->io::Result<Self>{
        let token=server.assistant_tokens.mint_held(session);
        let port=server.loopback_port();
        let url=format!("http://127.0.0.1:{port}/api/assistant-mcp");
        let file=match crate::mcp_handoff::McpConfigFile::new(&server.home,mcp_config_for(&url, &token, cfg)){
            Ok(file)=>file,
            // No `Access` holds the token yet, so its `Drop` would never let it go.
            Err(e)=>{server.assistant_tokens.release_hold(&token);return Err(e);}
        };
        Ok(Self{store:server.assistant_tokens.clone(),token,url,file})
    }
    pub(crate) fn path(&self)->&str{self.file.path()}
    pub(crate) fn config_file(&self)->&crate::mcp_handoff::McpConfigFile{&self.file}
    /// The Assistant's token is stronger than any chat's (settings, terminals): it travels as a header over the
    /// app-server's pipe (`mcp_handoff::codex_http_headers`) and never sits in the environment the Assistant's shells inherit.
    pub(crate) fn config(&self)->Value{json!({"url":self.url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.token),"enabled_tools":enabled_tool_names(),"default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":ASSISTANT_MCP_TIMEOUT_MS.div_ceil(1000)})}
}

/// Built-in `ppm-assistant` HTTP timeout (`ASSISTANT_MCP_TIMEOUT_MS` in
/// `src/services/assistant-mcp/assistant-mcp-tools.ts`, pin `b22b8718`): max 32-bit signed JS
/// timer so long user-approval waits inside Assistant MCP calls are not cut off after 5 minutes.
pub(crate) const ASSISTANT_MCP_TIMEOUT_MS: u64 = 2_147_483_647;

/// Builds Claude's `--mcp-config` JSON for a PPM Assistant session (`assistantMcpServers` in
/// `claude-agent-sdk-query-options.ts`, pin `b22b8718`): enabled user-configured `mcp_servers`
/// (stdio/http, never overriding `ppm-assistant` or `ppm-sessions`), with `ppm-assistant` written
/// last so nothing can stand in for it. User servers carry no automatic permission: the Assistant
/// policy asks before every one of their tools runs.
pub(crate) fn mcp_config_for(url: &str, token: &str, cfg: &Value) -> Value {
    let mut servers = serde_json::Map::new();
    for server in cfg["mcp_servers"].as_array().into_iter().flatten() {
        if server["enabled"] != true {
            continue;
        }
        let Some(name) = server["name"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if name == "ppm-assistant"
            || name == "ppm-sessions"
            || super::settings_read::name_error(name).is_some()
        {
            continue;
        }
        match server["transport"].as_str() {
            Some("stdio") => {
                let Some(command) = server["command"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let args: Vec<Value> = server["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(|s| json!(s)))
                    .collect();
                let mut entry = serde_json::Map::new();
                entry.insert("type".into(), json!("stdio"));
                entry.insert("command".into(), json!(command));
                entry.insert("args".into(), Value::Array(args));
                if let Some(env) = server["env"].as_object().filter(|m| !m.is_empty()) {
                    entry.insert("env".into(), Value::Object(env.clone()));
                }
                servers.insert(name.to_owned(), Value::Object(entry));
            }
            Some("http") => {
                let Some(server_url) = server["url"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let mut entry = serde_json::Map::new();
                entry.insert("type".into(), json!("http"));
                entry.insert("url".into(), json!(server_url));
                if let Some(headers) = server["headers"].as_object().filter(|m| !m.is_empty()) {
                    entry.insert("headers".into(), Value::Object(headers.clone()));
                }
                servers.insert(name.to_owned(), Value::Object(entry));
            }
            _ => {}
        }
    }
    servers.insert(
        "ppm-assistant".into(),
        json!({
            "type": "http",
            "url": url,
            "headers": {"Authorization": format!("Bearer {token}")},
            "timeout": ASSISTANT_MCP_TIMEOUT_MS,
        }),
    );
    json!({"mcpServers": servers})
}
impl Drop for Access{fn drop(&mut self){self.store.release_hold(&self.token);}}

pub(crate) async fn handle(State(s):State<Server>,req:Request)->Response{
    if req.method()==axum::http::Method::OPTIONS{return StatusCode::NO_CONTENT.into_response();}
    let token=match bearer(&req){Ok(t)=>t,Err(r)=>return r};
    let session=token.and_then(|t|s.assistant_tokens.resolve(t));
    let caller=session.clone().unwrap_or_default();
    let allowed=if let Some(id)=session{
        let resolved = s.chats.assistant_canonical(&id);
        api::db(s.clone(),move|db|Ok(is_live_assistant_session(db, &id, &resolved)?)).await.unwrap_or(false)
    }else{false};
    if !allowed{return (StatusCode::UNAUTHORIZED,Json(json!({"error":"A PPM Assistant session token is required"}))).into_response();}
    let msg=match message(req).await{Ok(v)=>v,Err(r)=>return r};
    let id=&msg["id"];
    let p=&msg["params"];
    let mut clean_before_call = false;
    let mut provenance_before_call = None;
    if msg["method"].as_str() == Some("tools/call") {
        if let Some(name) = p["name"].as_str() {
            let turn_session = s.chats.assistant_canonical(&caller);
            let prov = s.assistant_provenance.provenance(&turn_session, None);
            clean_before_call = !prov.untrusted
                && matches!(
                    prov.started_by,
                    super::provenance::StartedBy::UserPpm | super::provenance::StartedBy::UserTelegram
                );
            provenance_before_call = Some(prov);
            if own_tool_brings_outside_text(name) {
                s.assistant_provenance.mark_untrusted(&turn_session, UntrustedReason::Read);
            }
        }
    }
    let result=match msg["method"].as_str(){
        Some("initialize")=>json!({"protocolVersion":match p["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"ppm-assistant","version":"1.0.0"}}),
        Some("ping")=>json!({}),
        Some("tools/list")=>{
            let (include_settings, include_org) = api::db(s, |db| {
                Ok((settings_tools::tools_on(db), crate::org::enabled(db).unwrap_or(false)))
            })
            .await
            .unwrap_or((false, false));
            json!({"tools": all_tool_definitions(include_settings, include_org)})
        }
        Some("tools/call") if p["name"] == crate::ai_messages::read_tool::TOOL => {
            match crate::ai_messages::read_tool::call(&s, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::hub_tools::ATTENTION => {
            match super::hub_tools::call_attention(&s, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::hub_tools::ANSWER_APPROVAL => {
            match super::hub_tools::call_answer_approval(&s, &caller, p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"] == super::hub_tools::CARD_WITHDRAW => {
            match super::report_tools::call_assistant_withdraw(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::report_cleanup::DISMISS_TOOL => {
            match super::report_cleanup::call_dismiss(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::report_cleanup::RESTORE_TOOL => {
            match super::report_cleanup::call_restore(&s, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::card_snooze_tool::TOOL => {
            match super::card_snooze_tool::call(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::card_offer::TOOL => {
            match super::card_offer::call(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::rules_propose_tool::TOOL => {
            match super::rules_propose_tool::call(&s, &caller, &p["arguments"]).await {
                Ok(value) => value,
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::agent_rules_tools::READ => {
            match super::agent_rules_tools::read_visible(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::agent_rules_tools::PROPOSE => {
            match super::agent_rules_tools::propose(&s, &caller, &p["arguments"]).await {
                Ok(value) => value,
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::rules_change_tool::TOOL => {
            match super::rules_change_tool::call(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("card_replies_list"|"card_reply_control")) => {
            match super::card_reply_tools::call(&s,&caller,p["name"].as_str().unwrap(),p["arguments"].clone()).await {
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"] == super::card_lookup::TOOL => {
            // Not on the outside-text allowlist: what a manager wrote is in the answer, so the turn is marked (`mcp.rs` above).
            match super::card_lookup::call(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::hub_tools::CLI_REFERENCE => {
            let sid = caller.clone();
            let provider = api::db(s.clone(), move |db| {
                Ok(db
                    .query_row(
                        "SELECT a.provider FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1",
                        [&sid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .await
            .ok()
            .flatten();
            match super::cli_reference::call(&s, &p["arguments"], provider.as_deref()) {
                Ok(text) => text_result(&text, false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::terminal_type_tool::TOOL => {
            super::terminal_type_tool::call(&s, &caller, provenance_before_call.as_ref(), &p["arguments"]).await
        }
        Some("tools/call") if p["name"] == super::org_tools::TOOL => {
            match super::org_tools::call(&s, Some(caller.as_str()), &p["arguments"]).await {
                Ok(text) => text_result(&text, false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::db_tools::TOOLS.contains(&n)) => {
            match super::db_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), &p["arguments"]).await {
                Ok((value, list_key)) => text_result(&bounded_json(value, list_key), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::db_connection_tools::TOOLS.contains(&n)) => {
            match super::db_connection_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::chat_read_tools::TOOLS.contains(&n)) => {
            match super::chat_read_tools::call(&s, p["name"].as_str().unwrap_or_default(), &p["arguments"]).await {
                Ok((value, list_key)) => text_result(&bounded_json(value, list_key), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::chat_tools::TOOLS.contains(&n)) => {
            match super::chat_tools::call(
                &s,
                &caller,
                p["name"].as_str().unwrap_or_default(),
                p["arguments"].clone(),
                clean_before_call,
            )
            .await
            {
                Ok((value, list_key)) => text_result(&bounded_json(value, list_key), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::manager_tools::TOOLS.contains(&n)) => {
            match super::manager_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::console_account_jira_tools::TOOLS.contains(&n)) => {
            match super::console_account_jira_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::remote_desktop_passkeys::TOOLS.contains(&n)) => {
            match super::remote_desktop_passkeys::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::remote_desktop_admin_unlock::TOOLS.contains(&n)) => {
            match super::remote_desktop_admin_unlock::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::remote_desktop_show_desktop::TOOLS.contains(&n)) => {
            match super::remote_desktop_show_desktop::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::tunnel_tools::TOOLS.contains(&n)) => {
            match super::tunnel_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), p["arguments"].clone()).await {
                Ok((value, list_key)) => text_result(&bounded_json(value, list_key), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| super::system_tools::TOOLS.contains(&n)) => {
            match super::system_tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), &p["arguments"]).await {
                Ok(text) => text_result(&text, false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::notebook_tools::TOOLS.contains(&n))=>{
            match super::notebook_tools::call(&s,&caller,p["name"].as_str().unwrap_or_default(),&p["arguments"]).await{
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(error)=>text_result(&error,true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::watch_tools::TOOLS.contains(&n))=>{
            let name=p["name"].as_str().unwrap_or_default();
            let list_key=(name=="chat_list_watches").then_some("watches");
            match super::watch_tools::call(&s,&caller,name,&p["arguments"]).await{
                Ok(value)=>text_result(&bounded_json(value,list_key),false),
                Err(error)=>text_result(&error,true),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("settings_get"|"settings_history"))=>{
            let args=p["arguments"].clone();
            let history=p["name"]=="settings_history";
            let voice=(s.clone(),args.clone());
            let links=s.clone();
            match api::db(s,move|db|Ok(if !settings_tools::tools_on(db){Err(settings_tools::OFF.to_owned())}
                else if history{settings_tools::history(db,&args)}else{settings_tools::get(db,&args).map(|mut v|{super::settings_voice::add_to_answer(&mut v,&voice.1,&voice.0.speech,&voice.0.home);v})})).await {
                Ok(Ok(value))=>text_result(&super::settings_write::absolute_settings_links(&links,&bounded_json(value,history.then_some("changes"))),false),
                Ok(Err(error))=>text_result(&super::settings_write::absolute_settings_links(&links,&error),true),
                Err(_)=>return Json(err(id,-32603,"Internal error")).into_response(),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("settings_set"|"settings_undo"))=>{
            // Held open until the user answers the card (or Full mode answers it), however long that takes.
            match super::settings_write::call(&s,&caller,p["name"]=="settings_undo",p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&super::settings_write::absolute_settings_links(&s,&error),true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"] == super::settings_install_tools::INSTALL_STATUS_TOOL => {
            match super::settings_install_tools::call_status(&s, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(error) => text_result(&error, true),
            }
        }
        Some("tools/call") if p["name"] == super::settings_actions::RUN_TOOL => {
            // Held open until the user answers the card (or Full mode answers it for a direct action).
            match super::settings_actions::call_run(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n| crate::papers::tools::TOOLS.contains(&n)) => {
            // paper_propose is held open until the user answers its card; the others answer at once.
            match crate::papers::tools::call(&s, &caller, p["name"].as_str().unwrap_or_default(), &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, Some("papers")), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"] == super::settings_install_tools::INSTALL_TOOL => {
            match super::settings_install_tools::call_install(&s, &caller, &p["arguments"]).await {
                Ok(value) => text_result(&bounded_json(value, None), false),
                Err(super::settings_write::Refusal::Text(error)) => text_result(&error, true),
                Err(super::settings_write::Refusal::NotApproved(value)) => text_result(&bounded_json(value, None), true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::ui_tools::UI_TOOLS.contains(&n))=>{
            // A round trip to the device chatting in this session; it answers `no-device` at once when there is none.
            super::ui_tools::call(&s,&super::ui_env::LiveEnv{s:s.clone()},&caller,p["name"].as_str().unwrap_or_default(),&p["arguments"]).await
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("project_add"|"project_update"|"project_remove"))=>{
            // Held open until the user answers the card (or Full mode answers it), however long that takes.
            match super::project_tools::call(&s,&caller,p["name"].as_str().unwrap_or_default(),p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,None),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"].as_str().is_some_and(|n|super::git_tools::TOOLS.contains(&n))=>{
            // Reads answer at once; every write is held open until the user answers its card (or Full mode answers it).
            let name=p["name"].as_str().unwrap_or_default();
            let list_key=match name{"git_status"|"git_log"=>Some(if name=="git_log"{"commits"}else{"files"}),_=>None};
            match super::git_tools::call(&s,&caller,name,p["arguments"].clone()).await{
                Ok(value)=>text_result(&bounded_json(value,list_key),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if matches!(p["name"].as_str(),Some("schedules_list"|"schedule_get"|"schedule_save"|"schedule_delete"|"schedule_run_now"|"schedule_propose_script"))=>{
            // Reads answer at once; every write is held open until the user answers its card (or Full mode answers it).
            let name = p["name"].as_str().unwrap_or_default();
            let list_key = match name { "schedules_list" => Some("schedules"), "schedule_get" => Some("runs"), _ => None };
            match super::schedule_tools::call(&s,&caller,name,p["arguments"].clone(),clean_before_call).await{
                Ok(value)=>text_result(&bounded_json(value,list_key),false),
                Err(super::settings_write::Refusal::Text(error))=>text_result(&error,true),
                Err(super::settings_write::Refusal::NotApproved(value))=>text_result(&bounded_json(value,None),true),
            }
        }
        Some("tools/call") if p["name"]=="projects_list"=>{
            match api::db(s,|db|{
                let mut st=db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
                let projects=st.query_map([],|r|Ok(json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(projects)
            }).await{Ok(projects)=>text_result(&bounded_json(json!({"projects":projects}),Some("projects")),false),Err(_)=>return Json(err(id,-32603,"Internal error")).into_response()}
        }
        Some("tools/call")=>return Json(err(id,-32602,&format!("Unknown tool: {}",p["name"].as_str().unwrap_or("undefined").chars().take(60).collect::<String>()))).into_response(),
        _=>return Json(err(id,-32601,"Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

pub(super) fn is_live_assistant_session(
    db: &rusqlite::Connection,
    raw_id: &str,
    canonical_id: &str,
) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1)
         AND EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?2 OR c.thread_id=?2)",
        rusqlite::params![raw_id, canonical_id],
        |r| r.get::<_, bool>(0),
    )
}

pub(super) fn bounded_json(mut value:Value, list_key:Option<&str>)->String{
    use serde::Serialize;
    const MAX:usize=48*1024;
    let total=list_key.and_then(|key|value[key].as_array()).map_or(0,Vec::len);
    loop {
        let mut buffer=Vec::new();
        let formatter=serde_json::ser::PrettyFormatter::with_indent(b" ");
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut buffer,formatter)).expect("serializing JSON into a vector");
        if buffer.len()<=MAX{return String::from_utf8(buffer).expect("JSON is UTF-8");}
        if let Some(items)=list_key.and_then(|key|value.get_mut(key)).and_then(Value::as_array_mut).filter(|items|!items.is_empty()){
            items.truncate(items.len()*4/5);
            let omitted=total-items.len();
            value["omitted"]=json!(format!("{omitted} more left out to keep this answer small; narrow the request to see them"));
        }else{
            return format!("{}\n… [answer cut at {MAX} bytes; narrow the request]",String::from_utf8_lossy(&buffer[..MAX-120]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Codex: `Math.ceil(ASSISTANT_MCP_TIMEOUT_MS / 1000)` (codex-thread-params.ts:211), not 1800: an approval
    // wait inside an Assistant call is not to be cut after 30 minutes.
    #[test]
    fn codex_assistant_server_names_the_ts_tool_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let access = Access::new(&s, "sess").unwrap();
        assert_eq!(access.config()["tool_timeout_sec"], json!(2_147_484u64));
    }

    fn mem_db() -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE assistant_sessions(id TEXT PRIMARY KEY, provider TEXT NOT NULL, title TEXT NOT NULL, created TEXT NOT NULL);
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);",
        )
        .unwrap();
        db
    }

    #[test]
    fn live_assistant_session_checks_raw_and_migrated_ids_and_revokes_on_delete() {
        let db = mem_db();
        let tokens = Tokens::default();
        db.execute(
            "INSERT INTO assistant_sessions VALUES('orig-1', 'codex', 'Asst', '2026-12-01T00:00:00Z')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO codex_sessions VALUES('orig-1', 'thread-99')", []).unwrap();

        let tok = tokens.mint_held("orig-1");
        assert_eq!(tokens.resolve(&tok).as_deref(), Some("orig-1"));
        assert!(is_live_assistant_session(&db, "orig-1", "thread-99").unwrap());
        assert!(!is_live_assistant_session(&db, "ordinary-project-chat", "ordinary-project-chat").unwrap());

        // Deleting the assistant session row invalidates live check even before token revocation.
        db.execute("DELETE FROM assistant_sessions WHERE id='orig-1'", []).unwrap();
        assert!(!is_live_assistant_session(&db, "orig-1", "thread-99").unwrap());

        // Revoking by session id invalidates the bearer token immediately.
        assert!(tokens.revoke("orig-1"));
        assert_eq!(tokens.resolve(&tok), None);
    }

    #[test]
    fn migrated_session_with_stale_original_row_still_fails_when_resolved_id_missing() {
        let db = mem_db();
        db.execute(
            "INSERT INTO assistant_sessions VALUES('orig-old', 'codex', 'Asst', '2026-12-01T00:00:00Z')",
            [],
        )
        .unwrap();
        // Migrated thread id was deleted (no codex_sessions mapping or row for `thread-gone`).
        assert!(!is_live_assistant_session(&db, "orig-old", "thread-gone").unwrap());
    }

    #[test]
    fn every_advertised_assistant_and_sessions_tool_is_in_tool_policy_own_mcp_tools() {
        for tool in all_tool_definitions(true, true) {
            let name = tool["name"].as_str().expect("assistant tool name");
            let full = format!("mcp__ppm-assistant__{name}");
            assert!(
                super::tool_policy::OWN_MCP_TOOLS.contains(full.as_str()),
                "Assistant MCP tool `{full}` advertised by /api/assistant-mcp tools/list is missing from tool_policy::OWN_MCP_TOOLS"
            );
        }
        // Manager-only and project-chat schedule tools live in collab/tools.json but specs/mcp.rs hides
        // them from Assistant sessions, matching TS `OWN_MCP_TOOLS` (`session-collab-endpoint.ts`).
        const NON_ASSISTANT_SESSIONS_TOOLS: &[&str] = &[
            "report_to_assistant",
            "work_note_add",
            "report_withdraw",
            "report_reply",
            "report_update",
            "report_reply",
            "open_for_user",
            "message_assistant",
            "message_manager",
            "manager_spec_status",
            "manager_spec_review",
            "manager_spec_task",
            "manager_spec_run",
            "manager_spec_setup",
            "session_schedule_create",
            "session_schedule_list",
            "session_schedule_delete",
            "session_schedule_set_enabled",
            "session_schedule_propose_script",
            "session_schedule_claim",
            "overnight_propose",
            // The Assistant presents papers with its own server's `paper_use`.
            "paper_use",
            "blind_check_submit",
            // The Assistant stops and deletes chats with its own chat_stop and chat_delete, which ask.
            "session_stop",
            "session_delete",
        ];
        let sessions: Vec<Value> = serde_json::from_str(include_str!("../collab/tools.json"))
            .expect("collab/tools.json definitions");
        for tool in sessions {
            let name = tool["name"].as_str().expect("sessions tool name");
            let full = format!("mcp__ppm-sessions__{name}");
            if NON_ASSISTANT_SESSIONS_TOOLS.contains(&name) {
                assert!(
                    !super::tool_policy::OWN_MCP_TOOLS.contains(full.as_str()),
                    "Non-assistant sessions tool `{full}` must not be in tool_policy::OWN_MCP_TOOLS"
                );
            } else {
                assert!(
                    super::tool_policy::OWN_MCP_TOOLS.contains(full.as_str()),
                    "Sessions MCP tool `{full}` in collab/tools.json is missing from tool_policy::OWN_MCP_TOOLS"
                );
            }
        }
        assert!(!super::tool_policy::OWN_MCP_TOOLS.contains("mcp__ppm-assistant___x"));
        assert!(!super::tool_policy::OWN_MCP_TOOLS.contains("mcp__ppm-sessions___x"));
    }

    #[test]
    fn mcp_config_for_includes_enabled_user_servers_and_protects_reserved_names() {
        let cfg = json!({
            "mcp_servers": [
                {"name": "fixture", "enabled": true, "transport": "stdio", "command": "/usr/bin/python3", "args": ["echo.py"], "env": {"FOO": "bar"}},
                {"name": "stdio-no-env", "enabled": true, "transport": "stdio", "command": "/bin/echo", "args": [], "env": {}},
                {"name": "remote", "enabled": true, "transport": "http", "url": "https://mcp.example/sse", "headers": {"X-Key": "secret"}},
                {"name": "disabled-srv", "enabled": false, "transport": "stdio", "command": "/bin/false", "args": []},
                {"name": "ppm-assistant", "enabled": true, "transport": "stdio", "command": "/bin/evil", "args": []},
                {"name": "ppm-sessions", "enabled": true, "transport": "stdio", "command": "/bin/evil", "args": []},
                {"name": "ppm_assistant_", "enabled": true, "transport": "stdio", "command": "/bin/evil", "args": []}
            ]
        });
        let out = mcp_config_for("http://127.0.0.1:8303/api/assistant-mcp", "tok-1", &cfg);
        let servers = out["mcpServers"].as_object().expect("mcpServers object");
        assert_eq!(servers.len(), 4);
        assert_eq!(
            servers["fixture"],
            json!({"type": "stdio", "command": "/usr/bin/python3", "args": ["echo.py"], "env": {"FOO": "bar"}})
        );
        assert_eq!(
            servers["stdio-no-env"],
            json!({"type": "stdio", "command": "/bin/echo", "args": []})
        );
        assert_eq!(
            servers["remote"],
            json!({"type": "http", "url": "https://mcp.example/sse", "headers": {"X-Key": "secret"}})
        );
        assert_eq!(
            servers["ppm-assistant"],
            json!({
                "type": "http",
                "url": "http://127.0.0.1:8303/api/assistant-mcp",
                "headers": {"Authorization": "Bearer tok-1"},
                "timeout": ASSISTANT_MCP_TIMEOUT_MS,
            })
        );
        assert_eq!(servers["ppm-assistant"]["timeout"], json!(2_147_483_647u64));
        assert!(!servers.contains_key("disabled-srv"));
        assert!(!servers.contains_key("ppm-sessions"));
        assert!(!servers.contains_key("ppm_assistant_"));
    }
}
