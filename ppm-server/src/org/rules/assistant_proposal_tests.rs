use super::*;
use super::identity_tests::{db, seed};

#[tokio::test]
async fn assistant_proposals_always_wait_and_user_decisions_are_reversible() {
    for kind in ["global", "project"] {
        for mode in ["append", "replace"] {
            for action in ["approve", "revert"] {
                let dir = tempfile::tempdir().unwrap();
                let s = crate::test_server(dir.path());
                seed(&s, "codex", true);
                let c = db(&s);
                let path = dir.path().join("project");
                std::fs::create_dir_all(path.join(".ppm")).unwrap();
                let key = path.to_str().unwrap();
                c.execute("UPDATE projects SET path=?", [key]).unwrap();
                c.execute("UPDATE manager_chats SET project_key=?1,project_path=?1", [key]).unwrap();
                c.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant','{\"rule_changes_need_approval\":false,\"permission_mode\":\"full\"}')", []).unwrap();
                assert!(!crate::assistant::settings::ai_rule_changes_wait_for_approval(&c));
                let id = if kind == "global" { "*" } else { key };
                let base = "- Existing rule\n";
                c.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES(?1,?2,?3,?3,1)", params![kind,id,base]).unwrap();
                std::fs::write(path.join(".ppm/manager.md"), base).unwrap();
                let caller = || propose::ProposeCaller { session_id: "assistant-test".into(), is_assistant: true };
                let args = json!({"scope":kind,"project":"identity","mode":mode,"text":"- Proposed rule","reason":"Test user control"});
                let result = propose::propose(&s, caller(), args.clone()).await.unwrap();
                let propose::ProposeOutcome::Held { hash, added, removed, .. } = result else { panic!("must always hold") };
                assert!(added.is_empty() && removed.is_empty());
                assert_eq!(propose::read_stored(&c, kind, id).unwrap().unwrap().accepted.as_deref(), Some(base));
                assert_eq!(std::fs::read_to_string(path.join(".ppm/manager.md")).unwrap(), base);
                assert!(matches!(propose::propose(&s, caller(), args).await.unwrap(), propose::ProposeOutcome::AlreadyHeld { .. }));
                write::decide_layer_from_telegram(s.clone(), kind, id, action, &hash).await.unwrap();
                let logs = crate::assistant::settings_log::list(&c, 10, None).unwrap();
                if action == "approve" {
                    assert_eq!(logs.len(), 1);
                    let change_id = logs[0]["id"].as_i64().unwrap();
                    c.execute("UPDATE org_rules SET pending_hash='another-proposal' WHERE scope_kind=? AND scope_id=?", params![kind,id]).unwrap();
                    assert!(crate::assistant::settings_tools::plan_undo(&c, &json!({"changeId":change_id})).is_err());
                    c.execute("UPDATE org_rules SET pending_hash=NULL WHERE scope_kind=? AND scope_id=?", params![kind,id]).unwrap();
                    let plan = crate::assistant::settings_tools::plan_undo(&c, &json!({"changeId":change_id})).unwrap();
                    assert!(plan.always_ask.is_some(), "Full mode cannot skip approval for undo");
                    assert!(plan.summary["headline"].as_str().unwrap().contains(logs[0]["label"].as_str().unwrap()));
                    let result = assistant_log::undo(&s, change_id, crate::assistant::settings_apply::UndoOpts {
                        approval: "user", origin: "ppm", session_id: None,
                    }).await.unwrap();
                    assert!(matches!(result, crate::assistant::settings_apply::UndoOutcome::Done { .. }));
                    assert!(crate::assistant::settings_tools::plan_undo(&c, &json!({"changeId":change_id})).is_err());
                } else { assert!(logs.is_empty()); }
                assert_eq!(propose::read_stored(&c, kind, id).unwrap().unwrap().accepted.as_deref(), Some(base));
            }
        }
    }
}

#[tokio::test]
async fn assistant_global_is_read_only_and_stale_approval_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    seed(&s, "claude", true);
    let c = db(&s);
    let caller = |is_assistant| propose::ProposeCaller { session_id: "ppm-agent".into(), is_assistant };
    let args = json!({"scope":"global","text":"- Proposed rule","reason":"Test"});
    assert!(propose::propose(&s, caller(false), args.clone()).await.is_err());
    let held = propose::propose(&s, caller(true), args).await.unwrap();
    let propose::ProposeOutcome::Held { hash, .. } = held else { panic!("must hold") };
    c.execute("UPDATE org_rules SET accepted='- User edited' WHERE scope_kind='global'", []).unwrap();
    assert!(write::decide_layer_from_telegram(s.clone(), "global", "*", "approve", &hash).await.is_err());
    let get = crate::assistant::settings_tools::get(&c, &json!({"keys":["manager_rules.global"]})).unwrap();
    assert_eq!(get["settings"][0]["value"], "- User edited");
    assert_eq!(get["settings"][0]["readOnly"], true);
    assert!(crate::assistant::settings_tools::plan_set(&c, &json!({"changes":[{"key":"manager_rules.global","value":"- Bypass"}]})).is_err());
    assert_eq!(propose::read_stored(&c, "global", "*").unwrap().unwrap().accepted.as_deref(), Some("- User edited"));
    assert!(!matches!(crate::assistant::settings_entries::lookup(&c, "manager_rules.global"), crate::assistant::settings_catalog::Lookup::Setting(_)));
    assert!(propose::propose(&s, caller(true), json!({"scope":"project","project":"missing","text":"x","reason":"Test"})).await.is_err());
}
