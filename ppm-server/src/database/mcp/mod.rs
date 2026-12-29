use super::*;
use crate::mcp_http::{bearer, err, message, text_result};
use axum::{
    extract::Request,
    response::{IntoResponse, Response},
};
use axum::{http::StatusCode, Json};
use rusqlite::OptionalExtension;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct Tokens(
    Arc<Mutex<HashMap<String, (String, String, tokio::sync::watch::Sender<bool>)>>>,
);

/// Claude's per-call timeout for `ppm-db` (`DB_TOOLS_TIMEOUT_MS` in the TS PPM): the approval wait
/// (30 min) + a statement's own limit (30 min) + 5 min; matches `tool_timeout_sec: 3900` for Codex.
const DB_TOOLS_TIMEOUT_MS: u64 = approval::DB_APPROVAL_WAIT_MS + 30 * 60_000 + 5 * 60_000;
pub(crate) struct Access {
    tokens: Tokens,
    token: String,
    url: String,
    file: crate::mcp_handoff::McpConfigFile,
}
impl Access {
    pub(crate) async fn offered(
        s: &Server,
        project: &str,
        session: &str,
    ) -> io::Result<Option<Self>> {
        let enabled = api::db(s.clone(), |db| offered_in(db, &settings(db)?))
        .await
        .map_err(|e| io::Error::other(e.1))?;
        if enabled {
            Self::new(s, project, session).map(Some)
        } else {
            Ok(None)
        }
    }
    fn new(s: &Server, project: &str, session: &str) -> io::Result<Self> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let port = s.loopback_port();
        let url = format!("http://127.0.0.1:{port}/api/db-tools-mcp");
        let file = crate::mcp_handoff::McpConfigFile::new(
            &s.home,
            json!({"mcpServers":{"ppm-db":{"type":"http","url":url,"headers":{"Authorization":format!("Bearer {token}")},"timeout":DB_TOOLS_TIMEOUT_MS}}}),
        )?;
        let mut store = s.db_tokens.0.lock().unwrap();
        if store.len() >= 256 {
            return Err(io::Error::other("Too many active database MCP sessions"));
        }
        store.insert(
            token.clone(),
            (
                project.into(),
                session.into(),
                tokio::sync::watch::channel(false).0,
            ),
        );
        Ok(Self {
            tokens: s.db_tokens.clone(),
            token,
            url,
            file,
        })
    }
    /// The token travels as a header over the app-server's pipe (`mcp_handoff::codex_http_headers`).
    pub(crate) fn thread_config(&self) -> Value {
        let tools: Vec<Value> = serde_json::from_str(include_str!("tools.json")).unwrap();
        let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
        json!({"url":self.url,"http_headers":crate::mcp_handoff::codex_http_headers(&self.token),"enabled_tools":names,
               "default_tools_approval_mode":"approve","startup_timeout_sec":10,"tool_timeout_sec":3900})
    }
    pub(crate) fn path(&self) -> &str {
        self.file.path()
    }
    pub(crate) fn config_file(&self) -> &crate::mcp_handoff::McpConfigFile {
        &self.file
    }
    pub(crate) fn acp_descriptor(&self) -> Value {
        json!({
            "type": "http",
            "name": "ppm-db",
            "url": self.url,
            "headers": [{"name": "Authorization", "value": format!("Bearer {}", self.token)}],
        })
    }
    pub(crate) fn rekey_session(&self, new_session: &str) {
        if let Some(entry) = self.tokens.0.lock().unwrap().get_mut(&self.token) {
            entry.1 = new_session.to_owned();
        }
    }
}
impl Drop for Access {
    fn drop(&mut self) {
        self.tokens.0.lock().unwrap().remove(&self.token);
    }
}

pub(crate) async fn handle(State(s): State<Server>, req: Request) -> Response {
    let token = match bearer(&req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let binding = token.and_then(|t| s.db_tokens.0.lock().unwrap().get(t).cloned());
    let Some((project, session, lifetime)) = binding else {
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
            json!({"protocolVersion":match params["protocolVersion"].as_str(){Some(v@("2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"ppm-db","version":"1.0.0"}})
        }
        "ping" => json!({}),
        method @ ("tools/list" | "tools/call") => {
            let result = api::db(s.clone(), |db| Ok((settings(db)?, describe(db)?))).await;
            let Ok((ai, connections)) = result else {
                return Json(err(id, -32603, "Internal error")).into_response();
            };
            let mut defs: Vec<Value> = serde_json::from_str(include_str!("tools.json")).unwrap();
            for def in &mut defs {
                let desc = def["description"]
                    .as_str()
                    .unwrap()
                    .replace("{connections}", &connections)
                    .replace(
                        hint(true, true),
                        hint(
                            ai["ppm_tools"]["db_execute"] != false,
                            ai["ppm_tools"]["open_query"] != false,
                        ),
                    );
                def["description"] = Value::String(desc);
            }
            if method == "tools/list" {
                json!({"tools":defs.iter().filter(|d|tool_listed(&ai, d["name"].as_str().unwrap())).collect::<Vec<_>>()})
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
                if ai["ppm_tools"][tool] == false {
                    text_result(&format!("The user turned off {tool} in PPM's settings (Settings → Tools), so it did nothing."),true)
                } else {
                    let mut revoked = lifetime.subscribe();
                    drop(lifetime);
                    let outcome = tokio::select! {
                        biased;
                        _=revoked.changed()=>Err(bad("The call was cancelled before the user answered, so nothing ran.")),
                        result=call(s,project,session,tool,params["arguments"].clone())=>result,
                    };
                    match outcome {
                        Ok(v) => v,
                        Err(Failure(status, reason)) if status.is_client_error() => {
                            text_result(&reason, true)
                        }
                        Err(_) => return Json(err(id, -32603, "Internal error")).into_response(),
                    }
                }
            }
        }
        _ => return Json(err(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

/// Whether a chat is given this server: one of its tools is on and the user let the AI use at least one saved
/// connection. Shared by `Access::offered` and the "PPM features" entry (`chat::feature_hints`).
pub(crate) fn offered_in(db: &Connection, ai: &Value) -> Result<bool, Failure> {
    servers::schema(db)?;
    let any = tool_names().iter().any(|name| tool_listed(ai, name));
    Ok(any
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM saved_sqlite WHERE ai_access != 0) OR EXISTS(SELECT 1 FROM saved_servers WHERE ai_access != 0)",
            [],
            |r| r.get::<_, bool>(0),
        )?)
}

/// Whether `tools/list` lists `name`: every tool of this server is on unless switched off.
pub(crate) fn tool_listed(ai: &Value, name: &str) -> bool {
    ai["ppm_tools"][name] != false
}

/// Every tool this server defines, in its order.
pub(crate) fn tool_names() -> Vec<String> {
    let defs: Vec<Value> = serde_json::from_str(include_str!("tools.json")).unwrap();
    defs.iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect()
}

fn settings(db: &Connection) -> Result<Value, Failure> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
}
fn hint(execute: bool, open: bool) -> &'static str {
    match (execute,open) {
        (true,true)=>"To change data, call db_execute; to give the user a script to run themselves, call open_query.",
        (true,false)=>"To change data, call db_execute, which asks the user to approve it.",
        (false,true)=>"To change data, give the user the script with open_query; they run it themselves.",
        _=>"You cannot change data: the user turned PPM's tools for that off. Give them the SQL to run themselves."
    }
}
const CONNECTIONS: &str = "SELECT id,name,'SQLite' AS engine,group_name,readonly,ai_access,sort_order FROM saved_sqlite
    UNION ALL SELECT id,name,CASE type WHEN 'postgres' THEN 'PostgreSQL' WHEN 'mysql' THEN 'MySQL' ELSE 'MariaDB' END,group_name,readonly,ai_access,sort_order FROM saved_servers";

fn describe(db: &Connection) -> Result<String, Failure> {
    servers::schema(db)?;
    let count: i64 = db.query_row(&format!("SELECT count(*) FROM ({CONNECTIONS}) WHERE ai_access!=0"), [], |r| r.get(0))?;
    if count == 0 {
        return Ok("No connection is available to the AI chat: the user has none saved in PPM, or turned \"Available to the AI chat\" off on each.".into());
    }
    let mut stmt=db.prepare(&format!("SELECT name,group_name,readonly,engine FROM ({CONNECTIONS}) WHERE ai_access!=0 ORDER BY sort_order,id LIMIT 50"))?;
    let mut lines = vec!["Connections saved in PPM that you may use:".to_owned()];
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (name, group, readonly, engine) = row?;
        let mut notes = vec![engine];
        if let Some(g) = group.filter(|g| !g.is_empty()) {
            notes.push(format!("folder {g}"));
        }
        if readonly {
            notes.push("readonly".into());
        }
        lines.push(format!("- {name} ({})", notes.join(", ")));
    }
    if count > 50 {
        lines.push(format!("- …and {} more", count - 50));
    }
    Ok(lines.join("\n"))
}

mod server_query;
pub(crate) use server_query::catalog_reader;
mod server_write;
mod approval;
mod run;
mod sql;
pub(crate) use approval::{answer, details, Broker, DbAttentionEvent};

async fn call(
    s: Server,
    project: String,
    session: String,
    tool: &str,
    args: Value,
) -> Result<Value, Failure> {
    let name = args["connection"].as_str().unwrap_or("").trim().to_owned();
    let state = s.clone();
    let database_arg = args["database"].clone();
    let (conn,ai,database)=api::db(s.clone(),move|db|{
        let desc=describe(db)?;
        if name.is_empty(){return Err(bad(format!("`connection` is required: the name of a connection saved in PPM.\n{desc}")));}
        let mut stmt = db.prepare(&format!("SELECT id,name FROM ({CONNECTIONS}) ORDER BY sort_order,id"))?;
        let names = stmt.query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let folded=name.to_lowercase();
        let (id,_)=names.iter().find(|(_,n)| n==&name)
            .or_else(||names.iter().find(|(_,n)| n.to_lowercase()==folded))
            .ok_or_else(||bad(format!("No connection named \"{name}\" is saved in PPM.\n{desc}")))?;
        let id=id.to_string();
        let server=servers::find(db,&id)?.filter(|r|r.id.to_string()==id);
        let row=if let Some(r)=&server {
            json!({"id":r.id,"name":r.name,"type":r.kind,"ai_access":r.ai_access,"readonly":r.readonly,"group_name":r.group_name,"color":r.color})
        } else { saved::one(db,&id)? };
        if row["ai_access"]==0{return Err(bad(format!("Connection \"{}\" is not available to the AI chat: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to turn it on, or to run the SQL themselves.",row["name"].as_str().unwrap())));}
        let raw=if database_arg.is_null(){None}else{Some(database_arg.as_str().ok_or_else(||bad("`database` must be a database name."))?)};
        let database=config::read_database_param(raw).map_err(bad)?;
        if let Some(d)=&database {
            let r=server.as_ref().ok_or_else(||bad("A database file holds no other databases"))?;
            let cfg=servers::open(&servers::key(&state)?,r)?;
            config::with_database(&cfg,d).map_err(bad)?;
        }
        Ok((row,settings(db)?,database))
    }).await?;
    let sql = args["sql"].as_str().unwrap_or("");
    if sql.trim().is_empty() {
        return Err(bad("`sql` is required."));
    }
    if sql.encode_utf16().count() > 50000 {
        return Err(bad(
            "`sql` is longer than 50000 characters; split it into smaller scripts.",
        ));
    }
    let statements = sql::split(sql);
    if statements.is_empty() {
        return Err(bad(
            "The SQL has no statements to run: only comments or semicolons.",
        ));
    }
    let name = conn["name"].as_str().unwrap();
    if tool == "open_query" {
        return approval::open_tab(&s, &project, &session, &conn, database.as_deref(), sql).await;
    }
    let write = tool == "db_execute";
    let limit = if write {
        100
    } else {
        args["max_rows"].as_u64().unwrap_or(100)
    };
    if !write
        && !args["max_rows"].is_null()
        && (!args["max_rows"].is_u64() || !(1..=1000).contains(&limit))
    {
        return Err(bad("`max_rows` must be a whole number from 1 to 1000."));
    }
    if conn["type"] != "sqlite" && !write {
        let hint = hint(ai["ppm_tools"]["db_execute"] != false, ai["ppm_tools"]["open_query"] != false);
        return server_query::read(&s,&session,&conn,database.as_deref(),sql,limit as usize,hint).await;
    }
    let expected = args["expected_rows"].as_u64();
    let mut audit_params = None;
    if write {
        let reason = args["reason"].as_str().unwrap_or("").trim();
        if reason.is_empty() {
            return Err(bad("`reason` is required: what the change does and why, for the user to read before approving."));
        }
        if !args["expected_rows"].is_null() && expected.is_none() {
            return Err(bad("`expected_rows` must be a whole number from 0."));
        }
        for stmt in statements.iter().filter(|_|conn["type"]=="sqlite") {
            if stmt.words.first().is_some_and(|w| {
                matches!(
                    w.as_str(),
                    "BEGIN"
                        | "START"
                        | "END"
                        | "COMMIT"
                        | "ABORT"
                        | "ROLLBACK"
                        | "SAVEPOINT"
                        | "RELEASE"
                )
            }) {
                let control = stmt
                    .text
                    .split_whitespace()
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ");
                return Err(bad(format!("Take `{control}` out of the script: PPM runs the whole script in one transaction it opens and ends itself.")));
            }
        }
        let mut params = json!({"reason": reason});
        if let Some(d)=&database {params["database"]=json!(d);}
        let server_cfg=if conn["type"]!="sqlite" {
            server_write::validate(&conn,sql)?;
            Some(server_query::target(&s,Some(&session),&conn,database.as_deref()).await.map_err(|e|bad(format!("Could not open {name}: {}",e.1)))?)
        } else {None};
        if let Some(n) = expected { params["expectedRows"] = json!(n); }
        approval::ask(&s, &project, &session, &conn, sql, reason, expected, &params).await?;
        params["approved"] = json!(true);
        if let Some(cfg)=server_cfg {
            return server_write::execute(&s,&conn,cfg,database.as_deref(),sql,expected,params).await;
        }
        audit_params = Some(params);
    }
    let home = s.home.clone();
    let name = name.to_owned();
    let source = conn["server"].as_str().unwrap().to_owned();
    let id = conn["id"].as_i64().unwrap();
    let sql = sql.to_owned();
    let hint = hint(
        ai["ppm_tools"]["db_execute"] != false,
        ai["ppm_tools"]["open_query"] != false,
    );
    super::sqlite_target::with_path(s, source, write, move |db| {
        run::script(
            db,
            &home,
            id,
            &name,
            &sql,
            write,
            limit as usize,
            expected,
            audit_params,
            hint,
        )
    })
    .await
}
