use crate::{storage, Server};
use axum::{
    extract::{Path, Request, State},
    http::{StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub type Reply = std::result::Result<Json<Value>, Failure>;
#[derive(Debug)]
pub struct Failure(pub(crate) StatusCode, pub(crate) String);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"ok":false,"error":self.1}))).into_response()
    }
}
impl From<rusqlite::Error> for Failure {
    fn from(e: rusqlite::Error) -> Self {
        // SQLite's own words, as bun:sqlite gives them, without the statement and offset rusqlite appends.
        let message = match &e {
            rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
            other => other.to_string(),
        };
        Self(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}
impl From<serde_json::Error> for Failure {
    fn from(e: serde_json::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}
pub(crate) fn bad(s: impl Into<String>) -> Failure {
    Failure(StatusCode::BAD_REQUEST, s.into())
}
pub(crate) fn missing(name: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, format!("Project not found: {name}"))
}
pub fn ok(v: Value) -> Json<Value> {
    Json(json!({"ok":true,"data":v}))
}
/// Maximum offered token length in UTF-16 code units, matching TS `tokensEqual` (`given.length > 4096`).
const MAX_TOKEN_UTF16_LEN: usize = 4096;

/// Whether `offered` matches `expected` in constant time (matching TS `src/services/token-equal.ts`).
/// Both sides are SHA-256 hashed first so differing lengths never leak, and an empty token (on
/// either side) or an offered token longer than 4096 UTF-16 code units never matches.
pub fn tokens_equal(offered: Option<&str>, expected: &str) -> bool {
    let Some(given) = offered else {
        return false;
    };
    if given.is_empty() || expected.is_empty() || given.encode_utf16().count() > MAX_TOKEN_UTF16_LEN
    {
        return false;
    }
    let a: [u8; 32] = Sha256::digest(given.as_bytes()).into();
    let b: [u8; 32] = Sha256::digest(expected.as_bytes()).into();
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(&b) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// The access token as it stands now: a password change swaps it while the server runs, so every check reads it afresh.
#[derive(Clone)]
pub struct LiveToken(std::sync::Arc<std::sync::RwLock<String>>);
impl LiveToken {
    pub fn new(token: String) -> Self {
        Self(std::sync::Arc::new(std::sync::RwLock::new(token)))
    }
    pub fn get(&self) -> String {
        self.0.read().unwrap().clone()
    }
    pub fn set(&self, token: String) {
        *self.0.write().unwrap() = token;
    }
    /// True when no token is configured (empty).
    pub fn is_empty(&self) -> bool {
        self.0.read().unwrap().is_empty()
    }
    /// True when `offered` matches the configured token (constant-time; empty tokens never match).
    pub fn is(&self, offered: Option<&str>) -> bool {
        let expected = self.0.read().unwrap();
        tokens_equal(offered, expected.as_str())
    }
}
pub async fn protect(State(s): State<Server>, req: Request, next: Next) -> Response {
    let path=req.uri().path();
    let query=axum::extract::Query::<std::collections::HashMap<String,String>>::try_from_uri(req.uri()).ok();
    let get=req.method()==axum::http::Method::GET;
    let media=path.strip_prefix("/api/card-files/").is_some_and(crate::card_files::valid_id) || path=="/api/system/resources/stream" || path.starts_with("/api/system/app-icon/") || matches!(path,"/api/fs/raw"|"/api/fs/transcode") || (path.starts_with("/api/project/") && (path.ends_with("/files/raw") || path.ends_with("/files/transcode")));
    let stream_token=get && media && s.token.is(query.as_ref().and_then(|q|q.get("token")).map(String::as_str));
    let ticket_route=path=="/api/fs/raw" || (path.starts_with("/api/project/") && (path.ends_with("/files/raw")||path.ends_with("/files/download/zip")));
    let ticket=get && ticket_route && query.as_ref().and_then(|q|q.get("dl_token")).is_some_and(|v|s.downloads.valid(v));
    let export_ticket=path.strip_prefix("/api/db/grid-export/").is_some_and(crate::database::valid_export_ticket);
    let wb_ticket=get && path.strip_prefix("/api/web-browser/download/").is_some_and(|t|crate::web_browser::is_download_ticket(&s, t));
    if !stream_token && !ticket && !export_ticket && !wb_ticket && !s.token.is(req
        .headers()
        .get("Authorization")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer ")))
        && auth_enabled(&s).await
    {
        return Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    next.run(req).await
}
pub(crate) async fn db<T: Send + 'static>(
    s: Server,
    action: impl FnOnce(&mut rusqlite::Connection) -> std::result::Result<T, Failure> + Send + 'static,
) -> std::result::Result<T, Failure> {
    tokio::task::spawn_blocking(move || {
        let mut conn = storage::open_db_file(&s.home, &s.db_file, Some(s.db_id))
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        action(&mut conn)
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}
pub async fn list(State(s): State<Server>) -> Reply {
    db(s, |c| {
        let mut st = c.prepare("SELECT name,path,color,image FROM projects ORDER BY sort_order,rowid")?;
        let rows = st
            .query_map([], |r| {
                let mut v = json!({"name":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?});
                if let Some(c) = r.get::<_, Option<String>>(2)?.filter(|c| !c.is_empty()) {
                    v["color"] = json!(c);
                }
                if let Some(i) = r.get::<_, Option<String>>(3)? {
                    v["image"] = json!(i);
                }
                Ok(v)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ok(json!(rows)))
    })
    .await
}
pub async fn add(
    State(s): State<Server>,
    crate::body::Body(v, _): crate::body::Body<Value, crate::body::Caught400>,
) -> std::result::Result<(StatusCode, Json<Value>), Failure> {
    let sender = s.events.clone();
    let home = s.home.clone();
    let live = s.chats.clone();
    db(s,move|c|{
        let p=v["path"].as_str().filter(|x|!x.is_empty()).ok_or_else(||bad("Missing required field: path"))?;
        let p=std::path::absolute(p).map_err(|e|bad(e.to_string()))?;
        if !p.exists(){return Err(bad(format!("Path does not exist: {}",p.display())));}
        let name=v["name"].as_str().or_else(||p.file_name().and_then(|v|v.to_str())).ok_or_else(||bad("Missing project name"))?;
        crate::basic::projects::reserved(name)?;
        let path=p.to_string_lossy();
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (sql,k,msg) in [("SELECT 1 FROM projects WHERE name=?1",name,format!("Project \"{name}\" already exists")),("SELECT 1 FROM projects WHERE path=?1",path.as_ref(),format!("Path \"{path}\" already registered"))]{
            if tx.prepare(sql)?.exists([k])?{return Err(bad(msg));}
        }
        tx.execute("INSERT INTO projects(name,path,sort_order) SELECT ?1,?2,coalesce(max(sort_order),-1)+1 FROM projects",params![name,path])?;
        for (order,(tag,color)) in [("Todo","#22c55e"),("In Progress","#3b82f6"),("Review","#f59e0b"),("Done","#8b5cf6")].iter().enumerate(){
            tx.execute("INSERT INTO project_tags(project,name,color,position) VALUES(?1,?2,?3,?4)",params![name,tag,color,order as i64])?;
        }
        // A schedule's chats in this folder from before it was a project join it (`chat::internal::rehome`).
        let moved=crate::chat::internal::rehome(&tx,name,&path,&home)?;
        tx.commit()?;
        live.rehome(&moved,name,&path);
        let _=sender.send(json!({"type":"projects:changed"}).to_string());
        Ok((StatusCode::CREATED,ok(json!({"path":path,"name":name}))))
    }).await
}
pub async fn workspace(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s, move |c| {
        if !c
            .prepare("SELECT 1 FROM projects WHERE name=?1")?
            .exists([&name])?
        {
            return Err(missing(&name));
        }
        let row = c
            .query_row(
                "SELECT layout,updated FROM workspace WHERE project=?1",
                [name],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(ok(match row {
            Some((raw, at)) => {
                json!({"layout":serde_json::from_str::<Value>(&raw)?,"updatedAt":at})
            }
            None => Value::Null,
        }))
    })
    .await
}
pub async fn save_workspace(
    State(s): State<Server>,
    Path(name): Path<String>,
    crate::body::Body(v, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    db(s,move|c|{
        if !c.prepare("SELECT 1 FROM projects WHERE name=?1")?.exists([&name])?{return Err(missing(&name));}
        let layout=v.get("layout").filter(|x|!x.is_null()).ok_or_else(||bad("Missing layout"))?;
        let at:String=c.query_row("INSERT INTO workspace VALUES(?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(project) DO UPDATE SET layout=excluded.layout,updated=excluded.updated RETURNING updated",params![name,layout.to_string()],|r|r.get(0))?;
        Ok(ok(json!({"updatedAt":at})))
    }).await
}
pub async fn setting(State(s): State<Server>, Path(key): Path<String>) -> Reply {
    db(s, move |c| {
        let (k, default) = match key.as_str() {
            "ui-prefs" => ("ui_prefs", json!({})),
            "theme" => ("theme", json!({"style":"aurora","mode":"system"})),
            "themes" => ("themes", json!([])),
            "keybindings" => ("keybindings", json!({})),
            _ => return Err(Failure(StatusCode::NOT_FOUND, "Unknown setting".into())),
        };
        let raw: Option<String> = c
            .query_row("SELECT value FROM settings WHERE key=?1", [k], |r| r.get(0))
            .optional()?;
        let v = match raw {
            Some(r) => serde_json::from_str(&r)?,
            None => default,
        };
        Ok(ok(if k == "theme" { json!({"theme":v}) } else { v }))
    })
    .await
}
/// What `/ws/global` does with one receive from the event broadcast.
#[derive(Debug, PartialEq)]
enum GlobalFrame {
    Send(String),
    /// Nothing to send now: a lag whose resync is owed (`LagResync::due_at`).
    Wait,
    End,
}

/// A socket that falls behind the broadcast (`Lagged`: more than its capacity queued while this loop was busy, as
/// in a burst of card and attention events) used to be closed. The browser then reconnected and its `global_ready`
/// re-read every store at once, the Assistant's cards included, several times a minute (ppm/161). The socket is
/// kept instead, and since events were dropped the tab is sent `global_ready`, which is what makes it read
/// everything again. Only a closed broadcast (the server going away) ends it.
fn global_frame(
    event: Result<String, tokio::sync::broadcast::error::RecvError>,
    resync: &mut LagResync,
    now: tokio::time::Instant,
) -> GlobalFrame {
    match event {
        Ok(text) => GlobalFrame::Send(text),
        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => match resync.lagged(missed, now) {
            Some(frame) => GlobalFrame::Send(frame),
            None => GlobalFrame::Wait,
        },
        Err(tokio::sync::broadcast::error::RecvError::Closed) => GlobalFrame::End,
    }
}

/// The least time between two lag resyncs of one socket: each makes the tab read every store again.
const LAG_RESYNC_GAP: std::time::Duration = std::time::Duration::from_secs(2);

/// One socket's resyncs after lags. A flood lags a socket over and over, and a `global_ready` for each would have
/// the tab read every store again each time. One goes out at once; a lag within `LAG_RESYNC_GAP` of it is owed
/// one more, sent when the gap ends (`due_at`), so the last events dropped are never left unread.
#[derive(Default)]
struct LagResync {
    sent_at: Option<tokio::time::Instant>,
    /// Events dropped since the last resync went out; non-zero means one is owed.
    missed: u64,
}

impl LagResync {
    /// A lag of `missed` events: the frame to send now, or `None` when one is owed instead.
    fn lagged(&mut self, missed: u64, now: tokio::time::Instant) -> Option<String> {
        self.missed += missed;
        if self.sent_at.is_some_and(|at| now.duration_since(at) < LAG_RESYNC_GAP) { return None; }
        Some(self.send(now))
    }
    /// When the owed resync may go out, if one is owed.
    fn due_at(&self) -> Option<tokio::time::Instant> {
        if self.missed == 0 { return None; }
        Some(self.sent_at.map_or_else(tokio::time::Instant::now, |at| at + LAG_RESYNC_GAP))
    }
    fn send(&mut self, now: tokio::time::Instant) -> String {
        log_warn!("ws-global", "/ws/global fell {} events behind: kept open, global_ready sent to resync", self.missed);
        self.missed = 0;
        self.sent_at = Some(now);
        global_ready_frame()
    }
}

/// The first frame of every `/ws/global` socket. It carries the server's version, as `ws/global.ts` does, so a
/// page left open across an upgrade can tell it runs an older bundle (`src/web/lib/stale-web-version.ts`).
fn global_ready_frame() -> String {
    json!({"type":"global_ready","version":crate::ops::upgrade::VERSION}).to_string()
}
fn valid_ui_pref(key: &str, v: &Value) -> Option<bool> {
    let valid = match key {
        "wordWrap"
        | "inlineBlame"
        | "gutterChanges"
        | "diffSideBySide"
        | "designWindows"
        | "tabWrap"
        | "sidebarCollapsed"
        | "remoteDesktopStatsVisible"
        | "remoteDesktopWarningDismissed"
        | "keepScreenAwake"
        | "escapeStopsTurn"
        | "railClassic"
        | "jiraEnabled" => v.is_boolean(),
        // Where the user moved rail items (`src/web/lib/rail/rail-model.ts`): item id → place.
        "railPlacements" => v.as_object().is_some_and(|m| {
            m.len() <= 200
                && m.iter().all(|(id, at)| {
                    !id.is_empty()
                        && id.encode_utf16().count() <= 200
                        && matches!(at.as_str(), Some("rail" | "more" | "hidden"))
                })
        }),
        // BETA/NEW tags already opened (`src/web/lib/feature-badges.ts`). Ids are not checked
        // against a list: the web build owns them and drops ids it does not know on read.
        "seenFeatureBadges" => v.as_array().is_some_and(|a| {
            a.len() <= 50
                && a.iter()
                    .all(|s| s.as_str().is_some_and(|t| !t.is_empty() && t.encode_utf16().count() <= 64))
        }),
        "mcpSignInDismissed" => v.as_array().is_some_and(|a| {
            a.len() <= 200
                && a.iter()
                    .all(|s| s.as_str().is_some_and(|t| t.encode_utf16().count() <= 200))
        }),
        "sidebarWidth" => v
            .as_f64()
            .is_some_and(|n| n.is_finite() && (200.0..=600.0).contains(&n)),
        "gitStatusViewMode" | "chatHistoryViewMode" => {
            matches!(v.as_str(), Some("flat" | "tree"))
        }
        "editorTabStyle" => matches!(v.as_str(), Some("default" | "boxed" | "pill")),
        "sidebarActiveTab" => v.is_string(),
        "sidebarTabOrder" => v
            .as_array()
            .is_some_and(|a| a.len() <= 50 && a.iter().all(Value::is_string)),
        "explorerSkin" => matches!(v.as_str(), Some("auto" | "windows" | "macos")),
        "projectSortMode" => matches!(v.as_str(), Some("recent" | "priority" | "name")),
        "recentOpen" => v.as_object().is_some_and(|m| {
            m.values()
                .all(|t| t.as_f64().is_some_and(f64::is_finite))
        }),
        "dbExplorer" => {
            let is_id = |x: &Value| {
                x.as_f64()
                    .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && n > 0.0)
            };
            let is_text = |x: &Value| {
                x.as_str()
                    .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 300)
            };
            let is_kind = |x: &Value| {
                matches!(
                    x.as_str(),
                    Some("table" | "view" | "matview" | "function" | "procedure" | "trigger" | "sequence")
                )
            };
            let within = |raw: Option<&Value>, keep: &dyn Fn(&Value) -> bool, cap: usize| {
                raw.and_then(Value::as_array)
                    .is_some_and(|a| a.len() <= cap && a.iter().all(keep))
            };
            v.as_object().is_some_and(|m| {
                within(m.get("opened"), &is_id, 200)
                    && within(m.get("expandedConns"), &is_id, 200)
                    && within(m.get("collapsedFolders"), &is_text, 200)
                    && within(m.get("emptyFolders"), &is_text, 200)
                    && within(m.get("openGroups"), &is_kind, 7)
                    && within(m.get("expandedObjects"), &is_text, 500)
            })
        }
        "dbLookupDescriptions" => v.as_object().is_some_and(|m| {
            m.len() <= 500
                && m.iter().all(|(k, val)| {
                    !k.is_empty()
                        && k.encode_utf16().count() <= 1000
                        && val
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 300)
                })
        }),
        "unlinkedSessions" => v.as_object().is_some_and(|m| {
            m.len() <= 300
                && m.values().all(|c| {
                    c.as_object().is_some_and(|cm| {
                        cm.len() <= 200
                            && cm
                                .values()
                                .all(|t| t.as_f64().is_some_and(f64::is_finite))
                    })
                })
        }),
        _ => return None,
    };
    Some(valid)
}

pub async fn prefs(State(s): State<Server>, body: axum::body::Bytes) -> Reply {
    let mut parsed = crate::body::parse_or_failure(&body, StatusCode::BAD_REQUEST)?;
    // `Object.entries` of an array, a number or a string yields no preference the handler knows.
    if !parsed.is_object() && !parsed.is_null() {
        parsed = json!({});
    }
    let Some(map) = parsed.as_object() else {
        return Err(bad("Body must be a JSON object"));
    };
    let entries: Vec<(String, Value)> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let has_feature_pref = map.contains_key("gutterChanges");
    // Written on every sidebar drag, UI prefs announce nothing, except the ones another device or the PPM Assistant
    // must see live: the open pages read the prefs again on `settings:changed {section: "ui-prefs"}`.
    let announces = map.contains_key("escapeStopsTurn");
    let events = s.events.clone();
    db(s, move |c| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key='ui_prefs'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let mut current: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        if !current.is_object() {
            current = json!({});
        }
        for (k, val) in entries {
            let Some(is_valid) = valid_ui_pref(&k, &val) else {
                continue;
            };
            if !is_valid {
                return Err(bad(format!("Invalid value for \"{k}\"")));
            }
            if k == "recentOpen" {
                let mut merged = serde_json::Map::new();
                if let Some(stored) = current.get("recentOpen").and_then(Value::as_object) {
                    for (name, at) in stored {
                        if at.is_number() {
                            merged.insert(name.clone(), at.clone());
                        }
                    }
                }
                if let Some(incoming) = val.as_object() {
                    for (name, at) in incoming {
                        let prev = merged
                            .get(name)
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let next = at.as_f64().unwrap_or(0.0);
                        if next > prev || !merged.contains_key(name) {
                            merged.insert(name.clone(), if next >= prev { at.clone() } else { json!(prev) });
                        }
                    }
                }
                current["recentOpen"] = Value::Object(merged);
            } else if k == "seenFeatureBadges" {
                // A tag once seen stays seen: a device that loaded before another opened a
                // feature sends its older, shorter list, which must not bring the tag back.
                let mut seen: Vec<Value> = current
                    .get("seenFeatureBadges")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|x| x.is_string()).cloned().collect())
                    .unwrap_or_default();
                for id in val.as_array().into_iter().flatten() {
                    if !seen.contains(id) {
                        seen.push(id.clone());
                    }
                }
                // Over the cap, the oldest go: a tag added by a later build must still be markable.
                if seen.len() > 50 {
                    let extra = seen.len() - 50;
                    seen.drain(..extra);
                }
                current["seenFeatureBadges"] = Value::Array(seen);
            } else {
                current[k] = val;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('ui_prefs',?1)",
            [current.to_string()],
        )?;
        tx.commit()?;
        if has_feature_pref && crate::bootstrap::choices::settle_decided_in_settings(c)? {
            let _ = events.send(json!({"type":"feature-intros:changed","change":"settings"}).to_string());
        }
        if announces {
            let _ = events.send(json!({"type":"settings:changed","section":"ui-prefs"}).to_string());
        }
        Ok(ok(current))
    })
    .await
}

/// The token a socket offered: the first `token` in the query, as `URLSearchParams.get` takes it.
pub fn first_token(query: Option<&str>) -> Option<String> {
    query.and_then(|q| url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "token").map(|(_, v)| v.into_owned()))
}

/// `auth.enabled` in the settings row of an already-open database; a missing or unreadable value means on.
pub fn auth_enabled_in(db: &rusqlite::Connection) -> bool {
    crate::bootstrap::choices::read(db, "auth")
        .ok()
        .and_then(|v| v["enabled"].as_bool())
        .unwrap_or(true)
}

/// `auth.enabled` in the settings; a missing or unreadable value means on.
pub async fn auth_enabled(s: &Server) -> bool {
    db(s.clone(), |db| Ok(auth_enabled_in(db)))
        .await
        .unwrap_or(true)
}

/// The one decision on who may upgrade a socket (the reference's `isWsUpgradeAuthorized`): the first
/// offered token is the right one, or authentication is switched off. `ws_guard` and every upgrade
/// handler ask this, so a handler never reads the query a second way (a map keeps the last token).
pub async fn ws_authorized(s: &Server, query: Option<&str>) -> bool {
    s.token.is(first_token(query).as_deref()) || !auth_enabled(s).await
}

/// Same decision for a handler that has already read `auth.enabled` for its own checks.
pub fn ws_token_ok(s: &Server, query: Option<&str>, auth_enabled: bool) -> bool {
    !auth_enabled || s.token.is(first_token(query).as_deref())
}

/// A socket path asked without a real upgrade. Taking `Result<WebSocketUpgrade, _>` keeps axum's own
/// 400 ("Connection header did not include 'upgrade'") from running ahead of the handler's checks.
pub type MaybeUpgrade = Result<axum::extract::WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>;

/// The reference's `upgradeFailed`: a plain 400 once the handler's own refusals have had their say.
pub fn upgrade_of(ws: MaybeUpgrade) -> Result<axum::extract::WebSocketUpgrade, Response> {
    ws.map_err(|_| (StatusCode::BAD_REQUEST, "WebSocket upgrade failed").into_response())
}

/// TS `projectPathFor` (a registered project's folder, the Assistant's work folder for its own project) and what ownership reads
/// from the database: the Codex sessions folders the session may live in (`codexSessionsDirs`).
async fn agent_context(s: &Server, name: String, session: String) -> (Option<String>, crate::agent_transcript::Ctx) {
    let home = s.home.clone();
    let assistant = (name == crate::assistant::sessions::PROJECT).then(|| assistant_work_dir(&s.home).to_string_lossy().into_owned());
    let (path, codex_dirs, recorded_project_path, worktree) = db(s.clone(), move |c| {
        let path = match assistant { Some(p) => Some(p), None => project_path(c, &name).ok() };
        let recorded: Option<String> = c
            .query_row(
                &format!("SELECT p.path FROM chat_sessions s JOIN projects p ON p.name=s.project WHERE s.id IN {}", crate::basic::sessions::ALIASES_OF_P1),
                [&session],
                |r| r.get(0),
            )
            .ok();
        let worktree = crate::chat::session_worktree::get(c, &session).ok().flatten().map(|(_, r)| r);
        Ok((path, crate::chat::codex_history::sessions_dirs(c, &session), recorded, worktree))
    })
    .await
    .unwrap_or_default();
    (path, crate::agent_transcript::Ctx { codex_dirs, home: home.to_path_buf(), recorded_project_path, worktree })
}

pub async fn socket(
    State(s): State<Server>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: MaybeUpgrade,
) -> Response {
    use axum::extract::ws::Message;

    if !ws_authorized(&s, raw.as_deref()).await {
        return Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let ws = match upgrade_of(ws) { Ok(w) => w, Err(r) => return r };
    // The browser tab, the same per-tab id its chat sockets carry: a manager's `open_for_user` reaches the tab the user
    // answered from (`globalSocketData`). A routing hint, never a credential.
    let client_id=crate::assistant::open_for_user::client_id_from(raw.as_deref().and_then(|q|q.split('&').find_map(|kv|kv.strip_prefix("clientId="))));
    ws.on_upgrade(move|mut ws|async move{
        let mut events=s.events.subscribe();
        let (direct_tx,mut direct)=tokio::sync::mpsc::unbounded_channel::<String>();
        let registered=client_id.clone().map(|id|s.open_for_user.globals.register(id,first_token(raw.as_deref()),direct_tx));
        let mut watch:Option<(String,std::sync::Arc<crate::files::watch::Subscription>)>=None;
        // Logs live tail: this socket's own cursor, polled once a second while it is subscribed.
        let mut tail:Option<crate::logs::live::Tail>=None;
        let mut tail_tick=tokio::time::interval(std::time::Duration::from_secs(1));
        tail_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Agent-transcript and running-agents subscriptions (`agent-transcript-hub.ts`), woken every 250 ms.
        let mut agents=crate::agent_transcript::Subs::default();
        let mut agents_tick=tokio::time::interval(std::time::Duration::from_millis(250));
        agents_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut auth_seen:Option<(bool,std::time::Instant)>=None;
        let mut resync=LagResync::default();
        if ws.send(Message::Text(global_ready_frame().into())).await.is_err(){return;}
        'socket: loop{tokio::select!{
            _=agents_tick.tick(), if !agents.is_empty() => {
                // The reference re-checks the socket's token before every push (`tokenStillValid`); a stale one
                // drops every subscription the socket holds.
                if !s.token.is(first_token(raw.as_deref()).as_deref()) {
                    let on=match auth_seen { Some((on,at)) if at.elapsed()<std::time::Duration::from_secs(1) => on, _ => {
                        let on=auth_enabled(&s).await; auth_seen=Some((on,std::time::Instant::now())); on } };
                    if on { agents=Default::default(); continue; }
                }
                let mut taken=std::mem::take(&mut agents);
                let Ok((back,frames))=tokio::task::spawn_blocking(move||{let f=crate::agent_transcript::tick(&mut taken);(taken,f)}).await else { continue };
                agents=back;
                for f in frames { if ws.send(Message::Text(f.into())).await.is_err(){break 'socket;} }
            },
            event=events.recv()=>match global_frame(event,&mut resync,tokio::time::Instant::now()){GlobalFrame::Send(text)=>{if ws.send(Message::Text(text.into())).await.is_err(){break;}},GlobalFrame::Wait=>{},GlobalFrame::End=>break},
            // The resync a lag within `LAG_RESYNC_GAP` of the last one is owed.
            _=tokio::time::sleep_until(resync.due_at().unwrap_or_else(tokio::time::Instant::now)), if resync.due_at().is_some() => {
                let frame=resync.send(tokio::time::Instant::now());
                if ws.send(Message::Text(frame.into())).await.is_err(){break;}
            },
            // A request meant for this tab alone (`sendToGlobalClient`); its token was checked when it was sent.
            Some(text)=direct.recv(), if registered.is_some() => if ws.send(Message::Text(text.into())).await.is_err(){break;},
            _=tail_tick.tick(), if tail.is_some() => {
                // `/ws/global` checks its token at upgrade only: check again before every push.
                if !s.token.is(first_token(raw.as_deref()).as_deref()) { tail=None; continue; }
                let line=match tail.as_mut(){Some(t)=>t.poll(&s).await,None=>None};
                if let Some(text)=line { if ws.send(Message::Text(text.into())).await.is_err(){break;} }
            },
            msg=ws.recv()=>match msg{Some(Ok(Message::Text(t)))=>{if let Ok(msg)=serde_json::from_str::<Value>(&t) {
                    match msg["type"].as_str() {
                        Some("presence:input") => s.presence.record(),
                        // A tab answering a manager's `open_for_user`: settles only a request sent to this very tab, and only
                        // while its token is still the current one.
                        Some(crate::assistant::open_for_user::USER_OPEN_RESULT_EVENT) => {
                            if s.token.is(first_token(raw.as_deref()).as_deref()) || !auth_enabled(&s).await {
                                s.open_for_user.broker.settle(client_id.as_deref(), &msg);
                            }
                        },
                        Some("watch") => {
                            let name=msg["projectName"].as_str().unwrap_or("");
                            if watch.as_ref().map(|(current,_)| current.as_str()) != Some(name) {
                                watch=None;
                                if !name.is_empty() {
                                    if let Ok(handle)=crate::files::watch::subscribe(s.clone(),name.to_owned()).await {
                                        watch=Some((name.to_owned(),handle));
                                    }
                                }
                            }
                        },
                        Some("logs:subscribe") => if !s.minimal_mode && tail.is_none() && s.token.is(first_token(raw.as_deref()).as_deref()) {
                            // The first look only takes the current ends, so the first push is what comes after.
                            let mut t=crate::logs::live::Tail::new();
                            t.poll(&s).await;
                            tail=Some(t);
                            tail_tick.reset();
                        },
                        Some("logs:unsubscribe") => tail=None,
                        Some("ping") => if ws.send(Message::Text(json!({"type":"pong"}).to_string().into())).await.is_err(){break;},
                        Some(t) if t.starts_with("agent-transcript:") || t.starts_with("agent-activity:") => {
                            let frames=match crate::agent_transcript::message(&mut agents,&msg) {
                                Err(frames) => frames,
                                Ok(None) => Vec::new(),
                                Ok(Some(ask)) => {
                                    let (path,ctx)=agent_context(&s,ask.project_name.clone(),ask.session_id.clone()).await;
                                    let mut taken=std::mem::take(&mut agents);
                                    match tokio::task::spawn_blocking(move||{let f=crate::agent_transcript::subscribe(&mut taken,ask,path,ctx);(taken,f)}).await {
                                        Ok((back,frames)) => { agents=back; frames },
                                        Err(_) => Vec::new(),
                                    }
                                }
                            };
                            for f in frames { if ws.send(Message::Text(f.into())).await.is_err(){break 'socket;} }
                        },
                        _=>()
                    }
                }},Some(Ok(Message::Close(_)))|Some(Err(_))|None=>break,_=>()}
        }}
        if let Some(id)=registered { s.open_for_user.globals.unregister(id); }
    })
}

pub async fn tags(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s,move |c|{
        let path=project_path(c,&name)?;
        let mut query=c.prepare("SELECT id,name,color,position FROM project_tags WHERE project=?1 ORDER BY position,id")?;
        let tags=query.query_map([&name],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"projectPath":path,"name":crate::basic::tags::value_json(r.get(1)?),"color":crate::basic::tags::value_json(r.get(2)?),"sortOrder":crate::basic::tags::value_json(r.get(3)?)})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut counts=serde_json::Map::new();
        let mut per=c.prepare("SELECT tag_id,count(*) FROM session_tags WHERE project=?1 GROUP BY tag_id")?;
        for row in per.query_map([&name],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?{let (tag,n)=row?;counts.insert(tag.to_string(),json!(n));}
        let default:Option<i64>=c.query_row("SELECT default_tag_id FROM projects WHERE name=?1",[&name],|r|r.get(0))?;
        Ok(ok(json!({"tags":tags,"counts":counts,"defaultTagId":default})))
    }).await
}

pub(crate) fn project_path(c: &rusqlite::Connection, name: &str) -> std::result::Result<String, Failure> {
    c.query_row("SELECT path FROM projects WHERE name=?1", [name], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or_else(|| missing(name))
}

pub(crate) fn assistant_work_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join("assistant/ppm")
}

/// Resolves a project's folder for `/api/project/:name/chat/*` routes only: the virtual
/// `__assistant__` project maps to `<home>/assistant/ppm` here and nowhere else.
pub(crate) fn chat_project_path(
    c: &rusqlite::Connection,
    home: &std::path::Path,
    name: &str,
) -> std::result::Result<String, Failure> {
    if name == crate::assistant::sessions::PROJECT {
        let dir = assistant_work_dir(home);
        std::fs::create_dir_all(&dir)
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(dir.to_string_lossy().into_owned());
    }
    project_path(c, name)
}

fn repos_for_registered_path(
    path: &str,
    before_walk: impl FnOnce(),
) -> std::result::Result<Value, Failure> {
    let canonical = match std::fs::canonicalize(path) {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"root":path,"rootIsRepo":false,"repos":[]}));
        }
        Err(e) => return Err(bad(e.to_string())),
    };
    if canonical.components().any(|p| p.as_os_str() == ".ppm") {
        return Err(Failure(StatusCode::FORBIDDEN, "Private directory".into()));
    }
    before_walk();
    Ok(crate::git_repos::list_with_display(
        &canonical,
        std::path::Path::new(path),
    ))
}

pub async fn repos(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    db(s, move |c| {
        let path = project_path(c, &name)?;
        Ok(ok(repos_for_registered_path(&path, || {})?))
    })
    .await
}

#[cfg(all(test, unix))]
mod repos_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn repos_preserves_registered_symlink_path_while_confining_canonical_ppm_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let real_root = tmp.path().join("real-root");
        // A repository as git counts one: HEAD, objects and refs (`git_repos::is_git_repo`).
        for part in ["objects", "refs"] {
            std::fs::create_dir_all(real_root.join("child/.git").join(part)).unwrap();
        }
        std::fs::write(real_root.join("child/.git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let link_root = tmp.path().join("link-root");
        symlink(&real_root, &link_root).unwrap();

        let ppm_target = tmp.path().join(".ppm/secret");
        // A repository as git counts one: HEAD, objects and refs (`git_repos::is_git_repo`).
        for part in ["objects", "refs"] {
            std::fs::create_dir_all(ppm_target.join("leaked/.git").join(part)).unwrap();
        }
        std::fs::write(ppm_target.join("leaked/.git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let ppm_link = tmp.path().join("innocent-link");
        symlink(&ppm_target, &ppm_link).unwrap();

        let server = crate::test_server(tmp.path());
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('linked',?1,0)",
                [link_root.to_string_lossy().as_ref()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('priv',?1,1)",
                [ppm_link.to_string_lossy().as_ref()],
            )
            .unwrap();
        }

        let Json(body) = repos(State(server.clone()), Path("linked".into())).await.unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["data"]["root"], link_root.to_string_lossy().as_ref());
        assert_eq!(body["data"]["rootIsRepo"], false);
        assert_eq!(body["data"]["repos"][0]["relative"], "child");
        assert_eq!(
            body["data"]["repos"][0]["path"],
            link_root.join("child").to_string_lossy().as_ref()
        );

        let err = repos(State(server.clone()), Path("priv".into())).await.unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // Retargeting the registered symlink to `.ppm/secret` between validation and the walk
        // MUST still walk the validated canonical target (`real_root`), never the swapped target,
        // while projecting relative entries onto the registered spelling.
        let swapped = repos_for_registered_path(link_root.to_str().unwrap(), || {
            std::fs::remove_file(&link_root).unwrap();
            symlink(&ppm_target, &link_root).unwrap();
        })
        .unwrap();
        assert_eq!(swapped["root"], link_root.to_string_lossy().as_ref());
        let rows = swapped["repos"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["relative"], "child");
        assert_eq!(rows[0]["path"], link_root.join("child").to_string_lossy().as_ref());

        // Subsequent request after the retarget fails validation with 403.
        let after = repos(State(server), Path("linked".into())).await.unwrap_err();
        assert_eq!(after.0, StatusCode::FORBIDDEN);
    }
}

// Until a manager is assigned or Tasks explicitly enabled, project task lists stay disabled.

#[cfg(test)]
mod ui_prefs_tests {
    use super::*;

    async fn put(server: &Server, body: Value) -> Value {
        let Json(answer) = prefs(State(server.clone()), axum::body::Bytes::from(body.to_string())).await.expect("PUT ui-prefs");
        answer
    }

    /// TS ded6733d1 (`mergeRecentOpen`): each device sends the whole `recentOpen` map it read when it loaded,
    /// so a stale map must not erase what another device opened since. The newest time per project is kept.
    #[tokio::test]
    async fn recent_open_keeps_every_devices_newest_open_time() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        put(&server, json!({"recentOpen": {"ppm": 200, "nesku": 300, "velox": 100}})).await;
        let answer = put(&server, json!({"recentOpen": {"ppm": 150, "velox": 400, "nxsys-workspace": 250}})).await;
        let want = json!({"ppm": 200, "nesku": 300, "velox": 400, "nxsys-workspace": 250});
        assert_eq!(answer["data"]["recentOpen"], want);
        let Json(stored) = setting(State(server.clone()), Path("ui-prefs".into())).await.expect("GET ui-prefs");
        assert_eq!(stored["data"]["recentOpen"], want, "the stored map, read back");
        // Another preference written alone leaves the merged map as it was.
        let answer = put(&server, json!({"projectSortMode": "recent"})).await;
        assert_eq!(answer["data"]["recentOpen"], want);
    }

    /// p164: a seen BETA/NEW tag is never unseen by a device that sends an older list.
    #[tokio::test]
    async fn seen_feature_badges_only_grow() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        put(&server, json!({"seenFeatureBadges": ["assistant", "web-browser"]})).await;
        let answer = put(&server, json!({"seenFeatureBadges": ["assistant", "android"]})).await;
        assert_eq!(answer["data"]["seenFeatureBadges"], json!(["assistant", "web-browser", "android"]));
    }

    /// "Escape stops the AI" is a server pref: stored, read back, validated as a boolean, and announced to the open
    /// pages (`settings:changed {section: "ui-prefs"}`) — an ordinary pref announces nothing.
    #[tokio::test]
    async fn escape_stops_turn_round_trips_and_is_the_pref_that_announces() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let mut rx = server.events.subscribe();
        let answer = put(&server, json!({"escapeStopsTurn": false})).await;
        assert_eq!(answer["data"]["escapeStopsTurn"], json!(false));
        let Json(stored) = setting(State(server.clone()), Path("ui-prefs".into())).await.expect("GET ui-prefs");
        assert_eq!(stored["data"]["escapeStopsTurn"], json!(false), "read back from the server");
        let event: Value = serde_json::from_str(&rx.try_recv().expect("the write is announced")).unwrap();
        assert_eq!(event, json!({"type": "settings:changed", "section": "ui-prefs"}));
        // An ordinary pref, a sidebar drag say, announces nothing.
        put(&server, json!({"sidebarWidth": 300})).await;
        assert!(rx.try_recv().is_err(), "a sidebar drag must not announce");
        // And the pref is a boolean.
        assert_eq!(valid_ui_pref("escapeStopsTurn", &json!(true)), Some(true));
        assert_eq!(valid_ui_pref("escapeStopsTurn", &json!("off")), Some(false));
    }

    #[test]
    fn rail_prefs_validation() {
        assert_eq!(valid_ui_pref("railClassic", &json!(true)), Some(true));
        assert_eq!(valid_ui_pref("railClassic", &json!("yes")), Some(false));
        assert_eq!(valid_ui_pref("railPlacements", &json!({})), Some(true));
        assert_eq!(valid_ui_pref("railPlacements", &json!({"journal": "rail", "w:logs": "hidden", "git": "more"})), Some(true));
        assert_eq!(valid_ui_pref("railPlacements", &json!({"journal": "pinned"})), Some(false));
        assert_eq!(valid_ui_pref("railPlacements", &json!({"": "rail"})), Some(false));
        assert_eq!(valid_ui_pref("railPlacements", &json!(["journal"])), Some(false));
        let many: serde_json::Map<String, Value> = (0..201).map(|i| (format!("ext:v{i}"), json!("more"))).collect();
        assert_eq!(valid_ui_pref("railPlacements", &Value::Object(many)), Some(false));
    }

    #[tokio::test]
    async fn rail_placements_are_stored_whole() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        put(&server, json!({"railPlacements": {"journal": "rail", "w:logs": "hidden"}})).await;
        let answer = put(&server, json!({"railPlacements": {"journal": "rail"}, "railClassic": true})).await;
        // A placement moved back to its default is dropped from the map, so the new map replaces the old.
        assert_eq!(answer["data"]["railPlacements"], json!({"journal": "rail"}));
        assert_eq!(answer["data"]["railClassic"], true);
    }

    /// p164 review n1: past 50 tags the newest are kept, so a new one can still be marked seen.
    #[tokio::test]
    async fn seen_feature_badges_keep_the_newest_fifty() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let old: Vec<String> = (0..50).map(|i| format!("old{i}")).collect();
        put(&server, json!({ "seenFeatureBadges": old })).await;
        let answer = put(&server, json!({"seenFeatureBadges": ["fresh"]})).await;
        let seen = answer["data"]["seenFeatureBadges"].as_array().unwrap().clone();
        assert_eq!(seen.len(), 50);
        assert_eq!(seen.last().unwrap(), "fresh");
        assert_eq!(seen.first().unwrap(), "old1", "the oldest one is the one dropped");
    }

    #[test]
    fn seen_feature_badges_validation() {
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!(["assistant"])), Some(true));
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!([])), Some(true));
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!("assistant")), Some(false));
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!([1])), Some(false));
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!([""])), Some(false));
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!(["x".repeat(65)])), Some(false));
        let many: Vec<String> = (0..51).map(|i| format!("f{i}")).collect();
        assert_eq!(valid_ui_pref("seenFeatureBadges", &json!(many)), Some(false));
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    #[test]
    fn tokens_equal_matches_ts_constant_time_and_empty_or_oversized_rejection() {
        assert!(tokens_equal(Some("secret-token"), "secret-token"));
        assert!(!tokens_equal(Some("secret-tokeN"), "secret-token"));
        assert!(!tokens_equal(Some("secret"), "secret-token"));
        assert!(!tokens_equal(Some("secret-token-extra"), "secret-token"));
        assert!(!tokens_equal(None, "secret-token"));
        // Empty never matches on either side (even when both are empty).
        assert!(!tokens_equal(Some(""), ""));
        assert!(!tokens_equal(Some(""), "secret-token"));
        assert!(!tokens_equal(Some("secret-token"), ""));
        // Boundary: 4096 UTF-16 code units allowed, 4097 rejected.
        let at_limit = "a".repeat(4096);
        assert!(tokens_equal(Some(&at_limit), &at_limit));
        let over_limit = "a".repeat(4097);
        assert!(!tokens_equal(Some(&over_limit), &over_limit));
        // Non-BMP characters count as 2 UTF-16 code units (matching JS String.length).
        let emoji_ok = "🔑".repeat(2048);
        assert!(tokens_equal(Some(&emoji_ok), &emoji_ok));
        let emoji_over = "🔑".repeat(2049);
        assert!(!tokens_equal(Some(&emoji_over), &emoji_over));

        // LiveToken checks rotate live and report emptiness without relying on `is(Some(""))`.
        let live = LiveToken::new(String::new());
        assert!(live.is_empty());
        assert!(!live.is(Some("")));
        live.set("rotated-secret".into());
        assert!(!live.is_empty());
        assert!(live.is(Some("rotated-secret")));
        assert!(!live.is(Some("wrong")));
    }

    #[tokio::test]
    async fn a_lagged_global_socket_stays_open_and_tells_the_tab_to_resync() {
        let (tx, mut rx) = tokio::sync::broadcast::channel::<String>(2);
        for i in 0..5 { tx.send(format!("event-{i}")).unwrap(); }
        let mut lag = LagResync::default();
        let now = tokio::time::Instant::now();
        // Three events were dropped for this receiver: the socket gets global_ready, not a close.
        let GlobalFrame::Send(text) = global_frame(rx.recv().await, &mut lag, now) else { panic!("kept open, resync sent") };
        let resync: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(resync["type"], "global_ready");
        // And goes on with what is still queued.
        assert_eq!(global_frame(rx.recv().await, &mut lag, now), GlobalFrame::Send("event-3".into()));
        assert_eq!(global_frame(rx.recv().await, &mut lag, now), GlobalFrame::Send("event-4".into()));
        tx.send("event-5".into()).unwrap();
        assert_eq!(global_frame(rx.recv().await, &mut lag, now), GlobalFrame::Send("event-5".into()));
        // Only the broadcast closing ends it.
        drop(tx);
        assert_eq!(global_frame(rx.recv().await, &mut lag, now), GlobalFrame::End);
    }

    #[test]
    fn repeated_lags_send_one_global_ready_per_gap_and_never_drop_the_last() {
        let ready = |f: Option<String>| f.is_some_and(|t| serde_json::from_str::<Value>(&t).unwrap()["type"] == "global_ready");
        let t0 = tokio::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut lag = LagResync::default();
        assert_eq!(lag.due_at(), None);
        // The first lag resyncs at once.
        assert!(ready(lag.lagged(3, t0)));
        assert_eq!(lag.due_at(), None);
        // A flood: every lag inside the gap is folded into one resync, owed for the end of the gap.
        for at in [100, 400, 900, 1_500, 1_999] { assert_eq!(lag.lagged(5, ms(at)), None); }
        assert_eq!(lag.due_at(), Some(t0 + LAG_RESYNC_GAP));
        assert_eq!(lag.missed, 25);
        // The owed one goes out once, and the gap starts again from it.
        assert!(ready(Some(lag.send(ms(2_000)))));
        assert_eq!(lag.due_at(), None);
        assert_eq!(lag.lagged(1, ms(3_000)), None);
        assert_eq!(lag.due_at(), Some(ms(4_000)));
        // A lag a whole gap after the last resync goes out at once again.
        let mut quiet = LagResync::default();
        assert!(ready(quiet.lagged(1, t0)));
        assert!(ready(quiet.lagged(1, ms(2_000))));
        assert_eq!(quiet.due_at(), None);
    }

    #[test]
    fn global_ready_names_the_version_the_web_bundle_is_built_from() {
        let frame: Value = serde_json::from_str(&global_ready_frame()).unwrap();
        assert_eq!(frame["type"], "global_ready");
        // vite.config.ts builds `__PPM_WEB_VERSION__` from package.json; `upgrade.rs` tests that it equals the crate's.
        assert_eq!(frame["version"], env!("CARGO_PKG_VERSION"));
    }
}
