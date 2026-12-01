use super::{
    jobs::{Job, Output},
    request,
};
use crate::{
    api::{self, Failure},
    database::{
        audit, export_routes,
        export_text::{writer, ExCol, Format},
        grid::{self, Dialect},
        grid_routes,
        introspect_routes::{self, Ready},
        sqlite_target, Params,
    },
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::io::AsyncWriteExt;

fn file_name<'a>(value: &'a Value, label: &str) -> Result<&'a str, Failure> {
    let name = value
        .as_str()
        .ok_or_else(|| api::bad(format!("{label}: the target must be a file name")))?;
    let msg = if name.trim().is_empty() {
        Some("The file needs a name".into())
    } else if name.chars().any(|c| c < ' ' || c == '\u{7f}') {
        Some(format!("\"{name}\" holds a control character"))
    } else if name.contains(['/', '\\']) {
        Some(format!("\"{name}\" is a path; give a file name"))
    } else if matches!(name.trim(), "." | "..") {
        Some(format!("\"{name}\" is not a file name"))
    } else if name.len() > 255 {
        Some(format!(
            "\"{}…\" is longer than a file name may be",
            name.chars().take(40).collect::<String>()
        ))
    } else {
        None
    };
    match msg {
        Some(msg) => Err(api::bad(msg)),
        None => Ok(name),
    }
}

pub(crate) async fn start(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    let r = match sqlite_target::resolve(&s, &id, &q, false).await {
        Err(resp) => return Ok(resp),
        Ok(Some(t)) => Ready::of_sqlite(t),
        Ok(None) => match introspect_routes::ready(&s, id, &q, true).await {
            Ok(r) => r,
            Err(resp) => return Ok(resp),
        },
    };
    let body: Value =
        serde_json::from_slice(&body).map_err(|_| api::bad("Request body must be JSON"))?;
    if !body.is_object() {
        return Err(api::bad("Request body must be an object"));
    }
    let format = body["format"]
        .as_str()
        .filter(|v| matches!(*v, "csv" | "json" | "jsonl" | "sql" | "xlsx" | "xml"))
        .and_then(Format::parse)
        .ok_or_else(|| api::bad("format is not one Export writes"))?;
    let unsupported = || {
        Failure(
            StatusCode::NOT_IMPLEMENTED,
            "Feature unavailable in this build".into(),
        )
    };
    if !body["zip"].is_null() || body["options"].as_object().is_some_and(|m| !m.is_empty()) {
        return Err(unsupported());
    }
    let src = &body["source"];
    if src["type"] == "query" {
        return Err(unsupported());
    }
    if src["type"] != "database" {
        return Err(api::bad("source.type must be database or query"));
    }
    let schema = request::text(src, "schema", "schema").map_err(api::bad)?;
    let schema = if schema.is_empty() {
        r.postgres.then(|| "public".into())
    } else {
        Some(schema.to_owned())
    };
    let tables = src["tables"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| api::bad("Choose at least one table or view"))?;
    if tables.len() > 1000 {
        return Err(api::bad("At most 1000 tables can be exported at once"));
    }
    let mut pairs = Vec::new();
    let mut seen = HashSet::new();
    let mut mappings = Vec::new();
    for (i, t) in tables.iter().enumerate() {
        let name = request::text(t, "name", "A table name").map_err(api::bad)?;
        if name.is_empty() {
            return Err(api::bad(format!("Table {} needs a name", i + 1)));
        }
        let label = format!("\"{name}\"");
        let file = file_name(&t["target"], &label)?;
        if !seen.insert(file.to_lowercase()) {
            return Err(api::bad(format!(
                "Two rows write to \"{file}\": give each its own file name"
            )));
        }
        let map = request::columns(&t["columns"], &label)
            .map_err(api::bad)?
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect::<Vec<_>>();
        mappings.push(map);
        pairs.push((name.to_owned(), file.to_owned()));
    }
    let dir = tempfile::tempdir().map_err(internal)?;
    let path = dir.path().to_owned();
    let (id, job) = s.impexp_jobs.start("export", &pairs)?;
    job.lock().unwrap().directory = Some(dir);
    let caller = audit::Caller::of(&headers);
    let answer = api::ok(json!({"jobId":id}));
    tokio::spawn(async move {
        for (i, ((table, file), map)) in pairs.into_iter().zip(mappings).enumerate() {
            let started = Instant::now();
            let mut params = json!({"job":id,"format":format.extension(),"target":file,"table":table,"schema":schema});
            if !map.is_empty() {
                params["columns"] = json!(map
                    .iter()
                    .map(|(a, b)| json!({"src":a,"dst":b}))
                    .collect::<Vec<_>>())
            }
            if let Some(d) = q.get("database").filter(|s| !s.is_empty()) {
                params["database"] = json!(d)
            }
            let dialect = Dialect {
                postgres: r.postgres,
                sqlite: r.sqlite.is_some(),
            };
            let mut sql = format!(
                "SELECT * FROM {}",
                dialect.qualify(&table, schema.as_deref())
            );
            {
                let mut j = job.lock().unwrap();
                j.items[i]["state"] = json!("running");
                j.message(
                    "info",
                    &format!(
                        "Reading {}",
                        schema
                            .as_ref()
                            .map(|s| format!("{s}.{table}"))
                            .unwrap_or_else(|| table.clone())
                    ),
                );
            }
            let result = write_table(
                &r,
                &job,
                i,
                &table,
                schema.clone(),
                &map,
                &file,
                path.join(i.to_string()),
                format,
                &mut sql,
            )
            .await;
            let (err, n, stopped) = {
                let mut j = job.lock().unwrap();
                let n = j.items[i]["rowsRead"].as_u64().unwrap_or(0);
                let stopped = *j.stop.borrow();
                let err = match result {
                    Ok(output) => {
                        j.files.push(output);
                        j.items[i]["state"] = json!("done");
                        j.items[i]["rowsWritten"] = json!(n);
                        None
                    }
                    Err(_) if stopped => {
                        j.items[i]["state"] = json!("stopped");
                        j.message("info", &format!("{table}: stopped after {n} rows"));
                        Some(format!("Stopped after {n} rows"))
                    }
                    Err(error) => {
                        j.items[i]["state"] = json!("error");
                        j.items[i]["error"] = json!(error);
                        j.message("error", &format!("{table}: {error}"));
                        Some(error)
                    }
                };
                (err, n, stopped)
            };
            let _ = audit::insert(
                &s.home,
                &r.subject(),
                &caller,
                &audit::Entry {
                    sql: &sql,
                    params: Some(params),
                    source: "export",
                    operation: "select",
                    status: if err.is_some() { "error" } else { "ok" },
                    error: err.as_deref(),
                    count: Some(n),
                    result: None,
                    duration: started.elapsed().as_millis(),
                },
            );
            if err.is_some() {
                s.impexp_jobs
                    .finish(&job, if stopped { "stopped" } else { "error" });
                return;
            }
        }
        job.lock().unwrap().message("info", "Finished job");
        s.impexp_jobs.finish(&job, "done");
    });
    Ok(answer.into_response())
}

fn internal(e: std::io::Error) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn write_table(
    r: &Ready,
    job: &Arc<Mutex<Job>>,
    i: usize,
    table: &str,
    schema: Option<String>,
    map: &[(String, String)],
    file: &str,
    path: PathBuf,
    format: Format,
    sql: &mut String,
) -> Result<Output, String> {
    let mut conn = grid_routes::open(r).await.map_err(|e| e.message)?;
    let found = grid_routes::load_table(&mut conn, table, schema.as_deref()).await;
    grid_routes::close(conn).await;
    let found = found.map_err(|e| e.answer().1)?;
    let d = Dialect {
        postgres: r.postgres,
        sqlite: r.sqlite.is_some(),
    };
    let req = grid::ExportRequest {
        scope: grid::Scope {
            table: table.to_owned(),
            schema,
            filters: vec![],
            any_column: vec![],
        },
        columns: found.columns.iter().map(|c| c.name.clone()).collect(),
        format: format.extension().into(),
        sort: vec![],
    };
    let (built, cols) = grid::build_export_select(d, &found.columns, &req).map_err(|e| e.0)?;
    *sql = built.display_sql.clone();
    let picked = if map.is_empty() {
        cols.iter()
            .enumerate()
            .map(|(i, c)| (i, c.name.clone()))
            .collect()
    } else {
        map.iter()
            .map(|(src, dst)| {
                cols.iter()
                    .position(|c| c.name == *src)
                    .map(|p| (p, dst.clone()))
                    .ok_or_else(|| format!("Column \"{src}\" is not in \"{table}\""))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut stop = job.lock().unwrap().stop.subscribe();
    let mut read = tokio::select! {r=export_routes::start_reading(r,built)=>r.map_err(|e|e.message)?,_=stop.wait_for(|v|*v)=>return Err("Stopped".into())};
    let mut encoder = writer(
        format,
        d,
        if format == Format::Xlsx {
            "Sheet1"
        } else {
            table
        },
        picked
            .iter()
            .map(|(i, n)| ExCol {
                name: n.clone(),
                kind: cols[*i].kind,
            })
            .collect(),
    );
    job.lock()
        .unwrap()
        .message("info", &format!("Writing file {file}"));
    let mut output = tokio::fs::File::create(&path)
        .await
        .map_err(|e| e.to_string())?;
    let mut bytes = encoder.start();
    let mut size = 0;
    loop {
        output.write_all(&bytes).await.map_err(|e| e.to_string())?;
        size += bytes.len() as u64;
        let batch = tokio::select! {r=read.rx.recv()=>r.transpose()?,_=stop.wait_for(|v|*v)=>{read.task.abort();return Err("Stopped".into())}};
        let Some(rows) = batch else { break };
        {
            let mut j = job.lock().unwrap();
            let n = j.items[i]["rowsRead"].as_u64().unwrap_or(0);
            j.items[i]["rowsRead"] = json!(n + rows.len() as u64);
        }
        if map.is_empty() {
            bytes = encoder.batch(&rows)
        } else {
            let rows = rows
                .iter()
                .map(|row| picked.iter().map(|(c, _)| row[*c].clone()).collect())
                .collect::<Vec<_>>();
            bytes = encoder.batch(&rows)
        }
    }
    bytes = encoder.finish();
    output.write_all(&bytes).await.map_err(|e| e.to_string())?;
    size += bytes.len() as u64;
    output.flush().await.map_err(|e| e.to_string())?;
    Ok(Output {
        name: file.into(),
        size,
        path,
        content_type: format.content_type(),
    })
}
