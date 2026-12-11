//! What the supervisor does when PPM's TS data is too old for this version to import (ppm/95 T11).
//!
//! The importer takes data from PPM 0.26.52 on (TS schema v88, `import::adopt::MIN_TS_SCHEMA`). A machine on an older
//! release that installs this version (by hand, or 0.26's own update, which only ever asks for `latest`) is refused.
//! Exiting would have the service manager start it again every few seconds, so the supervisor stays up instead and
//! does nothing else: no import, no server, no tunnel, no autostart rewrite, nothing written but `status.json` and
//! the log. It answers on PPM's port: `/api/*` (health included) with a 503 that names the problem, every other path
//! with a page saying what to do. `status.json` carries `state: "waiting"` and the same text in `pauseReason`, which
//! `ppm status`, `ppm start` and `ppm restart` print.
//!
//! The way out is two steps: the latest PPM 0.27, started once, brings the data up to its own schema; then this
//! version again. When the npm package this binary came with is replaced (the user installed 0.27), the supervisor
//! exits, so a service manager starts the new install at once; without one, `ppm start` does.
//!
//! The takeover from TS (`ts_upgrade`) ran before the import refused, and recorded that it did. That record is
//! removed here: the user runs 0.27 again, and the start of this version after it must hand over from 0.27's
//! supervisor and stop its edge and tunnel as the first start did, or 0.27's `ppm restart` handoff times out and its
//! edge and tunnel keep running.
use super::{sd_notify, state, write_log_line, SupervisorOpts};
use crate::ops::upgrade::VERSION;
use axum::{
    http::{header, StatusCode, Uri},
    response::IntoResponse,
    Router,
};
use serde_json::json;
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// How often the supervisor looks at the package it was installed from.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// What the user is told, one line each: what is wrong, then the two steps with their commands.
pub(crate) fn instructions(ts_db: &str, ts_schema: i64) -> Vec<String> {
    vec![
        format!(
            "PPM's data ({ts_db}, schema v{ts_schema}) is from PPM 0.26.51 or older; PPM {VERSION} takes over data from \
             PPM 0.26.52 or later. Nothing was changed."
        ),
        "Upgrade in two steps:".into(),
        "1. Install the latest PPM 0.27 and let it start once:".into(),
        "     bun i -g @hienlh/ppm@0.27      (installed with bun)".into(),
        "     npm i -g @hienlh/ppm@0.27      (installed with npm)".into(),
        "   PPM restarts as 0.27 by itself; if it does not, run: ppm start".into(),
        format!("2. Then install PPM {VERSION} again and restart:"),
        format!("     bun i -g @hienlh/ppm@{VERSION}      (installed with bun)"),
        format!("     npm i -g @hienlh/ppm@{VERSION}      (installed with npm)"),
        "     ppm restart".into(),
    ]
}

/// The version of the npm package this binary was installed with, read from the main package `@hienlh/ppm`. bun
/// installs the platform package beside it (`node_modules/@hienlh/ppm-<platform>/ppm`, the main package at
/// `node_modules/@hienlh/ppm`); npm nests it inside (`@hienlh/ppm/node_modules/@hienlh/ppm-<platform>/ppm`). `None` when
/// the binary was not installed either way.
pub(crate) fn installed_main_version(exe: &Path) -> Option<String> {
    let scope = exe.parent()?.parent()?;
    let beside = scope.join("ppm").join("package.json");
    let around = scope.parent().and_then(Path::parent).map(|main| main.join("package.json"));
    [Some(beside), around].into_iter().flatten().find_map(|manifest| {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(manifest).ok()?).ok()?;
        (v.get("name")?.as_str()? == "@hienlh/ppm").then(|| v.get("version")?.as_str().map(str::to_owned))?
    })
}

/// Whether the install the wait began in has been replaced: the main package names another version in two readings in
/// a row. A package that cannot be read (an install in progress removes it for a while) is never a reason, nor is a
/// binary that was not installed from npm.
pub(crate) fn install_replaced(at_start: Option<&str>, previous: Option<&str>, now: Option<&str>) -> bool {
    match (at_start, previous, now) {
        (Some(a), Some(p), Some(n)) => p == n && n != a,
        _ => false,
    }
}

fn html_page(lines: &[String]) -> String {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body: Vec<String> = lines.iter().map(|l| escape(l)).collect();
    format!(
        r#"<!DOCTYPE html>
<html><head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>PPM - Update needed</title>
  <style>
    body {{ font-family: system-ui; display: flex; justify-content: center; align-items: center; min-height: 100vh;
           margin: 0; background: #1a1a2e; color: #e0e0e0; }}
    .card {{ padding: 2rem; max-width: 46rem; }}
    h1 {{ font-size: 1.5rem; margin-bottom: 1rem; }}
    pre {{ white-space: pre-wrap; font-size: 0.9rem; line-height: 1.5; }}
  </style>
</head><body>
  <div class="card">
    <h1>PPM {VERSION} cannot start yet</h1>
    <pre>{}</pre>
  </div>
</body></html>"#,
        body.join("\n")
    )
}

/// The HTTP answer for any request while waiting.
pub(crate) fn answer(path: &str, lines: &[String]) -> (StatusCode, &'static str, String) {
    if path.starts_with("/api/") || path == "/api" {
        let body = json!({ "status": "waiting", "error": lines.join("\n") }).to_string();
        (StatusCode::SERVICE_UNAVAILABLE, "application/json", body)
    } else {
        (StatusCode::OK, "text/html; charset=utf-8", html_page(lines))
    }
}

fn exit_wait(home: &Path, why: &str) -> ! {
    write_log_line(home, "INFO", why);
    // Nothing ran, so nothing is left to record; a command that asked for the exit must not reach the next start.
    let _ = fs::remove_file(state::status_file(home));
    let _ = fs::remove_file(state::cmd_file(home));
    std::process::exit(0);
}

/// Waits instead of starting, as the module says; returns only through `process::exit`.
pub(crate) async fn hold(home: &Path, opts: &SupervisorOpts, ts_db: &str, ts_schema: i64) -> ! {
    let lines = Arc::new(instructions(ts_db, ts_schema));
    let text = lines.join("\n");
    if let Err(e) = super::ts_upgrade::forget(home) {
        write_log_line(home, "WARN", &format!("Cannot remove {}: {e}", super::ts_upgrade::DONE_MARKER));
    }
    write_log_line(home, "ERROR", &format!("Not starting, waiting: {}", lines[0]));
    eprintln!("✗ {text}");
    let _ = state::write_status(
        home,
        &json!({
            "supervisorPid": std::process::id(),
            "port": opts.port,
            "host": opts.host,
            "state": "waiting",
            "pauseReason": text,
        }),
    );
    let _ = sd_notify::sd_notify(&format!("{}\nSTATUS=Waiting: PPM's data is too old to take over", sd_notify::ready_state_here()));

    let ip: IpAddr = match opts.host.as_str() {
        "localhost" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        other => other.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    };
    let addr = SocketAddr::new(ip, opts.port);
    let page_lines = lines.clone();
    let log_home = home.to_path_buf();
    tokio::spawn(async move {
        let mut said = false;
        let listener = loop {
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => break l,
                Err(e) => {
                    if !said {
                        write_log_line(&log_home, "WARN", &format!("Waiting page: cannot listen on {addr} yet ({e}); trying again"));
                        said = true;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        };
        let app = Router::new().fallback(move |uri: Uri| {
            let lines = page_lines.clone();
            async move {
                let (status, kind, body) = answer(uri.path(), &lines);
                (status, [(header::CONTENT_TYPE, kind)], body).into_response()
            }
        });
        let _: Result<(), _> = axum::serve(listener, app).await;
    });

    let exe: Option<PathBuf> = std::env::current_exe().ok();
    let at_start = exe.as_deref().and_then(installed_main_version);
    let mut previous = at_start.clone();
    let mut watch = tokio::time::interval(WATCH_EVERY);
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
        let mut usr1 = signal(SignalKind::user_defined1()).expect("SIGUSR1 handler");
        let mut usr2 = signal(SignalKind::user_defined2()).expect("SIGUSR2 handler");
        loop {
            tokio::select! {
                _ = term.recv() => exit_wait(home, "SIGTERM while waiting: exiting"),
                _ = int.recv() => exit_wait(home, "SIGINT while waiting: exiting"),
                _ = usr1.recv() => exit_wait(home, "Restart asked for (SIGUSR1) while waiting: exiting"),
                _ = usr2.recv() => exit_wait(home, "Restart asked for (SIGUSR2) while waiting: exiting"),
                _ = watch.tick() => {
                    let now = exe.as_deref().and_then(installed_main_version);
                    if install_replaced(at_start.as_deref(), previous.as_deref(), now.as_deref()) {
                        exit_wait(home, &format!(
                            "The PPM package was replaced ({} → {}): exiting so the new install starts",
                            at_start.as_deref().unwrap_or("?"),
                            now.as_deref().unwrap_or("?")
                        ));
                    }
                    previous = now;
                }
            }
        }
    }
    #[cfg(not(unix))]
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => exit_wait(home, "Ctrl-C while waiting: exiting"),
            _ = watch.tick() => {
                let now = exe.as_deref().and_then(installed_main_version);
                if install_replaced(at_start.as_deref(), previous.as_deref(), now.as_deref()) {
                    exit_wait(home, "The PPM package was replaced: exiting so the new install starts");
                }
                previous = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instructions_name_the_schema_the_floor_and_both_steps_for_bun_and_npm() {
        let lines = instructions("ppm.db", 79);
        let all = lines.join("\n");
        assert!(lines[0].contains("ppm.db, schema v79") && lines[0].contains("0.26.52") && lines[0].contains("Nothing was changed"));
        assert!(all.contains("bun i -g @hienlh/ppm@0.27") && all.contains("npm i -g @hienlh/ppm@0.27"));
        assert!(all.contains(&format!("bun i -g @hienlh/ppm@{VERSION}")) && all.contains(&format!("npm i -g @hienlh/ppm@{VERSION}")));
        assert!(all.contains("ppm restart") && all.contains("ppm start"));
        let first = all.find("@0.27 ").unwrap();
        let second = all.find(&format!("@{VERSION}")).unwrap();
        assert!(first < second, "the 0.27 step comes first");
    }

    #[test]
    fn the_installed_version_is_read_from_the_main_package_in_bun_and_npm_layouts() {
        // bun: the platform package beside the main one.
        let dir = tempfile::tempdir().unwrap();
        let scope = dir.path().join("node_modules/@hienlh");
        fs::create_dir_all(scope.join("ppm-linux-x64")).unwrap();
        fs::create_dir_all(scope.join("ppm")).unwrap();
        let exe = scope.join("ppm-linux-x64/ppm");
        assert_eq!(installed_main_version(&exe), None);
        fs::write(scope.join("ppm/package.json"), r#"{"name":"@hienlh/ppm","version":"0.28.0-beta.1"}"#).unwrap();
        assert_eq!(installed_main_version(&exe).as_deref(), Some("0.28.0-beta.1"));
        // bun's own global manifest two levels up is not the main package.
        fs::write(dir.path().join("package.json"), r#"{"dependencies":{"@hienlh/ppm":"0.28.0"}}"#).unwrap();
        assert_eq!(installed_main_version(&exe).as_deref(), Some("0.28.0-beta.1"));

        // npm: the platform package nested in the main one.
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("lib/node_modules/@hienlh/ppm");
        fs::create_dir_all(main.join("node_modules/@hienlh/ppm-linux-x64")).unwrap();
        let exe = main.join("node_modules/@hienlh/ppm-linux-x64/ppm");
        assert_eq!(installed_main_version(&exe), None);
        fs::write(main.join("package.json"), r#"{"name":"@hienlh/ppm","version":"0.28.0"}"#).unwrap();
        assert_eq!(installed_main_version(&exe).as_deref(), Some("0.28.0"));
        // npm i -g @hienlh/ppm@0.27 rewrites the main package and drops the nested one: the old path still reads it.
        fs::remove_dir_all(main.join("node_modules")).unwrap();
        fs::write(main.join("package.json"), r#"{"name":"@hienlh/ppm","version":"0.27.0"}"#).unwrap();
        assert_eq!(installed_main_version(&exe).as_deref(), Some("0.27.0"));

        // Another package's manifest is never taken for ours.
        fs::write(main.join("package.json"), r#"{"name":"other","version":"1.0.0"}"#).unwrap();
        assert_eq!(installed_main_version(&exe), None);
        assert_eq!(installed_main_version(Path::new("/ppm")), None);
    }

    #[test]
    fn the_install_counts_as_replaced_only_after_two_readings_of_another_version() {
        let v = Some("0.28.0");
        assert!(!install_replaced(v, v, v));
        assert!(!install_replaced(v, v, Some("0.27.0")), "one reading is not enough");
        assert!(!install_replaced(v, v, None), "a package missing for a moment during an install");
        assert!(install_replaced(v, Some("0.27.0"), Some("0.27.0")));
        assert!(!install_replaced(v, None, None), "unreadable twice is not a new version");
        assert!(!install_replaced(v, None, Some("0.27.0")), "a reading after a gap is one reading");
        assert!(!install_replaced(v, Some("0.27.0"), v), "back again");
        assert!(!install_replaced(None, Some("0.27.0"), Some("0.27.0")), "not installed from npm: never");
    }

    #[test]
    fn api_paths_answer_503_json_and_others_the_page() {
        let lines = instructions("ppm.db", 79);
        let (status, kind, body) = answer("/api/health", &lines);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(kind, "application/json");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["status"], "waiting");
        assert_eq!(v["error"].as_str().unwrap(), lines.join("\n"));
        assert_eq!(answer("/api/projects", &lines).0, StatusCode::SERVICE_UNAVAILABLE);
        let (status, kind, body) = answer("/", &lines);
        assert_eq!(status, StatusCode::OK);
        assert!(kind.starts_with("text/html"));
        assert!(body.contains("schema v79") && body.contains("bun i -g @hienlh/ppm@0.27"));
        assert!(!body.contains("<0.") , "no unescaped text that looks like a tag");
    }
}
