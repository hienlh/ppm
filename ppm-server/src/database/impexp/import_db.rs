use crate::database::{
    driver,
    introspect_routes::{structure_of, Ready},
};
use mysql_async::prelude::Queryable;
use rusqlite::types::Value;
use tokio::runtime::Handle;
use tokio_postgres::types::{Format, IsNull, ToSql, Type};

// The file decoder runs on a blocking worker. The runtime continues to drive the network clients.
pub(super) enum Database {
    Sqlite(rusqlite::Connection),
    Server(driver::Session),
}

#[derive(Debug)]
struct TextParam(Option<String>);

impl ToSql for TextParam {
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }
    fn to_sql(
        &self,
        _: &Type,
        out: &mut bytes::BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match &self.0 {
            None => Ok(IsNull::Yes),
            Some(text) => {
                out.extend_from_slice(text.as_bytes());
                Ok(IsNull::No)
            }
        }
    }
    tokio_postgres::types::to_sql_checked!();
}

impl Database {
    pub(super) fn open(
        r: &Ready,
        schema: Option<&str>,
        table: &str,
    ) -> Result<(Self, Option<serde_json::Value>), String> {
        if let Some(target) = &r.sqlite {
            let db = target.open(false).map_err(|e| e.1)?;
            db.execute_batch("BEGIN IMMEDIATE")
                .map_err(|e| e.to_string())?;
            let live = crate::database::sqlite_catalog::get_structure(&db, table)
                .map_err(|e| e.to_string())?;
            return Ok((Self::Sqlite(db), live));
        }
        Handle::current().block_on(async {
            let catalog = driver::connect(&r.cfg, true).await.map_err(|e| e.message)?;
            let live = structure_of(catalog, schema, table).await?;
            let conn = driver::connect(&r.cfg, false)
                .await
                .map_err(|e| e.message)?;
            Ok((Self::Server(conn), live))
        })
    }

    pub(super) fn execute(&mut self, sql: &str, values: Vec<Value>) -> Result<(), String> {
        match self {
            Self::Sqlite(c) => c
                .prepare_cached(sql)
                .and_then(|mut st| st.execute(rusqlite::params_from_iter(values)))
                .map(|_| ())
                .map_err(|e| crate::api::Failure::from(e).1),
            Self::Server(driver::Session::Pg(c)) => {
                let params: Vec<_> = values
                    .into_iter()
                    .map(|v| {
                        TextParam(match v {
                            Value::Null => None,
                            Value::Text(s) => Some(s),
                            Value::Integer(i) => Some(i.to_string()),
                            Value::Real(n) => Some(n.to_string()),
                            Value::Blob(bytes) => Some(format!(
                                "\\x{}",
                                crate::database::export_text::hex_lower(&bytes)
                            )),
                        })
                    })
                    .collect();
                let params: Vec<&(dyn ToSql + Sync)> = params.iter().map(|v| v as _).collect();
                Handle::current()
                    .block_on(c.execute(sql, &params))
                    .map(|_| ())
                    .map_err(|e| driver::pg_error(&e, "").message)
            }
            Self::Server(driver::Session::My(c)) => {
                let params: Vec<mysql_async::Value> = values
                    .into_iter()
                    .map(|v| match v {
                        Value::Null => mysql_async::Value::NULL,
                        Value::Blob(b) => b.into(),
                        Value::Text(s) => s.into(),
                        Value::Integer(i) => i.into(),
                        Value::Real(n) => n.into(),
                    })
                    .collect();
                Handle::current()
                    .block_on(async {
                        if params.is_empty() {
                            c.query_drop(sql).await
                        } else {
                            c.exec_drop(sql, params).await
                        }
                    })
                    .map_err(|e| driver::my_error(&e, "").message)
            }
        }
    }
}
