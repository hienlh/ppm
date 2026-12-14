//! `POST /api/assistant/managers/{project}/rules/decision`, the route behind Approve and Revert on a manager's rules card
//! and in Settings → PPM Assistant → Manager chats. A change an AI proposed is named `b:` + a SHA-256; the route used to
//! accept a bare SHA-256 only, so every such card answered "hash is required" and could not be decided.
use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

pub(crate) const MANAGER: &str = "mgr-1";
pub(crate) const IN_FORCE: &str = "- Answer in Vietnamese\n";
pub(crate) const PROPOSED: &str = "- Answer in Vietnamese\n- Open a child chat for every fix\n";

pub(crate) struct Rig {
    _tmp: tempfile::TempDir,
    pub(crate) server: Server,
    pub(crate) key: String,
}

/// A project with a manager chat whose rules hold `pending` (named `hash`) and an open card naming the same hash.
pub(crate) fn rig(hash: &str) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let project = tmp.path().join("bots-company");
    std::fs::create_dir_all(&project).unwrap();
    let key = project.to_string_lossy().into_owned();
    let db = open(&server);
    db.execute("INSERT INTO projects(path,name,sort_order) VALUES(?1,'bots-company',0)", [&key]).unwrap();
    db.execute(
        "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,
                                   rules_approved,rules_accepted,rules_proposed,rules_pending_hash)
         VALUES(?1,?1,?2,'claude','user',1,?3,?3,?4,?5)",
        params![key, MANAGER, IN_FORCE, PROPOSED, hash],
    )
    .unwrap();
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
         VALUES('c0ffee00-0000-4000-8000-000000000001','rules_change',?1,?2,'Rules change waiting','',?3,'open',1,1)",
        params![key, MANAGER, json!({"rulesHash": hash, "projectName": "bots-company", "rulesComplete": true}).to_string()],
    )
    .unwrap();
    Rig { _tmp: tmp, server, key }
}

pub(crate) fn open(server: &Server) -> crate::storage::Db {
    crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap()
}

/// What an AI's proposal is named by (`propose::proposal_hash`), the form the route refused.
pub(crate) fn proposed_hash(key: &str) -> String {
    crate::org::rules::propose::proposal_hash("project", key, IN_FORCE, PROPOSED)
}

async fn decide(r: &Rig, body: Value) -> (StatusCode, Value) {
    let app = routes().with_state(r.server.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/api/assistant/managers/bots-company/rules/decision")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// (accepted, proposed, pending hash) of the manager's rules.
pub(crate) fn stored(r: &Rig) -> (Option<String>, Option<String>, Option<String>) {
    open(&r.server)
        .query_row(
            "SELECT rules_accepted,rules_proposed,rules_pending_hash FROM manager_chats WHERE project_key=?",
            [&r.key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

pub(crate) fn card_status(r: &Rig) -> String {
    open(&r.server).query_row("SELECT status FROM assistant_cards WHERE id='c0ffee00-0000-4000-8000-000000000001'", [], |row| row.get(0)).unwrap()
}

fn error_of(body: &Value) -> String {
    body["error"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn a_rules_change_hash_is_a_sha256_or_a_proposals_b_name() {
    let hex = "a".repeat(64);
    assert!(is_rules_change_hash(&hex));
    assert!(is_rules_change_hash(&format!("b:{hex}")));
    assert!(is_rules_change_hash(&proposed_hash("/p/a")));
    for bad in ["", "b:", "abcd1234", "B:aaaa", &format!("b:{}", "A".repeat(64)), &format!("c:{hex}"), &format!("b:b:{hex}"), &"a".repeat(65)] {
        assert!(!is_rules_change_hash(bad), "{bad:?} is not a rules change name");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_on_a_proposed_change_puts_it_in_force_and_closes_its_card() {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    let (status, body) = decide(&r, json!({"action": "approve", "hash": hash})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(PROPOSED.into()), None, None));
    assert_eq!(body["rules"]["accepted"], PROPOSED);
    assert_eq!(card_status(&r), "answered");
    let on_disk = std::fs::read_to_string(std::path::Path::new(&r.key).join(".ppm").join("manager.md")).unwrap();
    assert!(on_disk.contains("Open a child chat for every fix"), "{on_disk}");
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_on_a_proposed_change_keeps_the_rules_in_force_and_closes_its_card() {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    let (status, body) = decide(&r, json!({"action": "revert", "hash": hash})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), None, None));
    assert_eq!(card_status(&r), "answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_edit_named_by_a_plain_sha256_is_still_decided() {
    let hex = "c".repeat(64);
    let r = rig(&hex);
    let (status, body) = decide(&r, json!({"action": "approve", "hash": hex})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(PROPOSED.into()), None, None));
    assert_eq!(card_status(&r), "answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_hash_or_a_malformed_one_is_refused_and_nothing_changes() {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    for body in [
        json!({"action": "approve"}),
        json!({"action": "approve", "hash": ""}),
        json!({"action": "approve", "hash": 42}),
        json!({"action": "approve", "hash": "abcd1234"}),
        json!({"action": "approve", "hash": hash.to_uppercase()}),
    ] {
        let (status, answer) = decide(&r, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(error_of(&answer), "hash is required", "{body}");
    }
    let (status, answer) = decide(&r, json!({"action": "keep", "hash": hash})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&answer), "action must be approve or revert");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), Some(PROPOSED.into()), Some(hash)));
    assert_eq!(card_status(&r), "open");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hash_that_is_not_the_one_waiting_is_refused_and_nothing_changes() {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    for wrong in [format!("b:{}", "d".repeat(64)), "e".repeat(64)] {
        for action in ["approve", "revert"] {
            let (status, answer) = decide(&r, json!({"action": action, "hash": wrong})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{action} {wrong}");
            assert_eq!(error_of(&answer), "That rules change is no longer waiting");
        }
    }
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), Some(PROPOSED.into()), Some(hash)));
    assert_eq!(card_status(&r), "open");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proposal_made_against_older_rules_is_not_approved_over_the_newer_ones() {
    // Named against rules that were since replaced: approving it would silently undo that edit.
    let r = rig("pending");
    let stale = crate::org::rules::propose::proposal_hash("project", &r.key, "- Old rules\n", PROPOSED);
    open(&r.server).execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![stale, r.key]).unwrap();
    let (status, answer) = decide(&r, json!({"action": "approve", "hash": stale})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&answer).starts_with("The rules changed after this was proposed"), "{answer}");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), Some(PROPOSED.into()), Some(stale.clone())));
    // Revert stays possible: it keeps what is in force.
    let (status, body) = decide(&r, json!({"action": "revert", "hash": stale})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), None, None));
}
