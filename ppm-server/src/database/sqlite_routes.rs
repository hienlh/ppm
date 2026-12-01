//! The shared `/api/db/connections/{id}/…` routes, as the pinned server serves them for a SQLite connection: `file` (a
//! database file the request names) and a saved connection by id or name. Each wrapper asks `sqlite_target::resolve` first;
//! an id that is no SQLite connection goes on to the PostgreSQL / MySQL handler it always went to.
use super::{
    sqlite_target::{resolve, with_file},
    *,
};
use axum::{
    body::Bytes,
    extract::Path as Param,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

fn json_body(bytes: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice(bytes).map_err(|e| super::server_routes::refuse(StatusCode::INTERNAL_SERVER_ERROR, &super::query_routes::json_error(bytes, &e)))
}

fn answer(result: Result<Value, Failure>) -> Result<Response, Failure> {
    result.map(|v| api::ok(v).into_response())
}

pub(super) async fn tables(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let cached = q.get("cached").is_some_and(|c| c == "1");
    let t = match resolve(&s, &id, &q, cached).await {
        Err(r) => return Ok(r),
        Ok(None) => return super::server_routes::tables(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => t,
    };
    let Some((connection, _)) = t.saved.clone() else {
        // A file has no row for the table cache to belong to: its list is read as it stands.
        return answer(with_file(t, true, |db, _| super::tables_of(db)).await);
    };
    if cached {
        return answer(api::db(s, move |db| {
            servers::schema(db)?;
            servers::cached_tables(db, connection)
        })
        .await);
    }
    let listed = match with_file(t, true, |db, _| super::tables_of(db)).await {
        Ok(v) => v,
        Err(Failure(status, m)) => return Ok(super::server_routes::refuse(status, &m)),
    };
    let rows = listed
        .as_array()
        .map(|a| a.iter().map(|t| (t["name"].as_str().unwrap_or("").to_string(), "main".to_string(), t["rowCount"].as_i64().unwrap_or(0))).collect())
        .unwrap_or_default();
    servers::store_tables(&s, connection, rows).await?;
    answer(Ok(listed))
}

pub(super) async fn schema(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::schema(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => answer(with_file(t, true, move |db, _| super::schema_of(db, &q)).await),
    }
}

pub(super) async fn data(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::data(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => answer(with_file(t, true, move |db, _| super::data_of(db, &q)).await),
    }
}

pub(super) async fn query(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::query_routes::query(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::query::execute(s, t, headers, body).await,
    }
}

pub(super) async fn export(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::export_routes::legacy(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => super::export::download(t, q).await,
    }
}

pub(super) async fn changeset_preview(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::preview(State(s), Param(id), Query(q), body).await,
        Ok(Some(t)) => match json_body(&body) {
            Ok(v) => super::changeset::preview(t, v).await.map(IntoResponse::into_response),
            Err(r) => Ok(r),
        },
    }
}

pub(super) async fn changeset_apply(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::apply(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => match json_body(&body) {
            Ok(v) => super::changeset::apply(s, t, headers, v).await,
            Err(r) => Ok(r),
        },
    }
}

pub(super) async fn history(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::audit::saved_history(State(s), Param(id), Query(q)).await.map(IntoResponse::into_response),
        Ok(Some(t)) => super::audit::history(s, t, q).await.map(IntoResponse::into_response),
    }
}
