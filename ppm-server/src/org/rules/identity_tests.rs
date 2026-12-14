use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

pub(super) fn db(s: &Server) -> crate::storage::Db {
    crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap()
}

pub(super) fn seed(s: &Server, provider: &str, manager: bool) {
    let c = db(s);
    c.execute_batch("INSERT INTO projects(path,name,sort_order) VALUES('/p/identity','identity',0);
        INSERT INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}');
        INSERT INTO chat_sessions(id,project,title,created) VALUES('ppm-agent','identity','Agent','2026-01-01');").unwrap();
    if provider == "codex" {
        c.execute("INSERT INTO codex_sessions(id) VALUES('ppm-agent')", []).unwrap();
    }
    if manager {
        c.execute("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
            VALUES('/p/identity','/p/identity','ppm-agent',?1,'user',1)", [provider]).unwrap();
    } else {
        c.execute("INSERT INTO org_members(session_id,provider_id,project_key,title,icon,created_by_kind,created_at,updated_at)
            VALUES('ppm-agent',?1,'/p/identity','Agent','bot','user',1,1)", [provider]).unwrap();
    }
}

pub(super) async fn request(s: &Server, method: &str, uri: &str, value: Value) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri)
        .header("content-type", "application/json").header("sec-fetch-site", "same-origin")
        .body(Body::from(value.to_string())).unwrap();
    let res = crate::org::routes().with_state(s.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn starting_rules_survive_migration_on_web_rules_and_telegram() {
    for provider in ["claude", "codex"] {
        for manager in [false, true] {
            for alias in [false, true] {
                for surface in ["card", "rules", "telegram"] {
                    for action in ["approve", "revert"] {
                        let dir = tempfile::tempdir().unwrap();
                        let s = crate::test_server(dir.path());
                        seed(&s, provider, manager);
                        assert_eq!(own_rules::save_own_rules(&s, "ppm-agent", "- Ask before publishing.", "manager").await.unwrap(), own_rules::OwnRules::Held);
                        let c = db(&s);
                        let card_id: String = c.query_row("SELECT id FROM assistant_cards WHERE kind='rules_change'", [], |r| r.get(0)).unwrap();
                        let card = crate::assistant::card_store::read(&c, &card_id).unwrap().unwrap();
                        if provider == "codex" {
                            c.execute("UPDATE codex_sessions SET thread_id='thread-agent' WHERE id='ppm-agent'", []).unwrap();
                        }
                        let id = if alias && provider == "codex" { "thread-agent" } else { "ppm-agent" };
                        let review = review::review_rules_change(&c, &card).unwrap();
                        assert_eq!(review["waiting"], true);
                        assert_eq!(review["baseChanged"], false);
                        let hash = card["payload"]["rulesHash"].as_str().unwrap();
                        let (status, merged) = request(&s, "GET", &format!("/api/org/rules/merged?session={id}"), Value::Null).await;
                        assert_eq!(status, StatusCode::OK, "{merged}");
                        let (status, detail) = request(&s, "GET", &format!("/api/org/rules/layer?kind=self&id={id}"), Value::Null).await;
                        assert_eq!(status, StatusCode::OK, "{detail}");
                        assert_eq!(detail["data"]["detail"]["layer"]["held"]["hash"], hash);
                        if surface == "telegram" {
                            write::decide_layer_from_telegram(s.clone(), "self", id, action, hash).await.unwrap();
                        } else {
                            // Cards send their persisted scope; the Rules screen sends the displayed layer.
                            let asked = if surface == "card" { card["payload"]["rulesScope"]["id"].as_str().unwrap() } else { id };
                            let (status, response) = request(&s, "POST", "/api/org/rules/layer/decision", json!({"kind":"self","id":asked,"hash":hash,"action":action})).await;
                            assert_eq!(status, StatusCode::OK, "{provider}/{manager}/{alias}/{surface}/{action}: {response}");
                        }
                        let stored = propose::read_org_rules_row(&c, "self", id).unwrap().unwrap();
                        assert!(stored.pending_hash.is_none());
                        assert_eq!(stored.accepted.as_deref(), if action == "approve" { Some("- Ask before publishing.") } else { None });
                        assert_eq!(crate::assistant::card_store::read(&c, &card_id).unwrap().unwrap()["status"], "answered");
                        assert_eq!(c.query_row("SELECT count(*) FROM org_rules WHERE scope_kind='self'", [], |r|r.get::<_,i64>(0)).unwrap(), 1);
                    }
                }
            }
        }
    }
}

#[test]
fn migration_keeps_existing_thread_layers_and_rejects_unrelated_chats() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    seed(&s, "codex", false);
    let c = db(&s);
    c.execute("UPDATE codex_sessions SET thread_id='thread-agent'", []).unwrap();
    for kind in ["self", "reports"] {
        assert_eq!(checked_id(&c, kind, "thread-agent").unwrap(), "ppm-agent");
        c.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,updated_at) VALUES(?1,'thread-agent','- Existing',1)", [kind]).unwrap();
        for id in ["ppm-agent", "thread-agent"] {
            assert_eq!(checked_id(&c, kind, id).unwrap(), "thread-agent");
            assert_eq!(layer::view(&c, kind, id).unwrap()["approved"], "- Existing");
        }
        assert!(checked_id(&c, kind, "unrelated").is_err());
        c.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,updated_at) VALUES(?1,'ppm-agent','- Other existing layer',1)", [kind]).unwrap();
        assert!(checked_id(&c, kind, "ppm-agent").is_err());
        assert!(checked_id(&c, kind, "thread-agent").is_err());
    }
}
