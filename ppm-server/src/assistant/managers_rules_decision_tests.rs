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

#[tokio::test]
async fn migrated_manager_rules_and_project_files_still_decide_on_settings_and_telegram() {
    for provider in ["claude", "codex"] {
        for action in ["approve", "revert"] {
            for telegram in [false, true] {
                let r = rig("pending");
                let db = open(&r.server);
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'bots-company','Manager','2026-01-01')", [MANAGER]).unwrap();
                if provider == "codex" {
                    db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,'manager-thread')", [MANAGER]).unwrap();
                    db.execute("UPDATE manager_chats SET provider_id='codex'", []).unwrap();
                }
                let hash = proposed_hash(&r.key);
                hold(&r, &hash);
                if telegram { crate::org::decide_manager_from_telegram(r.server.clone(), "bots-company", action, &hash).await.unwrap(); }
                else {
                    let (status, value) = decide(&r, json!({"action":action,"hash":hash})).await;
                    assert_eq!(status, StatusCode::OK, "{provider}/{action}: {value}");
                }
                assert_eq!(card_status(&r), "answered");
                for kind in &HELD_KINDS {
                    let (r, hash) = held_rig(kind, true);
                    let db = open(&r.server);
                    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'bots-company','Manager','2026-01-01')", [MANAGER]).unwrap();
                    if provider == "codex" {
                        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,'manager-thread')", [MANAGER]).unwrap();
                        db.execute("UPDATE manager_chats SET provider_id='codex'", []).unwrap();
                    }
                    if telegram { kind.held.decide(&r.server, &r.key, action, &hash).await.unwrap(); }
                    else {
                        let app = crate::org::routes().with_state(r.server.clone());
                        let (status, value) = post_to(app, "/api/org/rules/layer/decision", json!({"kind":kind.held.scope,"id":r.key,"action":action,"hash":hash})).await;
                        assert_eq!(status, StatusCode::OK, "{provider}/{action}: {value}");
                    }
                    let (approved, pending, _) = held_state(&r, kind);
                    assert!(pending.is_null());
                    assert_eq!(approved, if action == "approve" { HELD_EDITED } else { HELD_APPROVED });
                    assert_eq!(card_status(&r), "resolved");
                }
            }
        }
    }
}

/// Names the held change `hash`, in the rules and on its card alike (a card naming another hash is swept as stale).
pub(crate) fn hold(r: &Rig, hash: &str) {
    let db = open(&r.server);
    db.execute("UPDATE manager_chats SET rules_pending_hash=? WHERE project_key=?", params![hash, r.key]).unwrap();
    db.execute("UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.rulesHash',?1)", [hash]).unwrap();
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
    hold(&r, &hash);
    let (status, body) = decide(&r, json!({"action": "approve", "hash": hash})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(PROPOSED.into()), None, None));
    assert_eq!(body["data"]["rules"]["accepted"], PROPOSED);
    assert_eq!(card_status(&r), "answered");
    let on_disk = std::fs::read_to_string(std::path::Path::new(&r.key).join(".ppm").join("manager.md")).unwrap();
    assert!(on_disk.contains("Open a child chat for every fix"), "{on_disk}");
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_on_a_proposed_change_keeps_the_rules_in_force_and_closes_its_card() {
    let r = rig("pending");
    let hash = proposed_hash(&r.key);
    hold(&r, &hash);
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
    hold(&r, &hash);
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
    hold(&r, &hash);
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
    hold(&r, &stale);
    let (status, answer) = decide(&r, json!({"action": "approve", "hash": stale})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error_of(&answer).starts_with("The rules changed after this was proposed"), "{answer}");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), Some(PROPOSED.into()), Some(stale.clone())));
    // Revert stays possible: it keeps what is in force.
    let (status, body) = decide(&r, json!({"action": "revert", "hash": stale})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&r), (Some(IN_FORCE.into()), None, None));
}

// ---- Held project files (the card glossary, the rules for child chats) --------------------------------------------
//
// Their cards carry `rulesScope: {kind: "glossary" | "child_rules", id: <project key>}`. The web card sends them to the
// file's own route; a page loaded before those cards had their own buttons sends them to `/api/org/rules/layer/decision`,
// which refused them with "Unknown rules layer" while the org chart was on.

pub(crate) struct HeldKind {
    pub(crate) held: &'static crate::assistant::held_file::HeldFile,
    route: &'static str,
}
pub(crate) const HELD_KINDS: [HeldKind; 2] = [
    HeldKind { held: &crate::assistant::card_glossary::GLOSSARY, route: "glossary" },
    HeldKind { held: &crate::assistant::child_rules::CHILD_RULES, route: "child-rules" },
];
pub(crate) const HELD_APPROVED: &str = "- Merge = old meaning";
pub(crate) const HELD_EDITED: &str = "- Merge = old meaning\n- Release = publish to npm";

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The edit waits on its card: the file holds `HELD_EDITED`, the user approved `HELD_APPROVED`. The org chart as given.
pub(crate) fn held_rig(kind: &HeldKind, org_on: bool) -> (Rig, String) {
    let r = rig("unused");
    let db = open(&r.server);
    db.execute("DELETE FROM assistant_cards", []).unwrap();
    if org_on {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org',?1)", [json!({"enabled": true}).to_string()]).unwrap();
    }
    let file = std::path::Path::new(&r.key).join(kind.held.file);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, HELD_EDITED).unwrap();
    let hash = sha256_hex(HELD_EDITED);
    let mut store = serde_json::Map::new();
    store.insert(r.key.clone(), json!({"approved": HELD_APPROVED, "pendingHash": hash}));
    db.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
        params![kind.held.store_key, Value::Object(store).to_string()],
    )
    .unwrap();
    let payload = json!({"changes": [{"op": "add", "line": "- Release = publish to npm"}], "rulesComplete": true, "rulesHash": hash,
        "rulesScope": {"kind": kind.held.scope, "id": r.key}, "projectName": "bots-company"});
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
         VALUES('c0ffee00-0000-4000-8000-000000000001','rules_change',?1,?2,?3,'',?4,'open',1,1)",
        params![r.key, MANAGER, kind.held.title, payload.to_string()],
    )
    .unwrap();
    (r, hash)
}

/// (approved copy, pending hash) of the held file, and the file on disk.
pub(crate) fn held_state(r: &Rig, kind: &HeldKind) -> (String, Value, String) {
    let raw: String = open(&r.server).query_row("SELECT value FROM settings WHERE key=?", [kind.held.store_key], |row| row.get(0)).unwrap();
    let all: Value = serde_json::from_str(&raw).unwrap();
    let file = std::fs::read_to_string(std::path::Path::new(&r.key).join(kind.held.file)).unwrap();
    (all[&r.key]["approved"].as_str().unwrap_or_default().to_owned(), all[&r.key]["pendingHash"].clone(), file.trim().to_owned())
}

async fn post_to(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder().method("POST").uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// One decision on a held file, through the file's own route or the org layer route.
async fn decide_held(r: &Rig, kind: &HeldKind, via_org: bool, action: &str, hash: &str) -> (StatusCode, Value) {
    if via_org {
        let body = json!({"kind": kind.held.scope, "id": r.key, "action": action, "hash": hash});
        post_to(crate::org::routes().with_state(r.server.clone()), "/api/org/rules/layer/decision", body).await
    } else {
        let uri = format!("/api/assistant/managers/bots-company/{}/decision", kind.route);
        post_to(routes().with_state(r.server.clone()), &uri, json!({"action": action, "hash": hash})).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_held_file_change_is_approved_or_reverted_through_either_route_with_the_org_chart_on_or_off() {
    for kind in &HELD_KINDS {
        for via_org in [false, true] {
            for org_on in [false, true] {
                for action in ["approve", "revert"] {
                    let what = format!("{} via {} (org {}) {action}", kind.held.scope, if via_org { "org route" } else { "own route" }, if org_on { "on" } else { "off" });
                    let (r, hash) = held_rig(kind, org_on);
                    let (status, body) = decide_held(&r, kind, via_org, action, &hash).await;
                    assert_eq!(status, StatusCode::OK, "{what}: {body}");
                    let (approved, pending, file) = held_state(&r, kind);
                    assert!(pending.is_null(), "{what}: nothing waits any more");
                    if action == "approve" {
                        assert_eq!(approved, HELD_EDITED, "{what}: the edit is the approved copy");
                    } else {
                        assert_eq!((approved.as_str(), file.as_str()), (HELD_APPROVED, HELD_APPROVED), "{what}: the approved copy is back in the file");
                    }
                    assert_eq!(card_status(&r), "resolved", "{what}: the card is closed");
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_file_change_named_by_another_hash_or_without_one_is_refused_through_either_route() {
    for kind in &HELD_KINDS {
        for via_org in [false, true] {
            let (r, hash) = held_rig(kind, true);
            let what = format!("{} via {}", kind.held.scope, if via_org { "org route" } else { "own route" });
            let (status, _) = decide_held(&r, kind, via_org, "approve", &"f".repeat(64)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{what}: another hash");
            let (status, body) = decide_held(&r, kind, via_org, "approve", "").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: no hash");
            assert_eq!(error_of(&body), "hash is required");
            assert_eq!(held_state(&r, kind).1, json!(hash), "{what}: still waiting");
            assert_eq!(card_status(&r), "open", "{what}: the card still waits");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_layer_kind_is_still_refused_by_the_org_route() {
    let (r, hash) = held_rig(&HELD_KINDS[0], true);
    let body = json!({"kind": "card_glossary", "id": r.key, "action": "approve", "hash": hash});
    let (status, answer) = post_to(crate::org::routes().with_state(r.server.clone()), "/api/org/rules/layer/decision", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&answer), "Unknown rules layer");
}

// ---- An org layer other than a managed project's (here the global one) -----------------------------------------------
//
// Its card carries `rulesScope: {kind, id}` and a `b:` name; the web card, the Rules screen and Telegram all decide it
// through `/api/org/rules/layer/decision` (Telegram through `decide_layer_from_telegram`, the same `apply`).

const ORG_IN_FORCE: &str = "- Be brief";
const ORG_PROPOSED: &str = "- Be brief\n- Cite the file and line";

/// The global layer holds an AI's proposal named `b:…`, its card open, the org chart on.
fn org_rig() -> (Rig, String) {
    let r = rig("unused");
    let db = open(&r.server);
    db.execute("DELETE FROM assistant_cards", []).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org',?1)", [json!({"enabled": true}).to_string()]).unwrap();
    let hash = crate::org::rules::propose::proposal_hash("global", "*", ORG_IN_FORCE, ORG_PROPOSED);
    db.execute(
        "INSERT OR REPLACE INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at)
         VALUES('global','*',?1,?1,?2,?3,1,1)",
        params![ORG_IN_FORCE, ORG_PROPOSED, hash],
    )
    .unwrap();
    let payload = json!({"rulesHash": hash, "rulesComplete": true, "rulesScope": {"kind": "global", "id": "*"},
        "changes": [{"op": "add", "line": "- Cite the file and line"}]});
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
         VALUES('c0ffee00-0000-4000-8000-000000000001','rules_change',NULL,NULL,'An agent proposed a change to the Global rules','',?1,'open',1,1)",
        [payload.to_string()],
    )
    .unwrap();
    (r, hash)
}

fn org_state(r: &Rig) -> (Option<String>, Option<String>, Option<String>) {
    open(&r.server)
        .query_row("SELECT accepted,proposed,pending_hash FROM org_rules WHERE scope_kind='global' AND scope_id='*'", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proposed_org_layer_change_is_approved_or_reverted_through_the_org_route() {
    for (action, accepted) in [("approve", ORG_PROPOSED), ("revert", ORG_IN_FORCE)] {
        let (r, hash) = org_rig();
        let body = json!({"kind": "global", "id": "*", "action": action, "hash": hash});
        let app = crate::org::routes().with_state(r.server.clone());
        let req = Request::builder().method("POST").uri("/api/org/rules/layer/decision").header("content-type", "application/json")
            .header("sec-fetch-site", "same-origin").body(Body::from(body.to_string())).unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{action}");
        assert_eq!(org_state(&r), (Some(accepted.into()), None, None), "{action}");
        assert_eq!(card_status(&r), "answered", "{action}");
    }
    // The same through Telegram's door.
    let (r, hash) = org_rig();
    crate::org::decide_layer_from_telegram(r.server.clone(), "global", "*", "approve", &hash).await.unwrap();
    assert_eq!(org_state(&r), (Some(ORG_PROPOSED.into()), None, None));
    assert_eq!(card_status(&r), "answered");
}
