//! The connection routes beyond create/edit/delete: folder, export/import, duplicate, test, login, disconnect, tables, search.
use super::{
    servers::{self, Opened, Row},
    *,
};
use axum::{
    extract::Path as Param,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};

pub(super) fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"ok":false,"error":message}))).into_response()
}
fn found(db: &Connection, id: &str) -> Result<Result<Row, Response>, Failure> {
    if let Some(r) = servers::find(db, id)? {
        return Ok(Ok(r));
    }
    // A saved SQLite file has no server session: what is not built for it stays unavailable, as before.
    let file: bool = match super::sqlite_target::leading_integer(id) {
        Some(n) => db.query_row("SELECT EXISTS(SELECT 1 FROM saved_sqlite WHERE id=?1)", [n], |r| r.get(0))?,
        None => false,
    };
    Ok(Err(if file {
        refuse(StatusCode::NOT_IMPLEMENTED, "Feature unavailable in this build")
    } else {
        refuse(StatusCode::NOT_FOUND, "Connection not found")
    }))
}

/// The saved SQLite connection `id` names, for the routes that know saved connections only: `file` is none of them.
async fn saved_sqlite(s: &Server, id: &str, q: &Params) -> Result<Option<super::sqlite_target::Target>, Response> {
    if id == "file" {
        return Ok(None);
    }
    super::sqlite_target::resolve(s, id, q, false).await
}

type Pre = Result<Opened, Response>;
pub(super) async fn opened(s: &Server, id: String, database: Option<String>, is_login: bool) -> Result<Pre, Failure> {
    let state = s.clone();
    api::db(s.clone(), move |db| {
        servers::schema(db)?;
        Ok(match found(db, &id)? {
            Err(r) => Err(r),
            Ok(row) => servers::guard(&state, db, row, database.as_deref(), is_login),
        })
    })
    .await
}

pub(super) async fn folder(State(s): State<Server>, Json(body): Json<Value>) -> Result<Response, Failure> {
    api::db(s.clone(), move |db| {
        servers::schema(db)?;
        let Some(from) = body.get("from").and_then(Value::as_str).filter(|f| !f.is_empty()) else {
            return Ok(refuse(StatusCode::BAD_REQUEST, "from is required"));
        };
        let mut to: Option<String> = None;
        if !body.get("to").is_some_and(Value::is_null) {
            let Some(t) = body.get("to").and_then(Value::as_str).map(|t| t.trim()).filter(|t| !t.is_empty()) else {
                return Ok(refuse(StatusCode::BAD_REQUEST, "Give the folder a name"));
            };
            if t.encode_utf16().count() > 100 {
                return Ok(refuse(StatusCode::BAD_REQUEST, "A folder name is at most 100 characters"));
            }
            to = Some(t.to_string());
        }
        let files = db.execute("UPDATE saved_sqlite SET group_name=?1,updated_at=datetime('now') WHERE group_name=?2", params![to, from])?;
        let moved = files + servers::move_folder(db, from, to.as_deref())?;
        if moved > 0 {
            let _ = s.events.send(json!({"type":"db:connections_changed"}).to_string());
        }
        Ok((StatusCode::OK, Json(json!({"ok":true,"data":{"moved":moved}}))).into_response())
    })
    .await
}

pub(super) async fn export(State(s): State<Server>, body: Option<Json<Value>>) -> Result<Response, Failure> {
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    let state = s.clone();
    api::db(s, move |db| {
        servers::schema(db)?;
        servers::export_rows(&state, db, &body)
    })
    .await
}

pub(super) async fn import(State(s): State<Server>, Json(body): Json<Value>) -> Result<Response, Failure> {
    let state = s.clone();
    api::db(s, move |db| {
        servers::schema(db)?;
        servers::import_rows(&state, db, &body)
    })
    .await
}

pub(super) async fn duplicate(State(s): State<Server>, Param(id): Param<String>) -> Result<Response, Failure> {
    let state = s.clone();
    api::db(s, move |db| {
        servers::schema(db)?;
        if let Some(row) = servers::find(db, &id)? {
            return servers::duplicate(&state, db, row);
        }
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let file = tx
            .query_row("SELECT id,name,path,group_name,color,readonly,ai_access FROM saved_sqlite WHERE id=?1 OR name=?1 ORDER BY id=?1 DESC LIMIT 1", [&id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, i64>(5)?, r.get::<_, i64>(6)?))
            })
            .optional()?;
        let Some((original_id, name, path, group, color, readonly, ai)) = file else {
            return Ok(refuse(StatusCode::NOT_FOUND, "Connection not found"));
        };
        let mut n = 1;
        let copy = loop {
            let candidate = if n == 1 { format!("{name} (copy)") } else { format!("{name} (copy {n})") };
            if !servers::name_taken(&tx, &candidate, -1)? {
                break candidate;
            }
            n += 1;
        };
        let sort = servers::next_sort(&tx)?;
        tx.execute(
            "INSERT INTO saved_sqlite(name,path,group_name,color,readonly,ai_access,sort_order) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![copy, path, group, color, readonly, ai, sort],
        )?;
        let copy_id = tx.last_insert_rowid();
        tx.execute("INSERT INTO saved_sqlite_imports(connection_id,config) SELECT ?1,config FROM saved_sqlite_imports WHERE connection_id=?2",params![copy_id,original_id])?;
        let created = imported::file_listing(&state,&tx,saved::json_by_id(&tx, copy_id)?)?;
        tx.commit()?;
        let _ = state.events.send(json!({"type":"db:connections_changed"}).to_string());
        Ok((StatusCode::CREATED, Json(json!({"ok":true,"data":created}))).into_response())
    })
    .await
}

pub(super) async fn test_saved(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let sqlite = match saved_sqlite(&s, &id, &q).await {
        Ok(t) => t,
        Err(r) => return Ok(r),
    };
    if let Some(t) = sqlite {
        let failure = tokio::task::spawn_blocking(move || t.test_failure()).await.map_err(|e| bad(e.to_string()))?;
        return Ok(match failure {
            None => (StatusCode::OK, Json(json!({"ok":true,"data":{"ok":true}}))).into_response(),
            Some(error) => (StatusCode::OK, Json(json!({"ok":true,"data":{"ok":false,"error":error}}))).into_response(),
        });
    }
    match opened(&s, id, q.get("database").cloned(), false).await? {
        Err(r) => Ok(r),
        Ok(o) => match &o.cfg {
            Some(cfg) => Ok(servers::saved_test(cfg, o.row.readonly != 0).await),
            None => Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, "A saved connection's config could not be decrypted")),
        },
    }
}

pub(super) async fn login(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Option<Json<Value>>) -> Result<Response, Failure> {
    let body = body.map(|b| b.0).unwrap_or(Value::Object(Default::default()));
    let sqlite = match saved_sqlite(&s, &id, &Params::new()).await {
        Ok(t) => t,
        Err(r) => return Ok(r),
    };
    if sqlite.is_some() {
        // A file has no password to ask for, so only the request's own mistakes are answered.
        return Ok(if !body.as_object().is_some_and(|o| ["user", "password"].iter().all(|k| o.get(*k).is_none_or(Value::is_string))) {
            refuse(StatusCode::BAD_REQUEST, "user and password must be text")
        } else {
            refuse(StatusCode::BAD_REQUEST, "This connection saves its password: there is no login to give it")
        });
    }
    match opened(&s, id, q.get("database").cloned(), true).await? {
        Err(r) => Ok(r),
        Ok(o) => match o.saved {
            Some(cfg) => Ok(servers::login(s, o.row, body, cfg).await),
            None => Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, "A saved connection's config could not be decrypted")),
        },
    }
}

pub(super) async fn disconnect(State(s): State<Server>, Param(id): Param<String>, body: Option<Json<Value>>) -> Result<Response, Failure> {
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    let sqlite = match saved_sqlite(&s, &id, &Params::new()).await {
        Ok(t) => t,
        Err(r) => return Ok(r),
    };
    if sqlite.is_some() {
        // A file has no pool to close and no login to forget.
        return Ok((StatusCode::OK, Json(json!({"ok":true,"data":{"disconnected":true}}))).into_response());
    }
    let (response, tunnel) = api::db(s.clone(), move |db| {
        servers::schema(db)?;
        Ok(match found(db, &id)? {
            Err(r) => (r, None),
            Ok(row) => {
                let tunnel = servers::key(&s).ok().and_then(|k| servers::open(&k, &row).ok()).and_then(|c| super::ssh_tunnel::Settings::of(&c));
                (servers::disconnect(&row, &body), tunnel)
            }
        })
    })
    .await?;
    // The tunnel is down before the answer, so Disconnect means what it says.
    if let Some(settings) = tunnel {
        super::ssh_tunnel::close_settings(&settings).await;
    }
    Ok(response)
}

pub(super) async fn tables(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    if q.get("cached").is_some_and(|c| c == "1") {
        return api::db(s, move |db| {
            servers::schema(db)?;
            Ok(match found(db, &id)? {
                Err(r) => r,
                Ok(row) => (StatusCode::OK, Json(json!({"ok":true,"data":servers::cached_tables(db, row.id)?}))).into_response(),
            })
        })
        .await;
    }
    match opened(&s, id, q.get("database").cloned(), false).await? {
        Err(r) => Ok(r),
        Ok(o) => match o.cfg {
            Some(cfg) => Ok(servers::live_tables(&s, o.row.id, cfg, o.row.readonly != 0).await),
            None => Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, "A saved connection's config could not be decrypted")),
        },
    }
}

pub(super) async fn search(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    api::db(s, move |db| {
        servers::schema(db)?;
        Ok(api::ok(servers::search(db, q.get("q").map(String::as_str).unwrap_or(""))?))
    })
    .await
}
