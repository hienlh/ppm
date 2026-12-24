//! Files between a Remote Desktop viewer and this machine, and restarting it (`console-host-files.ts`).
//! The Console Host service never moves files: PPM does, with the signed-in user's own rights, through
//! the same guarded upload every other door uses (`files::system::stage_upload`).
//!
//! - Sending: a file lands in the user's Downloads folder under its own name, numbered when that name
//!   is taken ("report (1).pdf"), never overwriting anything.
//! - Fetching: the files the user copied on this machine (Explorer's Ctrl+C, the clipboard's file
//!   list) are listed, and each one is downloaded through `/api/fs/download/token`.
//! - Restarting the machine: `shutdown /r` with the user's rights, five seconds of warning.
use crate::{
    api::Failure,
    files::system::{finish_upload, stage_upload},
    Server,
};
use axum::http::StatusCode;
use serde_json::{json, Value};

/// How many numbered names are tried before giving up ("report (999).pdf").
const MAX_NUMBERED: u32 = 1000;
/// Longest stored name, in UTF-16 units (`slice(0, 200)`).
const MAX_NAME_UNITS: usize = 200;
/// Most copied files listed at once.
const MAX_COPIED: usize = 500;

/// The name a sent file is stored under: its last path segment, with nothing a path could use
/// (`safeFileName`). `None` when nothing usable is left.
pub(crate) fn safe_file_name(raw: &str) -> Option<String> {
    let last = raw.rsplit(['\\', '/']).next().unwrap_or("");
    // Windows refuses these characters and control codes; a trailing dot or space is dropped by it.
    let replaced: String = last
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    let trimmed = trimmed.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let units: Vec<u16> = trimmed.encode_utf16().take(MAX_NAME_UNITS).collect();
    let cleaned = String::from_utf16_lossy(&units);
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    // Windows device names, with or without an extension: it also treats the superscript digits
    // ¹ ² ³ as port numbers, and CONIN$ / CONOUT$ open the console.
    let stem = cleaned.split('.').next().unwrap_or("").to_lowercase();
    let numbered_port = |p: &str| {
        stem.strip_prefix(p).is_some_and(|d| {
            let mut c = d.chars();
            matches!((c.next(), c.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
        })
    };
    let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") || numbered_port("com") || numbered_port("lpt");
    Some(if device { format!("_{cleaned}") } else { cleaned })
}

/// "name.ext" → "name (n).ext"; a leading-dot name keeps its dot (`numberedName`).
pub(crate) fn numbered_name(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_owned();
    }
    let dotfile_only = name.starts_with('.') && !name[1..].contains('.');
    let ext_at = if dotfile_only { None } else { name.rfind('.').filter(|&i| i > 0) };
    match ext_at {
        Some(i) => format!("{} ({n}){}", &name[..i], &name[i..]),
        None => format!("{name} ({n})"),
    }
}

/// The OS's own answer first (a redirected or localised Downloads), else `~/Downloads` when it exists.
pub(crate) async fn downloads_folder() -> Option<String> {
    if let Some(known) = crate::basic::system_info::host_known_folder("downloads").await {
        return Some(known);
    }
    let fallback = std::path::Path::new(&crate::basic::system_info::user_home_dir()).join("Downloads");
    tokio::fs::metadata(&fallback).await.ok().filter(|m| m.is_dir()).map(|_| fallback.to_string_lossy().into_owned())
}

/// A refusal with the `code` the explorer reads (`fsErrorBody`).
pub(crate) fn refusal(status: StatusCode, message: &str, code: &str) -> axum::response::Response {
    use axum::response::IntoResponse;
    (status, axum::Json(json!({ "ok": false, "error": message, "code": code }))).into_response()
}

/// Streams one sent file into `folder` under its own name, numbered when taken (`saveToDownloads`).
/// A taken name is found out before the body is read, so the body is consumed once.
pub(crate) async fn save_to(s: Server, folder: &str, name: &str, body: axum::body::Body) -> Result<Value, Failure> {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let folder = folder.trim_end_matches(['\\', '/']);
    for n in 0..MAX_NUMBERED {
        let target = format!("{folder}{sep}{}", numbered_name(name, n));
        match stage_upload(s.clone(), target, false).await {
            Ok(stage) => return finish_upload(stage, body, false).await,
            Err(Failure(StatusCode::CONFLICT, msg)) if msg.starts_with("Already exists") => continue,
            Err(e) => return Err(e),
        }
    }
    Err(Failure(StatusCode::CONFLICT, "Too many files with that name in Downloads".into()))
}

/// `PUT /api/console-host/files?name=`: the whole route body, refusals included.
/// `empty`: the request carries no body (TS refuses it after the name and the folder, before any write).
pub(crate) async fn save_to_downloads(
    s: Server,
    raw_name: &str,
    body: axum::body::Body,
    empty: bool,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(name) = safe_file_name(raw_name) else {
        return refusal(StatusCode::BAD_REQUEST, "A file name is required", "EINVAL");
    };
    let Some(folder) = downloads_folder().await else {
        return refusal(StatusCode::CONFLICT, "This machine has no Downloads folder PPM can find", "ENOENT");
    };
    if empty {
        return refusal(StatusCode::BAD_REQUEST, "Missing request body", "EINVAL");
    }
    match save_to(s, &folder, &name, body).await {
        Ok(saved) => (StatusCode::CREATED, crate::api::ok(saved)).into_response(),
        // TS `fsErrorBody` keeps EISDIR for a folder of that name, where `/api/fs`'s `failure` answers EINVAL. A guard
        // refusal stays `failure`'s 403 "Access denied" (EDENIED), as on every filesystem door (rust-rewrite ffa896c82).
        Err(e) if e.0 == StatusCode::BAD_REQUEST && e.1.ends_with(" is a directory") => refusal(e.0, &e.1, "EISDIR"),
        Err(e) => crate::files::system::failure(e),
    }
}

/// The clipboard's file list, read in the user's own session. Base64 on the way out, because
/// PowerShell writes its console in whatever code page is active and a Vietnamese file name would not
/// survive that.
pub(crate) const READ_COPIED_FILES: &str = concat!(
    "$ErrorActionPreference='Stop'; ",
    "$l = Get-Clipboard -Format FileDropList; ",
    "$o = @(foreach ($f in $l) { $i = Get-Item -LiteralPath $f.FullName -ErrorAction SilentlyContinue; if ($i) { [pscustomobject]@{ path = $i.FullName; name = $i.Name; isDir = [bool]$i.PSIsContainer; size = $(if ($i.PSIsContainer) { 0 } else { $i.Length }) } } }); ",
    "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $o -Compress)))",
);

/// Parses what the script prints; anything malformed is dropped, never passed on (`parseCopiedFiles`).
pub(crate) fn parse_copied_files(stdout: &str) -> Vec<Value> {
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(stdout.trim()) else { return Vec::new() };
    let Ok(list) = serde_json::from_slice::<Value>(&bytes) else { return Vec::new() };
    let items = match list {
        Value::Array(a) => a,
        v @ Value::Object(_) => vec![v],
        _ => Vec::new(),
    };
    items
        .iter()
        .filter_map(|it| {
            let path = it.get("path")?.as_str()?;
            let name = it.get("name")?.as_str()?;
            let size = it
                .get("size")
                .and_then(Value::as_f64)
                .filter(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(n))
                .map(|n| n as u64)
                .unwrap_or(0);
            Some(json!({ "path": path, "name": name, "size": size, "isDir": it.get("isDir") == Some(&Value::Bool(true)) }))
        })
        .take(MAX_COPIED)
        .collect()
}

/// `readCopiedFiles`.
pub(crate) async fn read_copied_files() -> Value {
    if !cfg!(windows) {
        return json!({ "supported": false, "files": [] });
    }
    let r = crate::basic::system_info::run(&["powershell.exe", "-NoProfile", "-NonInteractive", "-STA", "-Command", READ_COPIED_FILES], 10_000).await;
    if r.code != Some(0) {
        let error = if r.timed_out { "reading the clipboard timed out" } else { "could not read the clipboard" };
        return json!({ "supported": true, "files": [], "error": error });
    }
    json!({ "supported": true, "files": parse_copied_files(&r.stdout) })
}

pub(crate) const RESTART_COMMAND: [&str; 6] = ["shutdown.exe", "/r", "/t", "5", "/c", "Restarted from PPM Remote Desktop"];

/// Restarts this machine in five seconds, as the signed-in user could from the Start menu (`restartMachine`).
pub(crate) async fn restart_machine() -> Result<(), String> {
    if !cfg!(windows) {
        return Err("restarting from PPM is only offered on Windows".into());
    }
    let r = crate::basic::system_info::run(&RESTART_COMMAND, 10_000).await;
    if r.code == Some(0) {
        Ok(())
    } else {
        Err("Windows refused the restart".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_sent_files() {
        let cases: &[(&str, Option<&str>)] = &[
            ("report.pdf", Some("report.pdf")),
            ("..\\..\\Windows\\win.ini", Some("win.ini")),
            ("../../etc/passwd", Some("passwd")),
            ("a<b>c:d|e?f*.txt", Some("a_b_c_d_e_f_.txt")),
            ("trailing dots... ", Some("trailing dots")),
            ("Báo cáo tháng 11.xlsx", Some("Báo cáo tháng 11.xlsx")),
            ("CON", Some("_CON")),
            ("nul.txt", Some("_nul.txt")),
            ("COM1", Some("_COM1")),
            ("COM¹", Some("_COM¹")),
            ("com².txt", Some("_com².txt")),
            ("LPT³", Some("_LPT³")),
            ("lpt¹.log", Some("_lpt¹.log")),
            ("CONIN$", Some("_CONIN$")),
            ("conout$.txt", Some("_conout$.txt")),
            ("COM10", Some("COM10")),
            ("CONINX", Some("CONINX")),
            ("..", None),
            ("", None),
            ("dir/", None),
            ("tab\there.txt", Some("tab_here.txt")),
        ];
        for (raw, want) in cases {
            assert_eq!(safe_file_name(raw).as_deref(), *want, "{raw:?}");
        }
        assert_eq!(safe_file_name(&"é".repeat(250)).map(|s| s.chars().count()), Some(200));
    }

    #[test]
    fn a_taken_name_is_numbered_before_its_extension() {
        assert_eq!(numbered_name("report.pdf", 0), "report.pdf");
        assert_eq!(numbered_name("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered_name("archive.tar.gz", 1), "archive.tar (1).gz");
        assert_eq!(numbered_name(".env", 1), ".env (1)");
        assert_eq!(numbered_name("README", 3), "README (3)");
    }

    #[test]
    fn the_clipboards_file_list_vietnamese_names_intact() {
        use base64::Engine;
        let b64 = |v: Value| base64::engine::general_purpose::STANDARD.encode(v.to_string());
        let list = json!([
            { "path": "C:\\Users\\a\\Báo cáo.xlsx", "name": "Báo cáo.xlsx", "isDir": false, "size": 1234 },
            { "path": "C:\\Users\\a\\Ảnh", "name": "Ảnh", "isDir": true, "size": 0 },
        ]);
        assert_eq!(
            parse_copied_files(&format!("{}\r\n", b64(list))),
            vec![
                json!({ "path": "C:\\Users\\a\\Báo cáo.xlsx", "name": "Báo cáo.xlsx", "size": 1234, "isDir": false }),
                json!({ "path": "C:\\Users\\a\\Ảnh", "name": "Ảnh", "size": 0, "isDir": true }),
            ]
        );
        // A single file comes out of ConvertTo-Json as an object, not a one-item array.
        assert_eq!(parse_copied_files(&b64(json!({ "path": "C:\\x", "name": "x", "size": 5 }))).len(), 1);
        assert!(parse_copied_files("").is_empty());
        assert!(parse_copied_files("not base64!").is_empty());
        assert_eq!(parse_copied_files(&b64(json!([{ "path": 1, "name": "x" }, { "path": "C:\\y", "name": "y", "size": -3 }]))), vec![json!({ "path": "C:\\y", "name": "y", "size": 0, "isDir": false })]);
    }

    #[test]
    fn restart_is_shutdown_r_with_five_seconds_warning() {
        assert_eq!(RESTART_COMMAND, ["shutdown.exe", "/r", "/t", "5", "/c", "Restarted from PPM Remote Desktop"]);
        if !cfg!(windows) {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            assert_eq!(rt.block_on(restart_machine()), Err("restarting from PPM is only offered on Windows".into()));
            assert_eq!(rt.block_on(read_copied_files()), json!({ "supported": false, "files": [] }));
        }
    }

    #[tokio::test]
    async fn a_sent_file_lands_under_its_own_name_then_numbered_never_overwriting() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let dl = tempfile::tempdir().unwrap();
        let folder = dl.path().canonicalize().unwrap().to_string_lossy().into_owned();
        std::fs::write(dl.path().join("report.pdf"), b"old").unwrap();
        let first = save_to(server.clone(), &folder, "report.pdf", axum::body::Body::from("one")).await.unwrap();
        assert!(first["path"].as_str().unwrap().ends_with("report (1).pdf"), "{first}");
        assert_eq!(first["size"], 3);
        let second = save_to(server, &folder, "report.pdf", axum::body::Body::from("two!")).await.unwrap();
        assert!(second["path"].as_str().unwrap().ends_with("report (2).pdf"), "{second}");
        assert_eq!(std::fs::read(dl.path().join("report.pdf")).unwrap(), b"old");
        assert_eq!(std::fs::read(dl.path().join("report (1).pdf")).unwrap(), b"one");
        assert_eq!(std::fs::read(dl.path().join("report (2).pdf")).unwrap(), b"two!");
    }
}
