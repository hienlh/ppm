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

/// Pages that hang, by path: `/busy` never yields, `/alert` waits on a dialog, `/slow` is never answered.
async fn serve_hanging() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let mut req = vec![0u8; 8192];
                let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut req)).await.ok().and_then(Result::ok).unwrap_or(0);
                let path = String::from_utf8_lossy(&req[..n]).split_whitespace().nth(1).unwrap_or("/").to_owned();
                if path.starts_with("/later") {
                    tokio::time::sleep(Duration::from_secs(9)).await;
                }
                if path.starts_with("/slow") {
                    tokio::time::sleep(Duration::from_secs(120)).await;
                    return;
                }
                let body = match path.as_str() {
                    "/busy" => "<p>busy</p><script>setTimeout(() => { for (;;) {} }, 0)</script>",
                    "/alert" => "<script>alert('hi')</script>after",
                    "/links" => "<a href=/later>go</a> <a href=/busy>hang</a><form action=/later><input name=q value=x><button>send</button></form>",
                    p if p.starts_with("/later") => "<h1>arrived</h1>",
                    _ => "<h1>fine</h1>",
                };
                let html = format!("<!doctype html><title>{path}</title>{body}");
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, task)
}

/// ppm/271: a page that hangs costs the call that opened it, not the AI's tab: the next call works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_chrome_goes_on_after_pages_that_hang() {
    if !wanted() {
        eprintln!("skipped: set PPM_TEST_REAL_CHROME=1 to run against a real Chrome or Edge");
        return;
    }
    let root = std::env::temp_dir().join("ppm-real-chrome-hang-test");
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
    let (port, server) = serve_hanging().await;
    assert!(s.web_browser.ai_begin("real-chrome-hang", None));

    let body_s = s.clone();
    let body = tokio::spawn(async move {
        let s = body_s;
        if let Err(e) = s.web_browser.ensure_started(&s).await {
            panic!("the browser did not start ({}): {}", e.code, e.message);
        }
        let open = |path: &'static str| {
            let s = s.clone();
            async move {
                let started = Instant::now();
                let out = s.web_browser.ai_open(&format!("http://127.0.0.1:{port}{path}")).await.map_err(|e| e.message());
                eprintln!("{path} in {:?}: {out:?}", started.elapsed());
                (out, started.elapsed())
            }
        };
        let works = |(out, took): (Result<String, String>, Duration)| {
            assert!(out.as_ref().is_ok_and(|t| t.starts_with("Opened ")) && took < Duration::from_secs(10), "{out:?} after {took:?}");
        };
        works(open("/ok").await);

        // A server that never answers: not said to be opened, and the tab is kept and usable.
        let tab = s.web_browser.newest_ai_tab().map(|t| t.info.id);
        let (out, _) = open("/slow").await;
        assert!(out.as_ref().is_err_and(|t| t.contains("was not opened") && t.contains("load was stopped")), "{out:?}");
        works(open("/ok").await);
        assert_eq!(s.web_browser.newest_ai_tab().map(|t| t.info.id), tab, "a slow server cost the AI its tab");

        // A page whose script never yields: its tab is closed, and the next page opens in a new one.
        let (out, _) = open("/busy").await;
        assert!(out.as_ref().is_err_and(|t| t.contains("stopped responding")), "{out:?}");
        works(open("/ok").await);
        let snapshot = s.web_browser.ai_snapshot().await.map_err(|e| e.message()).unwrap();
        assert!(snapshot.contains("fine"), "{snapshot}");

        // A dialog: said at once and on every call after it, and the tab is left for the user.
        let (out, took) = open("/alert").await;
        assert!(format!("{out:?}").contains("dialog") && took < Duration::from_secs(20), "{out:?} after {took:?}");
        let tab = s.web_browser.newest_ai_tab().map(|t| t.info.id);
        let (out, took) = open("/ok").await;
        assert!(out.as_ref().is_err_and(|t| t.contains("dialog")) && took < Duration::from_secs(5), "{out:?} after {took:?}");
        assert_eq!(s.web_browser.newest_ai_tab().map(|t| t.info.id), tab, "the tab with the dialog was closed");
    })
    .await;

    s.web_browser.stop().await;
    server.abort();
    if let Err(e) = body {
        std::panic::resume_unwind(e.into_panic());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The ref a snapshot gives the element of that name.
async fn ref_of(s: &crate::Server, name: &str) -> String {
    let snapshot = s.web_browser.ai_snapshot().await.map_err(|e| e.message()).unwrap();
    let line = snapshot.lines().find(|l| l.contains(&format!("\"{name}\""))).unwrap_or_else(|| panic!("no {name}: {snapshot}"));
    line.split("[ref=").nth(1).and_then(|r| r.split(']').next()).unwrap().to_owned()
}

/// ppm/271: a click or a form that goes to a slow server keeps its tab and arrives; a page a click hung is closed by
/// a later call, also while a viewer watches another tab.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_chrome_keeps_the_tab_for_a_slow_click_and_drops_a_hung_one() {
    if !wanted() {
        eprintln!("skipped: set PPM_TEST_REAL_CHROME=1 to run against a real Chrome or Edge");
        return;
    }
    let root = std::env::temp_dir().join("ppm-real-chrome-click-test");
    let home = root.join("ppm-home");
    super::cdp::kill_orphan_chrome(&home).await;
    let _ = std::fs::remove_dir_all(&root);
    let s = crate::test_server(&home);
    let settings = json!({ "enabled": true, "allowLocalhost": true });
    let stored = settings.to_string();
    crate::api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO settings(key,value) VALUES('web_browser',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [stored],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| e.1)
    .unwrap();
    let (port, server) = serve_hanging().await;
    assert!(s.web_browser.ai_begin("real-chrome-click", None));

    let body_s = s.clone();
    let body_home = home.clone();
    let body = tokio::spawn(async move {
        let s = body_s;
        if let Err(e) = s.web_browser.ensure_started(&s).await {
            panic!("the browser did not start ({}): {}", e.code, e.message);
        }
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let tab = || s.web_browser.newest_ai_tab().map(|t| t.info.id);
        for name in ["go", "send"] {
            s.web_browser.ai_open(&at("/links")).await.map_err(|e| e.message()).unwrap();
            let before = tab();
            let element = ref_of(&s, name).await;
            let started = Instant::now();
            let out = s.web_browser.ai_click(&element).await.map_err(|e| e.message());
            eprintln!("click {name} in {:?}: {out:?}", started.elapsed());
            assert!(out.as_ref().is_ok_and(|t| t.contains("not finished loading")), "{out:?}");
            let arrived = loop {
                let snapshot = s.web_browser.ai_snapshot().await.map_err(|e| e.message()).unwrap();
                if snapshot.contains("arrived") || started.elapsed() > Duration::from_secs(20) {
                    break snapshot;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            assert!(arrived.contains("arrived"), "{name}: {arrived}");
            assert_eq!(tab(), before, "{name} cost the AI its tab");
        }

        // A viewer watches another tab while the AI's own is hung by a click.
        let (ctrl_tx, _ctrl) = tokio::sync::mpsc::unbounded_channel();
        let (frame_tx, _frames) = tokio::sync::mpsc::channel(super::host::MAX_QUEUED_FRAMES);
        let viewer = super::host::ViewerHandle { id: "watcher".into(), is_public: false, ctrl_tx, frame_tx };
        s.web_browser.add_viewer(viewer.clone(), &super::settings::parse_settings(&settings));
        let send = |msg| s.web_browser.on_client_message(&body_home, &viewer, msg);
        send(super::protocol::ClientMessage::Visibility { visible: true }).await;
        s.web_browser.ai_open(&at("/links")).await.map_err(|e| e.message()).unwrap();
        let hung = tab();
        let element = ref_of(&s, "hang").await;
        let out = s.web_browser.ai_click(&element).await.map_err(|e| e.message());
        eprintln!("click hang: {out:?}");
        assert!(out.is_ok(), "{out:?}");
        send(super::protocol::ClientMessage::TabOpen { url: None }).await;

        let by = tokio::time::Instant::now() + Duration::from_secs(10);
        let started = Instant::now();
        let err = super::cdp::AI_DEADLINE.scope(by, s.web_browser.ai_snapshot()).await.expect_err("a hung tab was read");
        eprintln!("snapshot of the hung tab after {:?}: {err:?}", started.elapsed());
        assert!(matches!(err, super::ai_control::AiActionError::TimedOut(_)), "{err:?}");
        let stuck = s.web_browser.ai_unstick().await;
        assert_eq!(stuck, Some(super::ai_control::Stuck::Closed));
        assert_ne!(tab(), hung);
        let out = s.web_browser.ai_open(&at("/ok")).await.map_err(|e| e.message());
        assert!(out.as_ref().is_ok_and(|t| t.starts_with("Opened ")), "{out:?}");
    })
    .await;

    s.web_browser.stop().await;
    server.abort();
    if let Err(e) = body {
        std::panic::resume_unwind(e.into_panic());
    }
    let _ = std::fs::remove_dir_all(&root);
}
