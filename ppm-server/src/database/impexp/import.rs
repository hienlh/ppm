use super::{
    csv,
    jobs::Job,
    request,
    text::{Positioned, Text},
    Preview,
};
use crate::{
    api::{self, Failure},
    database::{
        audit,
        grid::Dialect,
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
    sync::{Arc, Mutex},
    time::Instant,
};

struct Item {
    upload: String,
    source: String,
    target: String,
    action: String,
    columns: Vec<(String, String)>,
}

fn parse(body: &Value, kind: &str) -> Result<Vec<Item>, String> {
    if !body.is_object() {
        return Err("Request body must be an object".into());
    }
    if !matches!(body["format"].as_str(), Some("csv" | "json" | "jsonl")) {
        return Err("format is not one Import reads".into());
    }
    request::text(body, "schema", "schema")?;
    let files = body["files"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("Add at least one file")?;
    if files.len() > 1000 {
        return Err("At most 1000 files can be imported at once".into());
    }
    let mut items = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let label = format!("File {}", i + 1);
        if !f.is_object() {
            return Err(format!("{label} must be an object"));
        }
        let upload = f["upload"]
            .as_str()
            .filter(|v| {
                v.len() == 22
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .ok_or_else(|| format!("{label}: upload is not the id of an uploaded file"))?;
        let source = request::text(f, "source", &format!("{label}: source"))?.trim();
        let source = if source.is_empty() {
            format!("file {}", i + 1)
        } else {
            source.into()
        };
        let label = format!("\"{source}\"");
        let target = request::text(f, "target", &format!("{label}: the target"))?;
        let problem = if target.trim().is_empty() {
            Some("The target table needs a name".to_owned())
        } else if target.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
            Some(format!("\"{target}\" holds a control character"))
        } else if kind == "postgres" && target.len() > 63 {
            Some(format!(
                "\"{target}\" is longer than the 63 bytes Postgres keeps of a name"
            ))
        } else if matches!(kind, "mysql" | "mariadb") && target.chars().count() > 64 {
            Some(format!(
                "\"{target}\" is longer than the 64 characters a table name may have"
            ))
        } else {
            None
        };
        if let Some(p) = problem {
            return Err(format!("{label}: {p}"));
        }
        let action = f["action"]
            .as_str()
            .filter(|a| {
                matches!(
                    *a,
                    "createTable" | "appendData" | "dropCreateTable" | "truncate"
                )
            })
            .ok_or_else(|| format!("{label}: action is not one of its choices"))?;
        let columns = request::columns(&f["columns"], &label)?
            .into_iter()
            .map(|(s, d)| (s.into(), d.into()))
            .collect();
        items.push(Item {
            upload: upload.into(),
            source,
            target: target.into(),
            action: action.into(),
            columns,
        });
    }
    Preview::parse(body)?;
    Ok(items)
}

pub(crate) async fn start(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    let target = match sqlite_target::resolve(&s, &id, &q, false).await {
        Ok(Some(t)) => Ready::of_sqlite(t),
        Err(r) => return Ok(r),
        Ok(None) => match introspect_routes::ready(&s, id, &q, true).await {
            Ok(t) => t,
            Err(r) => return Ok(r),
        },
    };
    let body: Value =
        serde_json::from_slice(&body).map_err(|_| api::bad("Request body must be JSON"))?;
    let items = parse(&body, &target.kind).map_err(api::bad)?;
    let caller = audit::Caller::of(&headers);
    let schema = body["schema"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or(target.postgres.then_some("public"))
        .map(str::to_owned);
    let dialect = Dialect {
        postgres: target.postgres,
        sqlite: target.sqlite.is_some(),
    };
    let log_params = |item: &Item| {
        let mut p = json!({"format":body["format"],"action":item.action,"table":item.target,"schema":schema});
        if let Some(upload) = s.uploads.hold(&item.upload) {
            p["file"] = json!(upload.name);
        }
        if let Some(d) = q.get("database").filter(|v| !v.is_empty()) {
            p["database"] = json!(d);
        }
        if !item.columns.is_empty() {
            p["columns"] = json!(item
                .columns
                .iter()
                .map(|(src, dst)| json!({"src":src,"dst":dst}))
                .collect::<Vec<_>>());
        }
        p
    };
    let params = items.iter().map(log_params).collect::<Vec<_>>();
    if target.readonly {
        const MSG: &str =
            "Connection is readonly — importing is disabled. Change this in PPM web UI.";
        for (item, params) in items.iter().zip(params) {
            let sql = format!(
                "INSERT INTO {}",
                dialect.qualify(&item.target, schema.as_deref())
            );
            audit::insert(
                &s.home,
                &target.subject(),
                &caller,
                &audit::Entry {
                    sql: &sql,
                    source: "import",
                    operation: "insert",
                    params: Some(params),
                    status: "blocked",
                    error: Some(MSG),
                    count: None,
                    result: None,
                    duration: 0,
                },
            )?;
        }
        return Err(Failure(StatusCode::FORBIDDEN, MSG.into()));
    }
    let pairs = items
        .iter()
        .map(|i| (i.source.clone(), i.target.clone()))
        .collect::<Vec<_>>();
    let (id, job) = s.impexp_jobs.start("import", &pairs)?;
    let answer = api::ok(json!({"jobId":id}));
    tokio::task::spawn_blocking(move || {
        for (i, (item, mut params)) in items.into_iter().zip(params).enumerate() {
            let started = Instant::now();
            params["job"] = json!(id);
            let label = schema.as_ref().map_or_else(||item.target.clone(),|s|format!("{s}.{}",item.target));
            let mut sql = format!("INSERT INTO {label}");
            let mut session = ImportSession::default();
            job.lock().unwrap().items[i]["state"] = json!("running");
            let result = write_file(&s, &target, &item, &body, &job, i, &mut sql, &mut session);
            let mut j = job.lock().unwrap();
            let stopped = *j.stop.borrow();
            let rows = result.as_ref().copied().unwrap_or(0);
            let mut error = result.err();
            let kept = if session.ddl_committed {
                format!(" (the table change {} committed stays)",if target.kind=="mariadb"{"MariaDB"}else{"MySQL"})
            } else { String::new() };
            if stopped && error.is_some() {
                let n = crate::database::export_routes::with_commas(j.items[i]["rowsRead"].as_u64().unwrap_or(0));
                error = Some(format!("Stopped after {n} rows"));
            }
            if let Some(reason) = &error {
                j.items[i]["state"] = json!(if stopped { "stopped" } else { "error" });
                j.items[i]["rowsWritten"] = json!(0);
                if !stopped {
                    j.items[i]["error"] = json!(reason);
                }
                if stopped {
                    j.message("info",&format!("{}: {}; none of them were kept{kept}",item.source,reason.to_ascii_lowercase()));
                } else {
                    j.message("error",&format!("{}: {reason}",item.source));
                    if session.opened {
                        j.message("info",&format!("{}: rolled back, {label} holds none of the file's rows{kept}",item.source));
                    }
                }
            } else {
                j.items[i]["state"] = json!("done");
                j.items[i]["rowsWritten"] = json!(rows);
                j.message(
                    "info",
                    &format!("{}: {} rows written to {}", item.source, crate::database::export_routes::with_commas(rows as u64),
                        schema.as_ref().map_or_else(||item.target.clone(),|s|format!("{s}.{}",item.target))),
                );
            }
            drop(j);
            let _ = audit::insert(
                &s.home,
                &target.subject(),
                &caller,
                &audit::Entry {
                    sql: &sql,
                    source: "import",
                    operation: "insert",
                    params: Some(params),
                    status: if error.is_some() { "error" } else { "ok" },
                    error: error.as_deref(),
                    count: Some(rows as u64),
                    result: None,
                    duration: started.elapsed().as_millis(),
                },
            );
            if error.is_some() {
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

#[derive(Default)]
struct ImportSession {
    opened: bool,
    ddl_committed: bool,
}

fn write_file(
    s: &Server,
    target: &Ready,
    item: &Item,
    body: &Value,
    job: &Arc<Mutex<Job>>,
    i: usize,
    sql: &mut String,
    session: &mut ImportSession,
) -> Result<usize, String> {
    let upload = s
        .uploads
        .hold(&item.upload)
        .ok_or("The uploaded file is gone. Add it again.")?;
    let jmsg = |level: &str, msg: String| job.lock().unwrap().message(level, &msg);
    jmsg("info", format!("Reading file {}", item.source));
    let opts = Preview::parse(body)?;
    let reader = || {
        Text::new(Positioned {
            file: &upload.file,
            offset: 0,
        })
    };
    let columns = if opts.format=="csv"{csv::read(&mut reader()?, &opts, |_, _| Ok(false))?.columns}
        else{super::json::preview(&mut reader()?,&opts)?.columns};
    if columns.is_empty() {
        return Err("The file has no columns to import".into());
    }
    let mut mapped = if item.columns.is_empty() {
        columns
            .iter()
            .enumerate()
            .map(|(i, n)| (i, n.clone()))
            .collect()
    } else {
        item.columns
            .iter()
            .map(|(src, dst)| {
                columns
                    .iter()
                    .position(|n| n == src)
                    .map(|i| (i, dst.clone()))
                    .ok_or_else(|| format!("Column \"{src}\" is not in \"{}\"", item.source))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let schema = body["schema"].as_str().filter(|s|!s.is_empty()).or(target.postgres.then_some("public"));
    let (mut db,structure) = super::import_db::Database::open(target,schema,&item.target)?;
    let dialect = Dialect {
        postgres: target.postgres,
        sqlite: target.sqlite.is_some(),
    };
    let table = dialect.qualify(&item.target,schema);
    let mut ddl = Vec::new();
    let mut steps = Vec::new();
    let label = schema.map_or_else(||item.target.clone(),|s|format!("{s}.{}",item.target));
    if let Some(live) = &structure {
        if live["kind"] != "table" {
            return Err(format!("{label} is a view: import into a table"));
        }
        if matches!(item.action.as_str(), "truncate" | "dropCreateTable") {
            let mut children = Vec::new();
            for fk in live["references"].as_array().into_iter().flatten() {
                if let Some(child) = fk["table"]
                    .as_str()
                    .filter(|c| dialect.sqlite && *c != item.target && !children.contains(c))
                {
                    children.push(child);
                }
            }
            if !children.is_empty() {
                let verb = if children.len() == 1 {
                    "has a foreign key"
                } else {
                    "have foreign keys"
                };
                return Err(format!("{} {verb} onto {label}, so its rows cannot all be deleted: choose Append data, or remove the key in the Structure tab first",children.join(", ")));
            }
            if item.action == "truncate" {
                ddl.push(if dialect.sqlite {format!("DELETE FROM {table}")}else{format!("TRUNCATE TABLE {table}")});
                steps.push(format!("Deleting the rows of {label}"))
            } else {
                ddl.push(format!("DROP TABLE {table}"));
                steps.push(format!("Dropping table {label}"))
            }
        }
    } else if item.action == "appendData" {
        return Err(format!("Table {label} not found"));
    }
    if structure.is_none() || item.action == "dropCreateTable" {
        let cols = mapped
            .iter()
            .map(|(_, n)| format!("  {} {}", dialect.quote_ident(n),if dialect.sqlite{"TEXT"}else if dialect.postgres{"text"}else{"longtext NULL"}))
            .collect::<Vec<_>>()
            .join(",\n");
        ddl.push(format!("CREATE TABLE {table} (\n{cols}\n)"));
        steps.push(format!("Creating table {label}"));
    } else if let Some(live) = &structure {
        let mut missing = Vec::new();
        let mut generated = Vec::new();
        mapped.retain(|(_, name)| {
            match live["columns"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["name"].as_str() == Some(name.as_str()))
            {
                None => {
                    missing.push(name.clone());
                    false
                }
                Some(c) if c["generated"] == true => {
                    generated.push(name.clone());
                    false
                }
                Some(_) => true,
            }
        });
        let plural = if missing.len() == 1 {
            "column"
        } else {
            "columns"
        };
        if mapped.is_empty() {
            let mut why = Vec::new();
            if !missing.is_empty() {
                why.push(format!("it has no {plural} {}", missing.join(", ")))
            }
            if !generated.is_empty() {
                why.push(format!("it computes {} itself", generated.join(", ")))
            }
            return Err(format!(
                "None of the file's columns can be written to {label}: {}",
                why.join(", and ")
            ));
        }
        if !missing.is_empty() {
            jmsg(
                "warning",
                format!(
                    "{}: {label} has no {plural} {}: left out",
                    item.source,
                    missing.join(", ")
                ),
            )
        }
        if !generated.is_empty() {
            jmsg(
                "warning",
                format!(
                    "{}: {} {} computed by the database: left out",
                    item.source,
                    generated.join(", "),
                    if generated.len() == 1 { "is" } else { "are" }
                ),
            )
        }
    }
    if *job.lock().unwrap().stop.borrow() {return Err("Stopped".into())}
    if dialect.postgres { db.execute("BEGIN", vec![])?; }
    session.opened = true;
    let result = (|| {
    for step in &steps { jmsg("info",step.clone()); }
    for stmt in &ddl {
        db.execute(stmt,vec![])?;
        session.ddl_committed = !dialect.sqlite && !dialect.postgres;
    }
    if !dialect.postgres && !dialect.sqlite {
        if !ddl.is_empty() {
            let engine = if target.kind == "mariadb" { "MariaDB" } else { "MySQL" };
            jmsg("warning",format!("{}: {engine} commits table changes at once, so \"{}\" is kept even if writing the rows fails",item.source,steps.join("; ")));
        }
        db.execute("START TRANSACTION", vec![])?;
    }
    let names = mapped
        .iter()
        .map(|(_, n)| dialect.quote_ident(n))
        .collect::<Vec<_>>()
        .join(", ");
    let marks = (1..=mapped.len()).map(|n|if dialect.postgres{format!("${n}")}else{"?".into()}).collect::<Vec<_>>().join(", ");
    let insert = format!("INSERT INTO {table} ({names}) VALUES ({marks})");
    ddl.push(insert.clone());
    *sql = ddl.join(";\n");
    jmsg("info", format!("Writing rows to {label}"));
    let mut count = 0;
    let kinds=mapped.iter().map(|(_,name)|{
        let ty=structure.as_ref().filter(|_|item.action!="dropCreateTable").and_then(|s|s["columns"].as_array()).and_then(|c|c.iter().find(|c|c["name"].as_str()==Some(name))).and_then(|c|c["type"].as_str()).unwrap_or("TEXT");
        if dialect.sqlite {crate::database::grid::classify_sqlite(ty)} else if dialect.postgres {crate::database::grid::classify_postgres(ty)}else{crate::database::grid::classify_mysql(ty)}
    }).collect::<Vec<_>>();
    let mut visit = |row: Vec<Value>| {
        if *job.lock().unwrap().stop.borrow() {
            return Err(format!(
                "stopped after {count} rows; none of them were kept"
            ));
        }
        count += 1;
        job.lock().unwrap().items[i]["rowsRead"] = json!(count);
        let values=mapped.iter().zip(&kinds).map(|((index,name),kind)|bind_value(row.get(*index).unwrap_or(&Value::Null),*kind,opts.format!="csv")
            .map_err(|reason|format!("Row {}, column {name}: the value {reason}",crate::database::export_routes::with_commas(count as u64)))).collect::<Result<Vec<_>,_>>()?;
        db.execute(&insert,values)?;
        Ok(())
    };
    let warnings=if opts.format=="csv"{csv::read(&mut reader()?, &opts, |_,row|{visit(row)?;Ok(true)})?.warnings}
        else{super::json::read_all(&mut reader()?,&opts,&columns,visit)?};
    if *job.lock().unwrap().stop.borrow() {
        return Err(format!(
            "stopped after {count} rows; none of them were kept"
        ));
    }
    db.execute("COMMIT",vec![])?;
    for warning in warnings {
        jmsg("warning", format!("{}: {warning}", item.source))
    }
    Ok(count)
    })();
    if result.is_err() { let _ = db.execute("ROLLBACK",vec![]); }
    result
}

fn bind_value(value:&Value,kind:crate::database::grid::Kind,from_json:bool)->Result<rusqlite::types::Value,String>{
    use crate::database::grid::Kind;
    use rusqlite::types::Value as Bound;
    use base64::{Engine,engine::general_purpose::STANDARD};
    if value.is_null(){return Ok(Bound::Null)}
    let raw=value["raw"].as_str();
    let text=match value{
        Value::String(s)=>s.clone(),Value::Bool(v)=>v.to_string(),_=>raw.unwrap_or("").into(),
    };
    match kind{
        Kind::Binary=>{
            let encoded=if raw.is_some(){
                let object:Value=serde_json::from_str(&text).map_err(|e|e.to_string())?;
                if object["truncated"]==true{return Err("holds only the start of its bytes (\"truncated\": true)".into())}
                object["$binary"].as_str().map(str::to_owned)
            }else{value.as_str().map(str::to_owned)};
            encoded.and_then(|v|STANDARD.decode(v).ok()).map(Bound::Blob).ok_or_else(||"is not base64, nor a {\"$binary\": …} object".into())
        }
        Kind::Boolean=>match text.trim().to_ascii_lowercase().as_str(){"true"|"1"=>Ok(Bound::Integer(1)),"false"|"0"=>Ok(Bound::Integer(0)),_=>Ok(Bound::Text(text))},
        Kind::Json if from_json && value.is_string()=>Ok(Bound::Text(value.to_string())),
        _=>Ok(Bound::Text(text))
    }
}
