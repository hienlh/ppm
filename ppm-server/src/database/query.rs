use super::*;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::time::Instant;

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) if n.unsigned_abs() > 9_007_199_254_740_991 => json!(n.to_string()),
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(n) if n.is_infinite() => json!(if n.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }),
        ValueRef::Real(n) => json!(n),
        ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
        ValueRef::Blob(b) => {
            let mut value =
                json!({"$binary":STANDARD.encode(&b[..b.len().min(65536)]),"size":b.len()});
            if b.len() > 65536 {
                value["truncated"] = json!(true);
            }
            value
        }
    }
}

pub(super) async fn execute(
    State(s): State<Server>,
    Query(q): Query<Params>,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    with_connection(s,q,OpenFlags::SQLITE_OPEN_READ_WRITE,move|db,q|{
        let sql=body["sql"].as_str().filter(|s|!s.is_empty()).ok_or_else(||bad("sql is required"))?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        db.authorizer(Some(|ctx:AuthContext<'_>| match ctx.action {
            AuthAction::Attach{..}|AuthAction::Detach{..}=>Authorization::Deny,
            _=>Authorization::Allow,
        }))?;
        let started=Instant::now();
        let mut stmt=match db.prepare(sql) {
            Err(rusqlite::Error::SqliteFailure(e,_)) if e.code==rusqlite::ErrorCode::AuthorizationForStatementDenied => {
                return Ok((StatusCode::BAD_REQUEST,Json(json!({"ok":false,"error":"ATTACH and DETACH are not allowed","code":"EINVAL"}))).into_response());
            }
            other=>other?,
        };
        let mut columns:Vec<_>=stmt.columns().map(|col|json!({"name":col.name(),"type":col.decl_type().unwrap_or("")})).collect();
        let mut rows=Vec::new();
        let select=!columns.is_empty();
        let mut truncated=false;
        let changed=if select {
            let cap=if q.get("project").is_some_and(|p|!p.trim().is_empty()) {usize::MAX} else {1000};
            let mut cursor=stmt.query([])?;
            while let Some(row)=cursor.next()? {
                if rows.len()==cap {truncated=true; break;}
                let mut values=Vec::with_capacity(columns.len());
                for (i,column) in columns.iter_mut().enumerate(){
                    let v=row.get_ref(i)?;
                    if rows.is_empty() && column["type"]=="" {
                        column["type"]=json!(match v {ValueRef::Null=>"NULL",ValueRef::Integer(_)=>"INTEGER",ValueRef::Real(_)=>"FLOAT",ValueRef::Text(_)=>"TEXT",ValueRef::Blob(_)=>"BLOB"});
                    }
                    values.push(cell(v));
                }
                rows.push(values);
            }
            0
        } else {stmt.execute([])?};
        let mut data=json!({"columns":columns,"rows":rows,"rowsAffected":changed,"changeType":if select {"select"} else {"modify"},"executionTimeMs":started.elapsed().as_millis()});
        if truncated {data["truncated"]=json!(true);}
        Ok(api::ok(data).into_response())
    }).await
}
