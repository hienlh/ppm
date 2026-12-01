//! The shared `/api/db/connections/{id}/…` routes, as the pinned server serves them for a SQLite connection: `file` (a
//! database file the request names) and a saved connection by id or name. Each wrapper asks `sqlite_target::resolve` first;
//! an id that is no SQLite connection goes on to the PostgreSQL / MySQL handler it always went to.
use super::{
    introspect_routes::Ready,
    sqlite_target::{resolve, with_file},
    *,
};
use axum::{
    body::Bytes,
    extract::Path as Param,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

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
        Ok(Some(t)) => super::changeset_routes::preview_with(Ready::of_sqlite(t), body).await,
    }
}

pub(super) async fn changeset_apply(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::apply(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::changeset_routes::apply_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn history(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::audit::saved_history(State(s), Param(id), Query(q)).await.map(IntoResponse::into_response),
        Ok(Some(t)) => super::audit::history(s, t, q).await.map(IntoResponse::into_response),
    }
}

pub(super) async fn script(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::query_routes::script(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::sqlite_script::script(s, q, t, headers, body).await,
    }
}

pub(super) async fn cancel(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::query_routes::cancel(State(s), Param(id), Query(q), body).await,
        Ok(Some(t)) => Ok(super::sqlite_script::cancel(&t, &body)),
    }
}

pub(super) async fn grid_page(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::grid_routes::page(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::grid_routes::page_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn grid_count_rows(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::grid_routes::count_rows(State(s), Param(id), Query(q), body).await,
        Ok(Some(t)) => super::grid_routes::count_rows_with(Ready::of_sqlite(t), body).await,
    }
}

pub(super) async fn grid_values(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::grid_routes::values(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::grid_routes::values_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn cell(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::cell(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::changeset_routes::cell_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn delete_row(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::delete_row(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::changeset_routes::delete_row_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn delete_rows(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::delete_rows(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::changeset_routes::delete_rows_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn insert_row(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::changeset_routes::insert_row(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::changeset_routes::insert_row_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn grid_export(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::export_routes::export(State(s), Param(id), Query(q), headers, body).await,
        Ok(Some(t)) => super::export_routes::export_with(s, Ready::of_sqlite(t), q, headers, body).await,
    }
}

pub(super) async fn grid_cell(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::export_routes::cell(State(s), Param(id), Query(q), body).await,
        Ok(Some(t)) => super::export_routes::cell_with(Ready::of_sqlite(t), body).await,
    }
}

pub(super) async fn databases(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::databases(State(s), Param(id), Query(q)).await,
        // A file is one database.
        Ok(Some(_)) => answer(Ok(json!([]))),
    }
}

pub(super) async fn objects(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::objects(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => answer(with_file(t, true, |db, _| super::sqlite_catalog::list_objects(db).map_err(Failure::from)).await),
    }
}

pub(super) async fn columns(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::columns(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => answer(with_file(t, true, |db, _| super::sqlite_catalog::list_columns(db).map_err(Failure::from)).await),
    }
}

fn not_found(schema: Option<&str>, name: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, match schema {
        Some(s) => format!("Table \"{s}.{name}\" not found"),
        None => format!("Table \"{name}\" not found"),
    })
}

pub(super) async fn structure(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::structure(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => {
            let Some(table) = q.get("table").filter(|t| !t.is_empty()).cloned() else {
                return Ok(super::server_routes::refuse(StatusCode::BAD_REQUEST, "table query param required"));
            };
            let schema = q.get("schema").filter(|s| !s.is_empty()).cloned();
            answer(with_file(t, true, move |db, _| super::sqlite_catalog::get_structure(db, &table).map_err(Failure::from)?.ok_or_else(|| not_found(schema.as_deref(), &table))).await)
        }
    }
}

const OBJECT_KINDS: [&str; 7] = ["table", "view", "matview", "function", "procedure", "trigger", "sequence"];

pub(super) async fn object_sql(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    match resolve(&s, &id, &q, false).await {
        Err(r) => Ok(r),
        Ok(None) => super::introspect_routes::object_sql(State(s), Param(id), Query(q)).await,
        Ok(Some(t)) => {
            let (Some(kind), Some(name)) = (q.get("kind").filter(|k| OBJECT_KINDS.contains(&k.as_str())).cloned(), q.get("name").filter(|n| !n.is_empty()).cloned()) else {
                return Ok(super::server_routes::refuse(StatusCode::BAD_REQUEST, "kind and name query params required"));
            };
            let schema = q.get("schema").filter(|s| !s.is_empty()).cloned();
            answer(
                with_file(t, true, move |db, _| {
                    let relational = matches!(kind.as_str(), "table" | "view" | "matview");
                    let relation = if relational { super::sqlite_catalog::get_structure(db, &name)? } else { None };
                    let actual = relation.as_ref().and_then(|r| r["kind"].as_str()).map_or(kind.clone(), str::to_string);
                    let Some(create) = super::sqlite_catalog::object_sql(db, &actual, &name)? else {
                        return Err(Failure(StatusCode::NOT_FOUND, format!("{}{name} not found", schema.as_ref().map(|s| format!("{s}.")).unwrap_or_default())));
                    };
                    let mut out = json!({"kind": actual, "create": create});
                    if let Some(rel) = relation {
                        let q = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
                        let names: Vec<String> = rel["columns"].as_array().map(|a| a.iter().map(|c| c["name"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
                        let list = if names.is_empty() { "*".to_string() } else { names.iter().map(|n| q(n)).collect::<Vec<_>>().join(", ") };
                        let target = q(rel["name"].as_str().unwrap_or(""));
                        out["select"] = json!(format!("SELECT {list}\nFROM {target};"));
                        if actual == "table" {
                            let own: Vec<String> = rel["columns"].as_array().map(|a| a.iter().filter(|c| c["autoIncrement"] != json!(true) && c["generated"] != json!(true)).map(|c| q(c["name"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
                            out["insert"] = json!(if own.is_empty() {
                                format!("INSERT INTO {target} DEFAULT VALUES;")
                            } else {
                                format!("INSERT INTO {target} ({})\nVALUES ({});", own.join(", "), own.iter().map(|_| "?").collect::<Vec<_>>().join(", "))
                            });
                        }
                    }
                    Ok(out)
                })
                .await,
            )
        }
    }
}
