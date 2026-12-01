use super::{
    jobs::{Job, Output},
    request,
};
use crate::{
    api::{self, Failure},
    database::{
        audit, export_routes,
        export_text::{job_writer, ExCol, Format, Out, WriterOptions, Xlsx},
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
    let options=request::export_options(&body).map_err(api::bad)?;
    let single = format == Format::Xlsx && options.single_workbook;
    let src = &body["source"];
    let is_query = src["type"] == "query";
    if !is_query && src["type"] != "database" {
        return Err(api::bad("source.type must be database or query"));
    }
    let schema = request::text(src, "schema", "schema").map_err(api::bad)?;
    let schema = if schema.is_empty() {
        r.postgres.then(|| "public".into())
    } else {
        Some(schema.to_owned())
    };
    let query_item;
    let mut query = None;
    let tables = if is_query {
        let sql = src["sql"].as_str().filter(|q| !q.trim().is_empty()).ok_or_else(||api::bad("The query is empty"))?;
        if sql.encode_utf16().count()>1_000_000 {return Err(api::bad("The query is longer than 1,000,000 characters"))}
        query=Some(sql.to_owned());
        query_item=vec![json!({"name":"query","target":src["target"],"columns":src["columns"]})];
        &query_item
    } else {src["tables"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| api::bad("Choose at least one table or view"))?};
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
        let label = if is_query {"The query".into()}else{format!("\"{name}\"")};
        let file = if single {
            let sheet = request::text(t,"target",&format!("{label}: the target")).map_err(api::bad)?.trim();
            if sheet.is_empty() { name } else { sheet }
        } else { file_name(&t["target"], &label)? };
        if !single && !seen.insert(file.to_lowercase()) {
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
    let caller = audit::Caller::of(&headers);
    if let Some(raw)=&query {
        use crate::database::{sqlsplit, readonly::is_read_only_query};
        let dialect=if r.sqlite.is_some(){sqlsplit::Dialect::Sqlite}else if r.postgres{sqlsplit::Dialect::Postgres}else{sqlsplit::Dialect::Mysql};
        let statements=sqlsplit::split_sql_statements(raw,dialect,Default::default());
        if statements.len()!=1{return Err(api::bad("Export runs one query: remove the statements after the first"))}
        if !is_read_only_query(raw,dialect){
            if r.readonly{
                let message="Connection is readonly — only SELECT queries allowed. Change this in PPM web UI.";
                let mut params=json!({"format":format.extension(),"target":pairs[0].1});
                if let Some(d)=q.get("database").filter(|s|!s.is_empty()){params["database"]=json!(d);}
                audit::insert(&s.home,&r.subject(),&caller,&audit::Entry{sql:raw,source:"export",operation:"select",params:Some(params),status:"blocked",error:Some(message),count:None,result:None,duration:0})?;
                return Err(Failure(StatusCode::FORBIDDEN,message.into()))
            }
            return Err(api::bad("Export runs a query that only reads — SELECT, WITH, VALUES, SHOW — and never one that writes"))
        }
        query=statements.into_iter().next();
    }
    let zip=if body["zip"].is_null(){None}else{
        if !body["zip"].is_object(){return Err(api::bad("zip must be an object"))}
        let n=file_name(&body["zip"]["name"],"zip")?;
        Some(if n.to_ascii_lowercase().ends_with(".zip"){n.to_owned()}else{format!("{n}.zip")})
    };
    let dir = tempfile::tempdir().map_err(internal)?;
    let path = dir.path().to_owned();
    let (id, job) = s.impexp_jobs.start("export", &pairs)?;
    job.lock().unwrap().directory = Some(dir);
    let answer = api::ok(json!({"jobId":id}));
    tokio::spawn(async move {
        let mut workbook = single.then(|| Xlsx::new("", Vec::new()));
        if single { job.lock().unwrap().message("info", "Writing file data.xlsx"); }
        let item_count = pairs.len();
        for (i, ((table, file), map)) in pairs.into_iter().zip(mappings).enumerate() {
            let started = Instant::now();
            let mut params = json!({"job":id,"format":format.extension(),"target":file,"table":table,"schema":schema});
            if let Some(name)=&zip{params["zip"]=json!(name)}
            if is_query {let obj=params.as_object_mut().unwrap();obj.remove("table");obj.remove("schema");}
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
            let mut sql = query.clone().unwrap_or_else(||format!(
                "SELECT * FROM {}",
                dialect.qualify(&table, schema.as_deref())
            ));
            {
                let mut j = job.lock().unwrap();
                j.items[i]["state"] = json!("running");
                j.message(
                    "info",
                    &format!(
                        "Reading {}",
                        if is_query {"query".to_owned()}else{schema
                            .as_ref()
                            .map(|s| format!("{s}.{table}"))
                            .unwrap_or_else(|| table.clone())}
                    ),
                );
            }
            let result = write_table(
                &r,
                &job,
                i,
                &table,
                query.as_deref(),
                schema.clone(),
                &map,
                &file,
                path.join(if single { "workbook".into() } else { i.to_string() }),
                format,
                &mut sql,
                &options,
                workbook.as_mut(),
                i + 1 == item_count,
            )
            .await;
            let (err, n, stopped) = {
                let mut j = job.lock().unwrap();
                let n = j.items[i]["rowsRead"].as_u64().unwrap_or(0);
                let stopped = *j.stop.borrow();
                let err = match result {
                    Ok(output) => {
                        if !single || i + 1 == item_count { j.files.push(output); }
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
                if single {
                    let _ = tokio::fs::remove_file(path.join("workbook")).await;
                    if !stopped { job.lock().unwrap().message("warning", "data.xlsx was not kept: it would miss what failed"); }
                }
                s.impexp_jobs
                    .finish(&job, if stopped { "stopped" } else { "error" });
                return;
            }
        }
        if let Some(name)=zip {
            let handle=job.clone();
            let result=tokio::task::spawn_blocking(move||archive(handle,path,&name)).await;
            if !matches!(result,Ok(Ok(()))){
                let stopped=*job.lock().unwrap().stop.borrow();
                s.impexp_jobs.finish(&job,if stopped{"stopped"}else{"error"});return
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

fn archive(job:Arc<Mutex<Job>>,dir:PathBuf,name:&str)->Result<(),String>{
    use std::io::{Read,Write};
    let (files,stop)={
        let mut j=job.lock().unwrap();
        j.message("info",&format!("Writing file {name}"));
        (j.files.iter().map(|f|(f.name.clone(),f.path.clone())).collect::<Vec<_>>(),j.stop.subscribe())
    };
    let out=dir.join("zip");
    let result=(||->Result<u64,std::io::Error>{
        let mut zip=zip::ZipWriter::new_stream(std::fs::File::create(&out)?);
        let options=zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).compression_level(Some(5));
        let mut bytes=[0;65536];
        for (filename,path) in &files{
            zip.start_file(filename,options)?;
            let mut input=std::fs::File::open(path)?;
            loop{
                if *stop.borrow(){return Err(std::io::Error::other("Stopped"))}
                let n=input.read(&mut bytes)?;
                if n==0{break}
                zip.write_all(&bytes[..n])?;
            }
        }
        zip.finish()?;
        Ok(std::fs::metadata(&out)?.len())
    })();
    match result{
        Ok(size)=>{
            let mut j=job.lock().unwrap();
            j.files=vec![Output{name:name.into(),size,path:out,content_type:"application/zip"}];
            let digits=size.to_string();
            let number=digits.as_bytes().rchunks(3).rev().map(|c|std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(",");
            j.message("info",&format!("ZIP file created ({number} total bytes)"));
            drop(j);
            for (_,path) in files{let _=std::fs::remove_file(path);}
            Ok(())
        }
        Err(e)=>{
            let _=std::fs::remove_file(out);
            if !*stop.borrow(){job.lock().unwrap().message("error",&format!("{name}: {e}"))}
            Err(e.to_string())
        }
    }
}

async fn write_table(
    r: &Ready,
    job: &Arc<Mutex<Job>>,
    i: usize,
    table: &str,
    query: Option<&str>,
    schema: Option<String>,
    map: &[(String, String)],
    file: &str,
    path: PathBuf,
    format: Format,
    sql: &mut String,
    options: &WriterOptions,
    mut workbook: Option<&mut Xlsx>,
    last: bool,
) -> Result<Output, String> {
    let d = Dialect {
        postgres: r.postgres,
        sqlite: r.sqlite.is_some(),
    };
    let (built, mut cols) = if let Some(query)=query{
        let owned=query.to_owned();
        (grid::Built{sql:owned.clone(),display_sql:owned.clone(),rebuild:Box::new(move |_|Ok(owned.clone())),params:vec![]},vec![])
    } else {
    let mut conn = grid_routes::open(r).await.map_err(|e| e.message)?;
    let found = grid_routes::load_table(&mut conn, table, schema.as_deref()).await;
    grid_routes::close(conn).await;
    let found = found.map_err(|e| e.answer().1)?;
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
    let (built, columns) = grid::build_export_select(d, &found.columns, &req).map_err(|e| e.0)?;
    (built,columns.into_iter().map(|c|ExCol{name:c.name,kind:c.kind}).collect())};
    *sql = built.display_sql.clone();
    let mut stop = job.lock().unwrap().stop.subscribe();
    let mut read = tokio::select! {r=export_routes::start_reading(r,built)=>r.map_err(|e|e.message)?,_=stop.wait_for(|v|*v)=>return Err("Stopped".into())};
    if query.is_some(){
        cols=std::mem::take(&mut read.columns);
        if cols.is_empty(){return Err("The statement gives no result to export".into())}
        let mut used=HashSet::new();
        for (i,c) in cols.iter_mut().enumerate(){
            if c.name.is_empty(){c.name=format!("col{}",i+1)}
            let base=c.name.clone();
            for n in 1..{if used.insert(c.name.clone()){break}c.name=format!("{base}_{n}");}
        }
    }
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
    let output_columns = picked.iter().map(|(index, name)| ExCol {
        name: name.clone(), kind: cols[*index].kind,
    }).collect();
    let single = workbook.is_some();
    let mut ordinary;
    let encoder: &mut dyn Out = if let Some(book) = workbook.as_deref_mut() {
        book.select_table(file, output_columns);
        book
    } else {
    ordinary = job_writer(
        format,
        d,
        if format == Format::Xlsx {
            "Sheet1"
        } else if query.is_some(){
            file.strip_suffix(&format!(".{}",format.extension())).filter(|s|!s.is_empty()).unwrap_or(file)
        } else {
            table
        },
        output_columns,
        options,
    );
    &mut *ordinary
    };
    if !single {
    job.lock()
        .unwrap()
        .message("info", &format!("Writing file {file}"));
    }
    let mut output = tokio::fs::OpenOptions::new().create(true).append(true).open(&path)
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
    bytes = if single && !last { workbook.unwrap().end_table() } else { encoder.finish() };
    output.write_all(&bytes).await.map_err(|e| e.to_string())?;
    size += bytes.len() as u64;
    output.flush().await.map_err(|e| e.to_string())?;
    if single { size = output.metadata().await.map_err(|e| e.to_string())?.len(); }
    Ok(Output {
        name: if single { "data.xlsx".into() } else { file.into() },
        size,
        path,
        content_type: format.content_type(),
    })
}
