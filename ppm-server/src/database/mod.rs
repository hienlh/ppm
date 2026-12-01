pub(crate) mod mcp;
mod saved;
mod imported;
mod servers;
mod server_routes;
mod ppm_password;
mod secret_box;
mod url;
mod config;
mod filter_pattern;
mod tls;
mod driver;
mod rows;
mod catalog_pg;
mod catalog_my;
mod introspect_routes;
mod sqlsplit;
mod readonly;
mod query_session;
mod script_run;
mod query_routes;
mod grid;
mod grid_routes;
mod table_opens;
pub(crate) use table_opens::TableOpens;
mod ovalue;
mod cs_build;
mod changeset_routes;
mod export_text;
mod export_routes;
pub(crate) use export_routes::valid_ticket as valid_export_ticket;
mod audit;
pub(crate) mod audit_retention;
mod changeset;
mod export;
mod query;
use crate::{
    api::{self, bad, Failure, Reply},
    files::{
        project::{descriptor_path, Project},
        system,
    },
    Server,
};
use axum::{
    extract::{Query, State},
    routing::get,
    Router,
};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, path::Path};

type Params = HashMap<String, String>;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/query-audit", get(audit_retention::get).put(audit_retention::update))
        .route("/api/settings/query-audit/logs", axum::routing::delete(audit_retention::clear))
        .route("/api/db/ai-approvals/{id}",axum::routing::post(mcp::answer))
        .route("/api/db/connections", get(saved::list).post(saved::create))
        .route("/api/db/connections/{id}", get(saved::get).delete(saved::remove).put(saved::update))
        .route("/api/db/connections/{id}/config", get(saved::config))
        .route("/api/db/connections/folder", axum::routing::post(server_routes::folder))
        .route("/api/db/connections/export", axum::routing::post(server_routes::export))
        .route("/api/db/connections/import", axum::routing::post(server_routes::import))
        .route("/api/db/connections/{id}/duplicate", axum::routing::post(server_routes::duplicate))
        .route("/api/db/connections/{id}/test", axum::routing::post(server_routes::test_saved))
        .route("/api/db/connections/{id}/login", axum::routing::post(server_routes::login))
        .route("/api/db/connections/{id}/disconnect", axum::routing::post(server_routes::disconnect))
        .route("/api/db/connections/{id}/tables", get(server_routes::tables))
        .route("/api/db/connections/{id}/databases", get(introspect_routes::databases))
        .route("/api/db/connections/{id}/objects", get(introspect_routes::objects))
        .route("/api/db/connections/{id}/columns", get(introspect_routes::columns))
        .route("/api/db/connections/{id}/structure", get(introspect_routes::structure))
        .route("/api/db/connections/{id}/object-sql", get(introspect_routes::object_sql))
        .route("/api/db/connections/{id}/schema", get(introspect_routes::schema))
        .route("/api/db/connections/{id}/data", get(introspect_routes::data))
        .route("/api/db/connections/{id}/query", axum::routing::post(query_routes::query))
        .route("/api/db/connections/{id}/query/script", axum::routing::post(query_routes::script))
        .route("/api/db/connections/{id}/query/cancel", axum::routing::post(query_routes::cancel))
        .route("/api/db/connections/{id}/grid", axum::routing::post(grid_routes::page))
        .route("/api/db/connections/{id}/grid/count", axum::routing::post(grid_routes::count_rows))
        .route("/api/db/connections/{id}/grid/values", axum::routing::post(grid_routes::values))
        .route("/api/db/connections/{id}/grid/export", axum::routing::post(export_routes::export))
        .route("/api/db/connections/{id}/grid/cell", axum::routing::post(export_routes::cell))
        .route("/api/db/connections/{id}/export", get(export_routes::legacy))
        .route("/api/db/grid-export/{ticket}", axum::routing::any(export_routes::download))
        .route("/api/db/connections/{id}/changeset/preview", axum::routing::post(changeset_routes::preview))
        .route("/api/db/connections/{id}/changeset/apply", axum::routing::post(changeset_routes::apply))
        .route("/api/db/connections/{id}/cell", axum::routing::put(changeset_routes::cell))
        .route("/api/db/connections/{id}/row", axum::routing::post(changeset_routes::insert_row).delete(changeset_routes::delete_row))
        .route("/api/db/connections/{id}/rows/delete", axum::routing::post(changeset_routes::delete_rows))
        .route("/api/db/test", axum::routing::post(servers::test_unsaved))
        .route("/api/db/search", get(server_routes::search))
        .route("/api/db/drivers", get(servers::drivers))
        .route("/api/db/drivers/{id}", axum::routing::delete(servers::uninstall_driver))
        .route("/api/db/drivers/{id}/install", axum::routing::post(servers::install_driver))
        .route("/api/db/connections/file/history", get(audit::history))
        .route("/api/db/connections/{id}/history", get(audit::saved_history))
        .route(
            "/api/db/connections/file/changeset/preview",
            axum::routing::post(changeset::preview),
        )
        .route("/api/db/connections/file/tables", get(tables))
        .route(
            "/api/db/connections/file/changeset/apply",
            axum::routing::post(changeset::apply),
        )
        .route(
            "/api/db/connections/file/query",
            axum::routing::post(query::execute),
        )
        .route("/api/db/connections/file/data", get(data))
        .route("/api/db/connections/file/schema", get(schema))
        .route("/api/db/connections/file/export", get(export::download))
}

async fn with_connection<T: Send + 'static>(
    s: Server,
    q: Params,
    flags: OpenFlags,
    action: impl FnOnce(&mut Connection, &Params) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let private = s.home.clone();
    let guard = s.protected.clone();
    api::db(s, move |store| {
        if q.contains_key("database") {
            return Err(bad("A database file holds no other databases"));
        }
        let name = q
            .get("path")
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .ok_or_else(|| bad("Missing query parameter: path"))?;
        let file =
            if let Some(project) = q.get("project").map(|p| p.trim()).filter(|p| !p.is_empty()) {
                let root = api::project_path(store, project)?;
                Project::open(root.into(), &private, name, guard)?
                    .confined()
                    .file(name)?
            } else {
                if !Path::new(name).is_absolute()
                    && !name.starts_with("~/")
                    && !name.starts_with("~\\")
                    && name != "~"
                {
                    return Err(bad(
                        "A database file outside a project needs an absolute path",
                    ));
                }
                let path = system::resolve(name)?;
                Project::system(&private, guard)?
                    .file(path.to_str().ok_or_else(|| bad("Invalid file path"))?)?
            };
        let mut db = Connection::open_with_flags(descriptor_path(&file), flags)?;
        action(&mut db, &q)
    })
    .await
}

async fn read_file(
    s: Server,
    q: Params,
    action: fn(&Connection, &Params) -> Result<Value, Failure>,
) -> Reply {
    with_connection(s, q, OpenFlags::SQLITE_OPEN_READ_ONLY, move |db, q| {
        action(db, q)
    })
    .await
    .map(api::ok)
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

async fn tables(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    read_file(s,q, |db,_| {
        let mut stmt=db.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let mut tables=Vec::new();
        for name in stmt.query_map([], |r|r.get::<_,String>(0))? {
            let name=name?;
            let count:i64=db.query_row(&format!("SELECT COUNT(*) FROM {}", quote(&name)), [], |r|r.get(0))?;
            tables.push(json!({"name":name,"schema":"main","rowCount":count}));
        }
        Ok(json!(tables))
    }).await
}

async fn data(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    read_file(s, q, |db, q| {
        let table = q
            .get("table")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| bad("table query param required"))?;
        let page = q
            .get("page")
            .map_or(Ok(1), |s| s.parse::<i64>())
            .map_err(|_| bad("Invalid page"))?;
        let limit = q
            .get("limit")
            .map_or(Ok(100), |s| s.parse::<i64>())
            .map_err(|_| bad("Invalid limit"))?
            .clamp(1, 1000);
        let source = quote(table);
        let total: i64 =
            db.query_row(&format!("SELECT count(*) FROM {source}"), [], |r| r.get(0))?;
        let direction = if q.get("orderDir").is_some_and(|d| d == "DESC") {
            "DESC"
        } else {
            "ASC"
        };
        let order = q
            .get("orderBy")
            .filter(|s| !s.is_empty())
            .map(|s| format!("ORDER BY {} {direction}", quote(s)))
            .unwrap_or_default();
        let mut stmt = db.prepare(&format!(
            "SELECT rowid,* FROM {source} {order} LIMIT ? OFFSET ?"
        ))?;
        let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
        let mut columns = vec!["rowid".to_string()];
        columns.extend(
            db.prepare("SELECT name FROM pragma_table_info(?) ORDER BY cid")?
                .query_map([table], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
        let mut rows = vec![];
        let mut cursor = stmt.query([limit, page.saturating_sub(1).saturating_mul(limit)])?;
        while let Some(row) = cursor.next()? {
            let mut obj = Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(n) => json!(n),
                    ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
                    ValueRef::Blob(b) => Value::Object(
                        b.iter()
                            .enumerate()
                            .map(|(i, v)| (i.to_string(), json!(v)))
                            .collect(),
                    ),
                };
                obj.insert(name.clone(), value);
            }
            rows.push(obj);
        }
        Ok(json!({"columns":columns,"rows":rows,"page":page,"limit":limit,"total":total}))
    })
    .await
}

async fn schema(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    read_file(s, q, |db, q| {
        let table = q.get("table").filter(|t| !t.is_empty()).ok_or_else(|| bad("table query param required"))?;
        let mut fk = HashMap::new();
        let mut foreign = db.prepare("SELECT \"from\",\"table\",\"to\" FROM pragma_foreign_key_list(?) ORDER BY id,seq")?;
        let mut cursor = foreign.query([table])?;
        while let Some(r) = cursor.next()? {
            fk.insert(r.get::<_,String>(0)?, json!({"table": r.get::<_,String>(1)?, "column": r.get::<_,Option<String>>(2)?}));
        }
        let indexed:bool = db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_index_list(?) WHERE origin='pk')",[table],|r|r.get(0))?;
        let mut stmt=db.prepare("SELECT name,type,\"notnull\",dflt_value,pk FROM pragma_table_info(?) ORDER BY cid")?;
        let rows=stmt.query_map([table],|r| {
            let name:String=r.get(0)?;
            let pk:bool=r.get(4)?;
            Ok(json!({"name":name,"type":r.get::<_,String>(1)?,"nullable":!r.get::<_,bool>(2)?,"pk":pk,"defaultValue":r.get::<_,Option<String>>(3)?,"autoIncrement":pk && !indexed,"fk":fk.get(&name)}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!(rows))
    }).await
}
