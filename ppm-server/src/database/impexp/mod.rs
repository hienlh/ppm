mod csv;
mod json;
mod request;
use self::request::Preview;
use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{json, Value};
use std::os::unix::fs::FileExt;

#[derive(Default)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    warnings: Vec<String>,
}

fn decode(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>, String> {
    use std::borrow::Cow;
    let bom = bytes.get(..2);
    if bom == Some(&[0xff, 0xfe]) || bom == Some(&[0xfe, 0xff]) {
        let little = bom == Some(&[0xff, 0xfe]);
        let invalid = || {
            format!(
                "The file is not UTF-16{} text, though its byte order mark says it is",
                if little { "LE" } else { "BE" }
            )
        };
        if bytes.len() % 2 != 0 {
            return Err(invalid());
        }
        let units = bytes[2..].chunks_exact(2).map(|b| {
            if little {
                u16::from_le_bytes([b[0], b[1]])
            } else {
                u16::from_be_bytes([b[0], b[1]])
            }
        });
        return char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .map(Cow::Owned)
            .map_err(|_| invalid());
    }
    std::str::from_utf8(bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(bytes)).map(Cow::Borrowed).map_err(|_|"The file is not UTF-8 text: save it as UTF-8, or as UTF-16 with a byte order mark, and add it again".into())
}

pub(super) async fn preview(State(s): State<Server>, Path(id): Path<String>, body: Bytes) -> Reply {
    let bad = |msg: String| Failure(StatusCode::BAD_REQUEST, msg);
    let input: Value =
        serde_json::from_slice(&body).map_err(|_| bad("Request body must be JSON".into()))?;
    Preview::parse(&input).map_err(bad)?;
    let upload = s.uploads.hold(&id).ok_or_else(|| {
        Failure(
            StatusCode::NOT_FOUND,
            "The uploaded file is gone. Add it again.".into(),
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let opt = Preview::parse(&input).map_err(bad)?;
        let io = |e: std::io::Error| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        let mut bytes = vec![0; upload.file.metadata().map_err(io)?.len() as usize];
        upload.file.read_exact_at(&mut bytes, 0).map_err(io)?;
        let text = decode(&bytes).map_err(bad)?;
        let mut data = (if opt.format == "csv" {
            csv::preview(&text, &opt)
        } else {
            json::preview(&text, &opt)
        })
        .map_err(bad)?;
        if !opt.columns.is_empty() {
            let indices =
                opt.columns
                    .iter()
                    .map(|(k, _)| {
                        data.columns.iter().position(|c| c == k).ok_or_else(|| {
                            bad(format!("Column \"{k}\" is not in \"{}\"", upload.name))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
            data.rows = data
                .rows
                .into_iter()
                .map(|r| indices.iter().map(|&i| r[i].clone()).collect())
                .collect();
            data.columns = opt.columns.iter().map(|(_, k)| k.to_string()).collect();
        }
        Ok(api::ok(
            json!({"columns":data.columns,"rows":data.rows,"warnings":data.warnings}),
        ))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}
