use super::*;
use super::identity_tests::{db, request, seed};

#[tokio::test]
async fn migrated_agents_and_managers_propose_and_decide_all_org_layers() {
    for provider in ["claude", "codex"] {
        for kind in ["self", "reports", "dept", "project"] {
            for action in ["approve", "revert"] {
                for telegram in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let s = crate::test_server(dir.path());
                    seed(&s, provider, kind == "project");
                    let c = db(&s);
                    let path = dir.path().join("project");
                    std::fs::create_dir_all(&path).unwrap();
                    let key = path.to_str().unwrap();
                    c.execute("UPDATE projects SET path=?1", [key]).unwrap();
                    c.execute("UPDATE org_members SET project_key=?1", [key]).unwrap();
                    c.execute("UPDATE manager_chats SET project_key=?1,project_path=?1", [key]).unwrap();
                    c.execute("INSERT INTO org_departments(id,project_key,name,head_session_id,created_at) VALUES('dept',?1,'Design','ppm-agent',1)", [key]).unwrap();
                    c.execute("UPDATE org_members SET department_id='dept'", []).unwrap();
                    if provider == "codex" {
                        c.execute("UPDATE codex_sessions SET thread_id='thread-agent'", []).unwrap();
                    }
                    let caller = if provider == "codex" { "thread-agent" } else { "ppm-agent" };
                    let result = propose::propose(&s, propose::ProposeCaller { session_id: caller.into(), is_assistant: false },
                        json!({"scope":kind,"department":"Design","text":"- Ask before publishing.","reason":"Safe starting rules"})).await.unwrap();
                    let propose::ProposeOutcome::Held { hash, .. } = result else { panic!("must wait for approval: {result:?}") };
                    let scope_id = match kind { "dept" => "dept", "project" => key, _ => caller };
                    if telegram {
                        write::decide_layer_from_telegram(s.clone(), kind, scope_id, action, &hash).await.unwrap();
                    } else {
                        let (status, value) = request(&s, "POST", "/api/org/rules/layer/decision",
                            json!({"kind":kind,"id":scope_id,"hash":hash,"action":action})).await;
                        assert_eq!(status, StatusCode::OK, "{provider}/{kind}/{action}: {value}");
                    }
                    let row = propose::read_stored(&c, kind, scope_id).unwrap().unwrap();
                    assert!(row.pending_hash.is_none());
                    if action == "approve" { assert!(row.accepted.unwrap().contains("Ask before publishing")); }
                    else { assert!(!row.accepted.unwrap_or_default().contains("Ask before publishing")); }
                }
            }
        }
    }
}

#[test]
fn legacy_rules_remain_inherited_and_counted_after_migration() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    seed(&s, "codex", true);
    let c = db(&s);
    c.execute_batch("INSERT INTO chat_sessions(id,project,title,created) VALUES('child','identity','Child','2026-01-01');
        INSERT INTO chat_spawns(child,parent) VALUES('child','ppm-agent');
        INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('reports','ppm-agent','- Keep reports safe.','- Keep reports safe.',1);
        UPDATE codex_sessions SET thread_id='thread-agent';").unwrap();
    let text = merged::text_for_session(&c, "child").unwrap().unwrap();
    assert!(text.contains("Keep reports safe."));
    assert_eq!(merged::count_rule_lines_in_db(&c, "child"), 1);
    assert_eq!(write::layer_max_bytes(&c, "reports", "thread-agent").unwrap(), 16384);
}
