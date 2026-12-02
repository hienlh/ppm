mod csv;
mod json;
mod json_scan;
pub(crate) mod jobs;
pub(super) mod import;
mod import_db;
pub(super) mod export;
mod request;
mod text;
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

#[derive(Default)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
    warnings: Vec<String>,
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
        let mut text = text::Text::new(text::Positioned {
            file: &upload.file,
            offset: 0,
        })
        .map_err(bad)?;
        let mut data = (if opt.format == "csv" {
            csv::preview(&mut text, &opt)
        } else {
            json::preview(&mut text, &opt)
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

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::*;
    #[cfg(target_os = "linux")]
    use std::{
        fs,
        io::Write,
        process::Command,
        sync::{Arc, Barrier},
    };

    // Measure a fresh test process so other tests' high-water marks cannot mask a regression.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "peak RSS check requires Linux /proc/self/status"
    )]
    fn concurrent_previews_bound_peak_memory() {
        #[cfg(not(target_os = "linux"))]
        {
            panic!("peak RSS check requires Linux /proc/self/status");
        }
        #[cfg(target_os = "linux")]
        {
            const MARKER: &str = "PPM_TEST_PREVIEW_RSS_CHILD";
            if std::env::var_os(MARKER).is_none() {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "database::impexp::tests::concurrent_previews_bound_peak_memory",
                    ])
                    .env(MARKER, "1")
                    .status()
                    .unwrap();
                assert!(status.success());
                return;
            }
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(b"[").unwrap();
            for i in 0..1000 {
                file.write_all(if i == 100 {
                    br#"{"n":1,"late":true},"#
                } else {
                    br#"{"n":1},"#
                })
                .unwrap();
            }
            let block = [b' '; 64 * 1024];
            for _ in 0..(120 * 16) {
                file.write_all(&block).unwrap();
            }
            file.write_all(br#"{"tail":true}]"#).unwrap();
            let peak = || {
                fs::read_to_string("/proc/self/status")
                    .unwrap()
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("VmHWM:")
                            .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
                    })
                    .unwrap()
            };
            let baseline = peak();
            let start = Arc::new(Barrier::new(4));
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    let file = &file;
                    let start = start.clone();
                    scope.spawn(move || {
                        let raw = json!({"format":"json"});
                        let options = Preview::parse(&raw).unwrap();
                        let mut reader = text::Text::new(text::Positioned { file, offset: 0 }).unwrap();
                        start.wait();
                        let rows = json::preview(&mut reader, &options).unwrap();
                        assert_eq!(rows.rows.len(), 100);
                        assert_eq!(rows.columns, ["n", "late"]);
                    });
                }
            });
            assert!(
                peak().saturating_sub(baseline) < 32 * 1024,
                "four readers added more than 32 MiB to peak RSS"
            );
        }
    }
}
