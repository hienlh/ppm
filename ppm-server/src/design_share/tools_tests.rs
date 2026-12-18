//! The three design-share tools against a scratch server: the same routes the Share dialog calls, a card before a
//! link is given out, and nothing created when the user says no.
use super::tools::call;
use serde_json::{json, Value};

const CALLER: &str = "bbbbbbbb-0000-4000-8000-0000000000d1";

struct Rig {
    s: crate::Server,
    _dir: tempfile::TempDir,
    _commands: tokio::sync::mpsc::Receiver<Value>,
}

/// A server with project `proj` holding the design `home`, a chat that can be asked, and a `status.json` saying where
/// PPM is reachable.
async fn rig(status: Value) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let (home, proj) = (dir.path().join("home"), dir.path().join("proj"));
    std::fs::create_dir_all(proj.join("designs/home")).unwrap();
    std::fs::write(proj.join("designs/home/index.html"), "<h1>Home</h1>").unwrap();
    let s = crate::test_server(&home);
    std::fs::write(home.join("status.json"), status.to_string()).unwrap();
    let path = proj.to_string_lossy().into_owned();
    crate::api::db(s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)", [&path])?;
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Chat','2026-12-09T00:00:00Z')",
            [CALLER],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (commands, _state) = s.chats.insert_test_handle(&s, "proj", proj, CALLER, "thinking");
    Rig { s, _dir: dir, _commands: commands }
}

fn ppm_address() -> Value {
    json!({"supervisorPid": std::process::id(), "tunnelMode": "named", "shareUrl": "https://ppm.example.com"})
}

async fn run(s: &crate::Server, tool: &str, args: Value) -> Value {
    call(s.clone(), "proj".into(), CALLER.into(), tool, args).await.unwrap()
}

fn text(out: &Value) -> Value {
    let raw = out["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
}

fn said(out: &Value) -> &str {
    out["content"][0]["text"].as_str().unwrap()
}

async fn card(s: &crate::Server) -> String {
    for _ in 0..1000 {
        if let Some(id) = s.collab_approvals.pending_id_for(CALLER) {
            return id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("no card appeared");
}

fn make(s: &crate::Server, args: Value) -> tokio::task::JoinHandle<Value> {
    let s = s.clone();
    tokio::spawn(async move { run(&s, "design_share_create", args).await })
}

#[tokio::test]
async fn a_link_is_made_after_the_user_says_yes_listed_and_revoked() {
    let r = rig(ppm_address()).await;
    let task = make(&r.s, json!({"design": "home", "days": 30, "label": "Client review"}));
    let id = card(&r.s).await;
    let shown = r.s.collab_approvals.pending_input(&id).unwrap();
    assert_eq!(shown["kind"], "design_share");
    assert_eq!((shown["design"].as_str(), shown["days"].as_i64()), (Some("home"), Some(30)));
    assert_eq!(shown["opensAt"], "https://ppm.example.com");
    assert_eq!(shown["reviewOnly"], false);
    assert!(r.s.collab_approvals.settle_test(&id, "allow_once"));
    let out = task.await.unwrap();
    assert_ne!(out["isError"], true, "{out}");
    let made = text(&out)["link"].clone();
    assert!(made["url"].as_str().unwrap().starts_with("https://ppm.example.com/s/"), "{made}");
    assert_eq!((made["status"].as_str(), made["label"].as_str()), (Some("active"), Some("Client review")));
    let days = (made["expiresAt"].as_i64().unwrap() - jiff::Timestamp::now().as_millisecond()) as f64 / 86_400_000.0;
    assert!((29.9..=30.0).contains(&days), "{days}");

    let listed = text(&run(&r.s, "design_share_list", json!({})).await);
    assert_eq!(listed["links"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["links"][0]["design"], "home");
    assert_eq!(listed["links"][0]["url"], made["url"]);

    let gone = run(&r.s, "design_share_revoke", json!({"id": made["id"]})).await;
    assert_ne!(gone["isError"], true, "{gone}");
    assert_eq!(text(&gone)["link"]["status"], "revoked");
    let after = text(&run(&r.s, "design_share_list", json!({"design": "home"})).await);
    assert!(after["links"].as_array().unwrap().is_empty(), "{after}");
}

#[tokio::test]
async fn a_no_makes_no_link_and_says_so() {
    let r = rig(ppm_address()).await;
    let task = make(&r.s, json!({"design": "home"}));
    let id = card(&r.s).await;
    assert!(r.s.collab_approvals.settle_test(&id, "deny"));
    let out = task.await.unwrap();
    assert_eq!(out["isError"], true);
    assert!(said(&out).contains("nothing was done"), "{out}");
    let after = text(&run(&r.s, "design_share_list", json!({})).await);
    assert!(after["links"].as_array().unwrap().is_empty(), "{after}");
}

#[tokio::test]
async fn bad_requests_are_refused_before_any_card_is_shown() {
    let r = rig(ppm_address()).await;
    for (args, why) in [
        (json!({"design": "home", "days": 14}), "`days` must be 1, 7 or 30"),
        (json!({"design": "nope"}), "has no design"),
        (json!({"design": "../home"}), "must be a design's slug"),
        (json!({}), "must be a design's slug"),
        (json!({"design": "home", "mode": "review"}), "needs the review-only address"),
        (json!({"design": "home", "label": 7}), "`label` must be text"),
        (json!({"design": "home", "project": "other"}), "your own project"),
    ] {
        let out = run(&r.s, "design_share_create", args.clone()).await;
        assert_eq!(out["isError"], true, "{args}");
        assert!(said(&out).contains(why), "{args}: {out}");
        assert!(r.s.collab_approvals.pending_id_for(CALLER).is_none(), "{args}: no card");
    }
    let gone = run(&r.s, "design_share_revoke", json!({"id": "deadbeef"})).await;
    assert_eq!(gone["isError"], true);
    assert!(said(&gone).contains("No share link"), "{gone}");
}

#[tokio::test]
async fn without_a_public_address_nothing_is_asked_or_made() {
    let r = rig(json!({})).await;
    let out = run(&r.s, "design_share_create", json!({"design": "home"})).await;
    assert_eq!(out["isError"], true);
    assert!(said(&out).contains("no public address"), "{out}");
    assert!(r.s.collab_approvals.pending_id_for(CALLER).is_none());
}

#[tokio::test]
async fn review_mode_goes_ahead_on_the_review_only_address() {
    let pid = std::process::id();
    let status = json!({
        "supervisorPid": pid, "shareHostPid": pid, "shareHostTunnelPid": pid,
        "shareHostUrl": "https://review.example.com", "capabilities": ["reshare"],
    });
    let r = rig(status).await;
    crate::api::db(r.s.clone(), |db| {
        db.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES('share_host','{\"enabled\":true,\"mode\":\"shared\",\"hostname\":\"review.example.com\"}')",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let task = make(&r.s, json!({"design": "home", "mode": "review", "days": 1}));
    let id = card(&r.s).await;
    let shown = r.s.collab_approvals.pending_input(&id).unwrap();
    assert_eq!((shown["reviewOnly"].as_bool(), shown["opensAt"].as_str()), (Some(true), Some("https://review.example.com")));
    assert!(r.s.collab_approvals.settle_test(&id, "allow_once"));
    let out = task.await.unwrap();
    assert!(text(&out)["link"]["url"].as_str().unwrap().starts_with("https://review.example.com/s/"), "{out}");
}
