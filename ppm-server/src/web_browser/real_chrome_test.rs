//! PPM's own browser against a real Chrome or Edge on this host, through the same calls `browser_open` makes
//! (`tab_tools/browser.rs`): start behind the egress guard, open a page served on loopback, read it, stop.
//!
//! Needs a Chrome or Edge, so it runs only when asked: `PPM_TEST_REAL_CHROME=1 cargo test real_chrome`. On Windows
//! the transport is always the DevTools port (the one ppm/266 broke); on macOS and Linux the default is the pipe and
//! `PPM_WEB_BROWSER_CDP=port` exercises the port instead. The TS counterpart is
//! `tests/integration/web-browser-chrome.test.ts`.
//!
//! Do not kill this test from outside on the port transport: Chrome outlives it (the next run stops it). On macOS run
//! it only with a `HOME` that has a login keychain or with `--use-mock-keychain` in the launch arguments, or Chrome
//! asks for a keychain on the user's screen.
use super::cdp::{pid_file, preferred_transport};
use serde_json::{json, Value};
use std::{
    net::Ipv4Addr,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAGE_TITLE: &str = "PPM real Chrome check";
const PAGE_TEXT: &str = "Xin chào from the loopback page";

fn wanted() -> bool {
    std::env::var("PPM_TEST_REAL_CHROME").as_deref() == Ok("1")
}

/// A one-page HTTP server on loopback: every request gets the same small HTML page.
async fn serve_page() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let html = format!(
        "<!doctype html><html><head><meta charset=utf-8><title>{PAGE_TITLE}</title></head>\
         <body><h1>{PAGE_TEXT}</h1><button>Press me</button></body></html>"
    );
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let html = html.clone();
            tokio::spawn(async move {
                let mut req = vec![0u8; 8192];
                let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut req)).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_chrome_opens_reads_and_stops_a_loopback_page() {
    if !wanted() {
        eprintln!("skipped: set PPM_TEST_REAL_CHROME=1 to run against a real Chrome or Edge");
        return;
    }
    // A fixed folder, not a fresh tempdir: a run killed from outside leaves Chrome running on the port transport
    // (nothing tells it its parent died), and only the same folder's `chrome.pid.json` + profile path can name that
    // Chrome to stop it. `kill_orphan_chrome` stops it only if pid, start time and `--user-data-dir` all match.
    let root = std::env::temp_dir().join("ppm-real-chrome-test");
    let home = root.join("ppm-home");
    super::cdp::kill_orphan_chrome(&home).await;
    let _ = std::fs::remove_dir_all(&root);
    let s = crate::test_server(&home);
    let settings = json!({ "enabled": true, "allowLocalhost": true });
    crate::api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO settings(key,value) VALUES('web_browser',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [settings.to_string()],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| e.1)
    .unwrap();

    let transport = preferred_transport();
    #[cfg(windows)]
    assert_eq!(
        transport,
        super::cdp::CdpTransportKind::Port,
        "Windows always uses the DevTools port"
    );
    eprintln!("transport: {transport:?}");

    let (page_port, page_server) = serve_page().await;
    assert!(s.web_browser.ai_begin("real-chrome-test", Some("real Chrome test".into())));

    // The checks run in a task of their own so a failing one still stops Chrome below: a browser left running keeps
    // its CDP writer thread alive, and the runtime would wait on it forever instead of reporting the failure.
    let body_s = s.clone();
    let body_home = home.clone();
    let body = tokio::spawn(async move {
        let s = body_s;
        let started = Instant::now();
        if let Err(e) = s.web_browser.ensure_started(&s).await {
            panic!("the browser did not start ({}): {}", e.code, e.message);
        }
        eprintln!("started in {:?}", started.elapsed());
        assert_eq!(s.web_browser.state_name(), "running");

        let record: Value =
            serde_json::from_str(&std::fs::read_to_string(pid_file(&body_home)).unwrap()).unwrap();
        let chrome_pid = record["pid"].as_u64().unwrap() as u32;

        let url = format!("http://127.0.0.1:{page_port}/");
        let opened = s
            .web_browser
            .ai_open(&url)
            .await
            .unwrap_or_else(|e| panic!("browser_open failed: {e:?}"));
        eprintln!("ai_open: {opened}");
        // Not the page's <title>: the message carries the tab title as Chrome last reported it, and on Windows the load
        // can finish before Chrome's title update arrives (measured: "127.0.0.1:<port>" there, the real title on macOS).
        assert!(opened.contains(&url), "{opened}");

        let snapshot = s
            .web_browser
            .ai_snapshot()
            .await
            .unwrap_or_else(|e| panic!("browser_snapshot failed: {e:?}"));
        assert!(snapshot.contains(PAGE_TEXT), "{snapshot}");
        assert!(snapshot.contains("Press me"), "{snapshot}");

        // Only http and https are opened: PPM's own browser cannot reach file://.
        assert!(s.web_browser.ai_open("file:///C:/Windows/win.ini").await.is_err());
        chrome_pid
    })
    .await;

    s.web_browser.stop().await;
    page_server.abort();
    let chrome_pid = match body {
        Ok(pid) => pid,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => panic!("the checks did not finish: {e}"),
    };
    assert_ne!(s.web_browser.state_name(), "running");
    let deadline = Instant::now() + Duration::from_secs(10);
    let gone = loop {
        let alive = crate::platform::ProcessId::from_u32(chrome_pid)
            .and_then(crate::platform::PinnedProcess::open)
            .is_some_and(|p| p.is_alive());
        if !alive {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(gone, "Chrome {chrome_pid} still running after stop");
    let _ = std::fs::remove_dir_all(&root);
}
