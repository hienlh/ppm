use crate::{accounts::CliLogin, api, claude::Connection, Server};
use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path as FsPath, time::Duration};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/chat/slash-items", get(list))
        .route("/api/project/{name}/chat/slash-recents", post(record))
}

async fn cli_commands(cwd: &FsPath) -> std::io::Result<Value> {
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    if crate::chat::sdk_host::enabled() {
        // TS `fetchFromSdk`: `supportedCommands()` on a prompt-less query, then its input ends.
        let options = crate::chat::sdk_host::supported_commands_options(&cli, cwd);
        let mut conn = crate::chat::sdk_host::open_prompt_less(options).await?;
        // One control request answered by id, within the handshake's limit (`supported_commands` exists only on the
        // host path: `claude_host::control_op`).
        let answer = conn.initialize_with(serde_json::json!({"subtype": "supported_commands"})).await;
        conn.finish().await?;
        return Ok(answer?["commands"].clone());
    }
    let mut conn = Connection::spawn(
        cli.as_ref(),
        cwd,
        &CliLogin::default(),
        &[
            "--setting-sources",
            "user,project",
            "--max-turns",
            "1",
            "--no-session-persistence",
        ],
    )?;
    let init = conn.initialize().await?;
    conn.finish().await?;
    Ok(init["commands"].clone())
}

pub(super) async fn list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let home = s.home.clone();
    let (path, recent) = api::db(s.clone(), move |db| {
        let path = api::chat_project_path(db, &home, &name)?;
        let mut stmt = db
            .prepare("SELECT name FROM slash_recents WHERE project=? ORDER BY used DESC LIMIT 5")?;
        let names = stmt
            .query_map([&name], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((path, names))
    })
    .await?;
    let provider = q.get("providerId").map(String::as_str).unwrap_or("claude");
    let mut items: Vec<Value> = serde_json::from_str(include_str!("builtin-commands.json"))?;
    let disk = if provider == "codex" {
        super::codex_catalog::skills(path.as_ref(),&s).await
    } else if provider == "antigravity" {
        let p_db = path.clone();
        let agy_cmds = api::db(s.clone(), move |db| {
            Ok(crate::antigravity::models::agy_slash_items(db, &p_db))
        })
        .await?;
        match agy_cmds {
            Some(list) => list,
            None => {
                let project = path.clone();
                tokio::task::spawn_blocking(move || {
                    super::definitions::discover(project.as_ref(), &s.home, &s.protected)
                })
                .await
                .map_err(|_| {
                    api::Failure(
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "Skill discovery failed".into(),
                    )
                })?
            }
        }
    } else {
        let project = path.clone();
        tokio::task::spawn_blocking(move || {
            super::definitions::discover(project.as_ref(), &s.home, &s.protected)
        })
        .await
        .map_err(|_| {
            api::Failure(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Skill discovery failed".into(),
            )
        })?
    };
    if provider == "codex" || provider == "antigravity" {
        items.retain(|i| i["handler"] != "sdk" && i["name"] != "btw");
    } else if let Ok(Ok(Value::Array(commands))) =
        tokio::time::timeout(Duration::from_secs(20), cli_commands(path.as_ref())).await
    {
        for cmd in commands {
            if items
                .iter()
                .chain(disk.iter())
                .any(|i| i["name"] == cmd["name"])
            {
                continue;
            }
            let mut item = json!({"type":"builtin","scope":"bundled","category":"session","handler":"sdk","name":cmd["name"],"description":cmd["description"].as_str().unwrap_or("")});
            if let Some(h) = cmd["argumentHint"].as_str().filter(|h| !h.is_empty()) {
                item["argumentHint"] = json!(h);
            }
            items.push(item);
        }
    }
    if provider == "codex" || provider == "antigravity" {let mut skills=disk;skills.append(&mut items);items=skills;}else{items.extend(disk);}
    if let Some(query) = q.get("q").filter(|q| !q.is_empty()) {
        let mut search = Vec::new();
        let q = query
            .to_lowercase()
            .encode_utf16()
            .take(50)
            .collect::<Vec<_>>();
        for item in items {
            let name = item["name"].as_str().unwrap_or("");
            let ns = score(&q, name);
            if let Some((rank, distance)) = ns
                .into_iter()
                .chain(score(&q, item["description"].as_str().unwrap_or("")))
                .min()
            {
                let recency = recent.iter().position(|s| s == name);
                let boost = recency.is_some() && ns.is_some_and(|v| v.0 == rank);
                search.push((
                    (
                        rank - i32::from(boost),
                        recency.unwrap_or(recent.len()),
                        distance,
                        name.to_lowercase(),
                    ),
                    item,
                ));
            }
        }
        search.sort_by(|a, b| a.0.cmp(&b.0));
        items = search.into_iter().take(20).map(|(_, v)| v).collect();
    }
    Ok(api::ok(json!({"items":items,"recentNames":recent})))
}
fn score(q: &[u16], text: &str) -> Option<(i32, usize)> {
    let candidate: Vec<_> = text.to_lowercase().encode_utf16().collect();
    if let Some(offset) = candidate.windows(q.len()).position(|s| s == q) {
        return Some((if offset == 0 { 0 } else { 1 }, offset));
    }
    let max = 2.max(q.len() * 2 / 5);
    let candidate = &candidate[..candidate.len().min(q.len() + max)];
    let mut d: Vec<_> = (0..=candidate.len()).collect();
    for (i, c) in q.iter().enumerate() {
        let mut prev = d[0];
        d[0] = i + 1;
        for (j, b) in candidate.iter().enumerate() {
            let old = d[j + 1];
            d[j + 1] = (old + 1).min(d[j] + 1).min(prev + usize::from(c != b));
            prev = old;
        }
    }
    let dist = d[candidate.len()];
    (dist <= max).then_some((2, dist))
}
async fn record(
    State(s): State<Server>,
    Path(project): Path<String>,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught500>,
) -> api::Reply {
    let home = s.home.clone();
    api::db(s,move|db|{
        api::chat_project_path(db,&home,&project)?;
        let name=body["name"].as_str().unwrap_or("");
        if name.is_empty() || body["type"].as_str().unwrap_or("").is_empty(){return Err(api::bad("name and type required"));}
        db.execute("INSERT INTO slash_recents VALUES(?,?,?) ON CONFLICT(project,name) DO UPDATE SET used=excluded.used",rusqlite::params![project,name,jiff::Timestamp::now().as_millisecond()])?;
        Ok(api::ok(json!({"recorded":true})))
    }).await
}
