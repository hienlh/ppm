use super::*;
use crate::design_shots::browser::find_headless_browser;

fn issue(kind: &str, message: &str, source: &str, line: u64) -> Value {
    json!({ "kind": kind, "message": message, "source": source, "line": line })
}

#[test]
fn runtime_issues_join_the_findings_in_kind_order_and_are_counted() {
    let mut report = json!({
        "findings": [{ "kind": "overlap", "message": "o" }, { "kind": "page-overflow", "message": "p" }],
        "counts": { "overlap": 1, "page-overflow": 1 },
    });
    fold_runtime_issues(
        &mut report,
        &[
            issue("error", "boom", "index.html", 7),
            issue("resource", "Failed to load <img>", "", 0),
            issue("navigate-blocked", "left the design", "", 0),
            issue("layout", "reported by the check itself", "", 0),
        ],
    );
    let kinds: Vec<&str> = report["findings"].as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["runtime", "runtime", "page-overflow", "overlap"]);
    assert_eq!(report["findings"][0]["message"], "error: boom (index.html:7)");
    assert_eq!(report["findings"][1]["message"], "resource: Failed to load <img>");
    assert_eq!(report["counts"]["runtime"], 2);
}

#[test]
fn no_runtime_issues_leave_the_report_untouched() {
    let mut report = json!({ "findings": [], "counts": {} });
    let before = report.clone();
    fold_runtime_issues(&mut report, &[issue("navigate-blocked", "x", "", 0)]);
    assert_eq!(report, before);
}

#[test]
fn runtime_issues_respect_the_findings_cap() {
    let mut report = json!({ "findings": [], "counts": {} });
    let many: Vec<Value> = (0..45).map(|i| issue("error", &format!("e{i}"), "", 0)).collect();
    fold_runtime_issues(&mut report, &many);
    assert_eq!(report["findings"].as_array().unwrap().len(), MAX_FINDINGS);
    assert_eq!(report["counts"]["runtime"], 45);
}

/// A design with seven variants (the canvas shows five) in a project under a temp dir.
fn design(index_body: &str) -> (tempfile::TempDir, String, Server) {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    let design = proj.join("designs").join("wide");
    std::fs::create_dir_all(&design).unwrap();
    let names = ["index", "b", "c", "d", "e", "f", "g"];
    let listed: Vec<String> = names.iter().map(|n| format!(r#"{{"file":"{n}.html"}}"#)).collect();
    std::fs::write(
        design.join("design.json"),
        format!(r#"{{"title":"Wide","entry":"index.html","variants":[{}]}}"#, listed.join(",")),
    )
    .unwrap();
    for n in names {
        let body = if n == "index" { index_body } else { "<h1>variant</h1>" };
        std::fs::write(design.join(format!("{n}.html")), format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>")).unwrap();
    }
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(&home);
    (dir, proj.to_str().unwrap().to_owned(), server)
}

#[tokio::test]
async fn an_unknown_variant_is_refused_before_any_browser_starts() {
    let (_dir, proj, server) = design("<h1>x</h1>");
    let err = check_page_at(&server, &proj, "wide", Some("nope.html"), true).await.unwrap_err();
    assert_eq!(
        err,
        r#"Design "wide" has no variant "nope.html"; its variants are index.html, b.html, c.html, d.html, e.html, f.html, g.html."#
    );
}

/// Real headless browser (skipped where none is installed): a page with a script error and
/// content wider than the viewport, checked with no canvas open, entry page and a hidden variant.
#[tokio::test]
async fn closed_canvas_check_reports_runtime_errors_and_pictures_the_page() {
    if find_headless_browser().is_none() {
        eprintln!("no headless browser installed: skipped");
        return;
    }
    let (_dir, proj, mut server) = design(
        r#"<div style="width:3000px;height:20px">wide</div><script>setTimeout(function(){ throw new Error("boom-from-page"); }, 0)</script>"#,
    );
    let app = crate::build_app(server.clone(), "test-check".into(), false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    server.port = listener.local_addr().unwrap().port();
    let serving = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let entry = check_page_at(&server, &proj, "wide", None, true).await.unwrap();
    let text = entry["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("rendered designs/wide/index.html itself in a headless browser"), "{text}");
    assert!(text.contains("Canvas check of designs/wide/index.html"), "{text}");
    assert!(text.contains("boom-from-page"), "{text}");
    assert_eq!(entry["content"][1]["type"], "image", "{text}");

    let hidden = check_page_at(&server, &proj, "wide", Some("g.html"), false).await.unwrap();
    let text = hidden["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Canvas check of designs/wide/g.html"), "{text}");
    assert!(text.contains("No layout problems or runtime errors were found."), "{text}");
    assert!(hidden["content"].as_array().unwrap().len() == 1, "no screenshot was asked for");
    serving.abort();
}

/// The first request line the outside listener was sent within a second (empty when none). Chrome may open a
/// bare connection ahead of a navigation; what matters is that no request follows it.
fn outside_request(listener: &std::net::TcpListener) -> String {
    use std::io::Read;
    let until = std::time::Instant::now() + Duration::from_millis(1000);
    let mut request = String::new();
    while std::time::Instant::now() < until {
        match listener.accept() {
            Ok((mut stream, _)) => {
                // A socket accepted from a non-blocking listener is non-blocking on macOS: make it wait.
                stream.set_nonblocking(false).ok();
                stream.set_read_timeout(Some(Duration::from_millis(300))).ok();
                let mut buf = [0u8; 256];
                if let Ok(n) = stream.read(&mut buf) {
                    request.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    request.lines().next().unwrap_or("").to_owned()
}

/// Real headless browser (skipped where none is installed): a page that tries to leave for another
/// local listener sends it no request, because every request passes the request guard.
#[tokio::test]
async fn a_page_that_navigates_to_another_local_server_sends_it_no_request() {
    if find_headless_browser().is_none() {
        eprintln!("no headless browser installed: skipped");
        return;
    }
    let outside = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    outside.set_nonblocking(true).unwrap();
    let outside_port = outside.local_addr().unwrap().port();
    let (_dir, proj, mut server) = design(&format!(
        r#"<h1>hello</h1><script>setTimeout(function(){{ location.href = "http://127.0.0.1:{outside_port}/leak"; }}, 50)</script>"#
    ));
    let app = crate::build_app(server.clone(), "test-check".into(), false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    server.port = listener.local_addr().unwrap().port();
    let serving = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Either outcome is acceptable: a report of the design (navigation refused) or "navigated away";
    // anything else (a browser that did not start) would make this test prove nothing.
    match check_page_at(&server, &proj, "wide", None, false).await {
        Ok(report) => assert!(report["content"][0]["text"].as_str().unwrap().contains("Canvas check of designs/wide/index.html")),
        Err(e) => assert!(e.contains("navigated away"), "{e}"),
    }
    let request = outside_request(&outside);
    serving.abort();
    assert_eq!(request, "", "the page got a request to a server outside the design");
}

/// The same guard in the screenshot path: the page is refused and nothing is sent outside.
#[tokio::test]
async fn a_screenshot_of_a_page_that_navigates_away_is_refused_and_sends_nothing() {
    let Some(browser) = find_headless_browser() else { return };
    let outside = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    outside.set_nonblocking(true).unwrap();
    let outside_port = outside.local_addr().unwrap().port();
    let (_dir, proj, mut server) = design(&format!(
        r#"<h1>hello</h1><script>setTimeout(function(){{ location.href = "http://127.0.0.1:{outside_port}/leak"; }}, 50)</script>"#
    ));
    let app = crate::build_app(server.clone(), "test-check".into(), false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    server.port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{}", server.port);
    let serving = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let result = crate::design_shots::capture::capture_design_shots_with(
        &server, &proj, "wide", Some(&["index.html".to_owned()]), Some(base), Some(browser),
        Duration::from_secs(20), Duration::from_millis(600),
    )
    .await;
    let request = outside_request(&outside);
    serving.abort();
    assert_eq!(result.err().as_deref(), Some("The page navigated away from the design, so it was not captured."));
    assert_eq!(request, "", "the page got a request to a server outside the design");
}
