mod cascade;
use super::{audit::Subject, server_routes::refuse, sqlite_target::Target, *};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::types::Value as SqlValue;
use std::time::Instant;

type Row = Map<String, Value>;
struct Change {
    sql: String,
    params: Vec<SqlValue>,
    kind: &'static str,
}
fn list<'a>(body: &'a Value, name: &str) -> Result<&'a [Value], Failure> {
    match &body[name] {
        Value::Null => Ok(&[]),
        Value::Array(a) => Ok(a),
        _ => Err(bad(format!("{name} must be a list"))),
    }
}
fn parameter(column: &str, value: &Value) -> Result<SqlValue, Failure> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::Bool(v) => SqlValue::Integer(i64::from(*v)),
        Value::Number(n) => n
            .as_i64()
            .map(SqlValue::Integer)
            .unwrap_or_else(|| SqlValue::Real(n.as_f64().unwrap_or_default())),
        Value::String(s) => SqlValue::Text(s.clone()),
        v if v["$binary"].is_string() && v["size"].is_number() => {
            if v["truncated"] == true {
                return Err(bad(format!("\"{column}\" holds a value that was only partly loaded, so it cannot be used to find or write the row")));
            }
            SqlValue::Blob(
                STANDARD
                    .decode(v["$binary"].as_str().unwrap_or_default())
                    .map_err(|_| bad("Invalid binary value"))?,
            )
        }
        v => SqlValue::Text(v.to_string()),
    })
}

fn build(db: &Connection, body: &Value) -> Result<Vec<Change>, Failure> {
    if !body.is_object() {
        return Err(bad("Request body must be an object"));
    }
    let table = body["table"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("table is required"))?;
    if !body["schema"].is_null() && !body["schema"].is_string() {
        return Err(bad("schema must be text"));
    }
    let inserts = list(body, "inserts")?;
    let updates = list(body, "updates")?;
    let deletes = list(body, "deletes")?;
    if inserts.len() + updates.len() + deletes.len() > 10000 {
        return Err(bad(
            "A changeset may hold at most 10000 changes; save in smaller batches",
        ));
    }
    let columns = db
        .prepare("SELECT name, type FROM pragma_table_xinfo(?) WHERE hidden != 1")?
        .query_map([table], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    if columns.is_empty() {
        return Err(Failure(
            StatusCode::NOT_FOUND,
            format!("Table not found: {table}"),
        ));
    }
    let has_rowid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? COLLATE NOCASE AND type!='view' AND wr=0)",[table],|r|r.get(0))?;
    let ident = |name: &str, key: bool| {
        if columns.contains_key(name)
            || key
                && has_rowid
                && ["rowid", "_rowid_", "oid"].contains(&name.to_ascii_lowercase().as_str())
        {
            Ok(quote(name))
        } else {
            Err(bad(format!("Table \"{table}\" has no column \"{name}\"")))
        }
    };
    let target = quote(table);
    let mut changes = vec![];
    for (i, v) in inserts.iter().enumerate() {
        let row = v.as_object().ok_or_else(|| {
            bad(format!(
                "Insert {} must be an object of column values",
                i + 1
            ))
        })?;
        let names = row
            .keys()
            .map(|n| ident(n, false))
            .collect::<Result<Vec<_>, _>>()?;
        let params = row
            .iter()
            .map(|(n, v)| parameter(n, v))
            .collect::<Result<Vec<_>, _>>()?;
        let clause = if names.is_empty() {
            "DEFAULT VALUES".into()
        } else {
            format!(
                "({}) VALUES ({})",
                names.join(", "),
                vec!["?"; names.len()].join(", ")
            )
        };
        changes.push(Change {
            kind: "inserted",
            sql: format!("INSERT INTO {target} {clause}"),
            params,
        });
    }
    for (label, items) in [("Update", updates), ("Delete", deletes)] {
        let mut merged: Vec<(Row, Row, Row)> = vec![];
        let mut indices: HashMap<String, usize> = HashMap::new();
        for (i, v) in items.iter().enumerate() {
            if !v.is_object() {
                return Err(bad(format!("{label} {} must be an object", i + 1)));
            }
            let set = if label == "Update" {
                Some(
                    v["set"]
                        .as_object()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| bad(format!("Update {} sets no column", i + 1)))?,
                )
            } else {
                None
            };
            let key = v["key"]
                .as_object()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| bad(format!("{label} {} needs a key", i + 1)))?;
            let index = *indices
                .entry(serde_json::to_string(key)?)
                .or_insert_with(|| {
                    merged.push((key.clone(), Row::new(), Row::new()));
                    merged.len() - 1
                });
            if let Some(set) = set {
                merged[index].1.extend(set.clone());
                if let Some(original) = v.get("original") {
                    for (n, value) in original.as_object().ok_or_else(|| {
                        bad(format!("Update {}: original must be an object", i + 1))
                    })? {
                        merged[index]
                            .2
                            .entry(n.clone())
                            .or_insert_with(|| value.clone());
                    }
                }
            }
        }
        for (key, set, original) in merged {
            let mut params = vec![];
            let mut assignments = vec![];
            for (n, v) in &set {
                assignments.push(format!("{} = ?", ident(n, false)?));
                params.push(parameter(n, v)?);
            }
            let mut conditions = vec![];
            for (n, v) in key {
                let name = ident(&n, true)?;
                if v.is_null() {
                    conditions.push(format!("{name} IS NULL"));
                } else {
                    conditions.push(format!("{name} = ?"));
                    params.push(parameter(&n, &v)?);
                }
            }
            for (n, v) in original {
                if set.contains_key(&n)
                    && !v.is_object()
                    && !v.is_array()
                    && !columns.get(&n).is_some_and(|t| {
                        let t = t.to_uppercase();
                        t.contains("JSON") || t.contains("BLOB")
                    })
                {
                    conditions.push(format!("{} IS ?", ident(&n, false)?));
                    params.push(parameter(&n, &v)?);
                }
            }
            let head = if label == "Update" {
                format!("UPDATE {target} SET {}", assignments.join(", "))
            } else {
                format!("DELETE FROM {target}")
            };
            changes.push(Change {
                sql: format!("{head} WHERE {}", conditions.join(" AND ")),
                params,
                kind: if label == "Update" {
                    "updated"
                } else {
                    "deleted"
                },
            });
        }
    }
    Ok(changes)
}

pub(super) async fn apply(
    s: Server,
    t: Target,
    headers: axum::http::HeaderMap,
    body: Value,
) -> Result<Response, Failure> {
    let home = s.home.clone();
    let readonly = t.readonly;
    super::sqlite_target::with_file(t,false,move|db,t|{
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        let started=Instant::now();
        let tx=db.transaction()?;
        let (changes,_)=cascade::prepare(&tx,&body,build(&tx,&body)?)?;
        let total=changes.len();
        let mut result=json!({"inserted":0,"updated":0,"deleted":0,"cascaded":0,"executionTimeMs":0});
        let path=t.file_name(&tx).to_owned();
        let subject=Subject{id:t.subject().id,name:&path,db_type:"sqlite"};
        let script=changes.iter().map(|c|display(&tx,c).map(|s|format!("{s};"))).collect::<Result<Vec<_>,_>>()?.join("\n");
        let mut audit_params=json!({"table":body["table"],"schema":body.get("schema"),"inserts":list(&body,"inserts")?.len(),"updates":list(&body,"updates")?.len(),"deletes":list(&body,"deletes")?.len()});
        if list(&body,"cascade")?.len()>0 {audit_params["cascade"]=body["cascade"].clone();}
        let ops:Vec<_>=["insert","update","delete"].into_iter().filter(|op|audit_params[format!("{op}s")].as_u64().unwrap_or(0)>0).collect();
        let op=if ops.len()==1{ops[0]}else{"script"};
        if readonly {
            let mut response=refuse(StatusCode::FORBIDDEN,super::changeset_routes::READONLY_SAVE);
            audit::record(&home,&subject,&headers,audit::Entry{sql:&script,source:"grid",operation:op,params:Some(audit_params.clone()),status:"blocked",error:Some(super::changeset_routes::READONLY_SAVE),count:None,duration:started.elapsed().as_millis(),result:None},&mut response);
            return Ok(response);
        }
        let log=|error:Option<&str>,count:Option<u64>,mut response:Response|{
            if total>0 { audit::record(&home,&subject,&headers,audit::Entry{sql:&script,source:"grid",operation:op,params:Some(audit_params.clone()),status:if error.is_some(){"error"}else{"ok"},error,count,duration:started.elapsed().as_millis(),result:None},&mut response); }
            response
        };
        for(index,change) in changes.into_iter().enumerate(){
            let mut stmt=tx.prepare(&change.sql)?;
            for(i,v) in change.params.iter().enumerate(){stmt.raw_bind_parameter(i+1,v)?;}
            let display=stmt.expanded_sql().unwrap_or_else(||change.sql.clone());
            let failure=match stmt.raw_execute(){
                Ok(n) if matches!(change.kind,"inserted"|"cascaded") || n==1=>{result[change.kind]=json!(result[change.kind].as_u64().unwrap_or_default()+n as u64);continue;}
                Ok(0)=>("The row was changed or deleted by someone else since it was loaded".into(),Some(0)),
                Ok(n)=>(format!("The key matched {n} rows instead of one"),Some(n)),
                Err(e)=>(e.to_string(),None),
            };
            let mut data=json!({"statementCount":total,"statementIndex":index,"sql":display});
            if let Some(n)=failure.1 {data["affected"]=json!(n);}
            let hint=if failure.1==Some(0){" Reload to see its current values."}else{""};
            let message=format!("Statement {} of {total} failed: {}. Nothing was saved.{hint}\n{display}",index+1,failure.0);
            return Ok(log(Some(&message),None,(if failure.1.is_some(){StatusCode::CONFLICT}else{StatusCode::BAD_REQUEST},Json(json!({"ok":false,"error":message,"data":data}))).into_response()));
        }
        if let Err(e)=tx.commit(){let message=format!("The commit failed: {e}. Nothing was saved.");return Ok(log(Some(&message),None,(StatusCode::BAD_REQUEST,Json(json!({"ok":false,"error":message,"data":{"statementCount":total}}))).into_response()));}
        result["executionTimeMs"]=json!(started.elapsed().as_millis());
        let count=["inserted","updated","deleted","cascaded"].iter().filter_map(|k|result[k].as_u64()).sum();
        Ok(log(None,Some(count),api::ok(result).into_response()))
    }).await
}

fn display(db: &Connection, c: &Change) -> Result<String, Failure> {
    let mut stmt = db.prepare(&c.sql)?;
    for (i, v) in c.params.iter().enumerate() {
        stmt.raw_bind_parameter(i + 1, v)?;
    }
    Ok(stmt.expanded_sql().unwrap_or_else(|| c.sql.clone()))
}

pub(super) async fn preview(t: Target, body: Value) -> Reply {
    super::sqlite_target::with_file(t, true, move |db, _| {
        let (changes, refs) = cascade::prepare(db, &body, build(db, &body)?)?;
        let mut lines = vec![];
        for change in changes.iter().filter(|c| c.kind != "cascaded") {
            lines.push(format!("{};", display(db, change)?));
        }
        Ok(api::ok(
            json!({"script":lines.join("\n"),"statementCount":lines.len(),"references":refs}),
        ))
    })
    .await
}
