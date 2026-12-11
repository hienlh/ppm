//! A chat still bound to a spec whose folder was deleted (the state file in the PPM home outlives it) is not
//! driving a spec: the pane hides, and "Start here" (`POST /specs` with the chat's `sessionId`) must bind it to
//! a new one instead of answering 409.
use super::*;

struct Fixture {
    _tmp: tempfile::TempDir,
    s: Server,
    proj: std::path::PathBuf,
    proj_str: String,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let s = crate::test_server(&home);
    let proj_str = proj.to_string_lossy().into_owned();
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&proj_str]).unwrap();
    Fixture { _tmp: tmp, s, proj, proj_str }
}

/// `old` has a state file and a binding for chat-1; its folder exists only when `folder` is set.
fn bind_chat(f: &Fixture, old: &str, folder: bool) {
    if folder {
        let dir = f.proj.join("specs").join(old);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("requirements.md"), "# Old\n").unwrap();
    }
    let state = json!({
        "version": 1, "slug": old, "title": old, "kind": "feature", "workflow": "requirements-first",
        "checks": "standard", "createdAt": "2026-11-15T00:00:00.000Z", "updatedAt": "2026-11-15T00:00:00.000Z",
        "sessionId": "chat-1", "approvals": {}, "tasks": {}
    });
    let sd = state_dir(&f.s, &f.proj_str);
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::write(sd.join(format!("{old}.json")), state.to_string()).unwrap();
    let db = crate::storage::open_known(&f.s.home, Some(f.s.db_id)).unwrap();
    db.execute("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES('chat-1','demo',?1,NULL)", [old]).unwrap();
}

async fn start_here(f: &Fixture) -> Result<Value, Failure> {
    let (s, path) = (f.s.clone(), f.proj_str.clone());
    tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        create_in_project(&mut db, &s, "demo", &path, &json!({"sessionId":"chat-1"}), "Fresh spec")
    })
    .await
    .unwrap()
}

fn bound_slug(f: &Fixture) -> String {
    let db = crate::storage::open_known(&f.s.home, Some(f.s.db_id)).unwrap();
    db.query_row("SELECT slug FROM spec_session_bindings WHERE session_id='chat-1'", [], |r| r.get(0)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn start_here_rebinds_a_chat_whose_spec_folder_is_gone() {
    let f = fixture();
    bind_chat(&f, "building-web-based-linux-os", false);
    let view = start_here(&f).await.unwrap_or_else(|e| panic!("create refused: {} {}", e.0, e.1));
    assert_eq!(view["slug"], "fresh-spec");
    assert_eq!(bound_slug(&f), "fresh-spec");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_driving_a_spec_that_exists_is_still_refused() {
    let f = fixture();
    bind_chat(&f, "alive", true);
    let e = start_here(&f).await.unwrap_err();
    assert_eq!(e.0, StatusCode::CONFLICT);
    assert_eq!(e.1, "This chat already drives the spec \"alive\"");
    assert_eq!(bound_slug(&f), "alive");
}
