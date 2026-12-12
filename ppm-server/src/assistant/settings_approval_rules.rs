//! The catalog rows for remembered approvals ("Allow & remember"): one switch per rule, on while the rule exists.
//! The rules in force read `true`; a rule removed in the last 90 days (kept in `approval_rules_removed`) reads `false`,
//! so an Undo can put it back. A rule is never made here: only a press on a card makes one.
//!
//! Protection: removing a rule (on → off) only makes PPM ask more, so Full mode does it without a card and Ask mode
//! asks. Putting one back (off → on, an Undo included) lets a kind of request run unasked again, so it always asks
//! with a card, Full mode included.
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::Base;
use super::settings_catalog::WriteCall;
use rusqlite::Connection;
use serde_json::{json, Value};

const CATEGORY: &str = "approvals";
const LABEL_CHARS: usize = 80;
const RESTORES: &str = "It lets a kind of request run again without asking you";

struct Rule {
    id: String,
    project: String,
    label: String,
}

fn rules(db: &Connection, table: &str) -> Vec<Rule> {
    let removed_only = if table == "approval_rules_removed" { " WHERE id NOT IN (SELECT id FROM approval_rules)" } else { "" };
    db.prepare(&format!("SELECT id, project_name, label FROM {table}{removed_only} ORDER BY created_at DESC, rowid DESC"))
        .and_then(|mut st| st.query_map([], |r| Ok(Rule { id: r.get(0)?, project: r.get(1)?, label: r.get(2)? }))?.collect())
        .unwrap_or_default()
}

fn short(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= LABEL_CHARS { t.to_owned() } else { format!("{}…", t.chars().take(LABEL_CHARS).collect::<String>()) }
}

fn in_force(db: &Connection, id: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM approval_rules WHERE id=?1)", [id], |r| r.get(0)).unwrap_or(false)
}

pub(super) fn approval_rule_rows(db: &Connection) -> Vec<Entry> {
    let removed = rules(db, "approval_rules_removed");
    rules(db, "approval_rules")
        .into_iter()
        .chain(removed)
        .map(|rule| {
            let (read_id, write_id) = (rule.id.clone(), rule.id.clone());
            Base::direct(
                format!("approvals.rules.{}", rule.id),
                CATEGORY,
                format!("Approvals → Allow & remember → {}: {}", short(&rule.project), short(&rule.label)),
                Spec::Boolean,
            )
            .with(
                move |db| json!(in_force(db, &read_id)),
                move |_, v| {
                    let path = format!("/api/approval-rules/{write_id}");
                    if v == &json!(true) {
                        WriteCall { method: "POST", path: format!("{path}/restore"), body: json!({}) }
                    } else {
                        WriteCall { method: "DELETE", path, body: Value::Null }
                    }
                },
            )
            .when(|_, after| after == &json!(true), "when it puts a removed rule back")
            .reason(RESTORES)
            .noted("Off removes the rule: that kind of request asks with a card again. New rules are made only by the user pressing Allow & remember on a card.")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    const KEPT: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const GONE: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE approval_rules(id TEXT PRIMARY KEY, project_key TEXT NOT NULL, project_name TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, label TEXT NOT NULL, created_at INTEGER NOT NULL, created_via TEXT NOT NULL, last_used_at INTEGER, use_count INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE approval_rules_removed(id TEXT PRIMARY KEY, project_key TEXT NOT NULL, project_name TEXT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, label TEXT NOT NULL, created_at INTEGER NOT NULL, created_via TEXT NOT NULL, last_used_at INTEGER, use_count INTEGER NOT NULL DEFAULT 0, removed_at INTEGER NOT NULL);
             INSERT INTO approval_rules VALUES('{KEPT}','/p','ppm','bash','git status','Run git status',1,'ws',NULL,3);
             INSERT INTO approval_rules_removed VALUES('{GONE}','/p','ppm','bash','bun test','Run bun test',1,'ws',NULL,0,5);"
        ))
        .unwrap();
        db
    }

    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn a_rule_reads_on_while_it_exists_and_off_once_removed() {
        let db = scratch();
        let kept = entry(&db, &format!("approvals.rules.{KEPT}"));
        assert_eq!(kept.label, "Approvals → Allow & remember → ppm: Run git status");
        assert_eq!((kept.read)(&db), json!(true));
        assert_eq!((kept.write)(&db, &json!(false)), WriteCall { method: "DELETE", path: format!("/api/approval-rules/{KEPT}"), body: Value::Null });
        let gone = entry(&db, &format!("approvals.rules.{GONE}"));
        assert_eq!((gone.read)(&db), json!(false));
        assert_eq!((gone.write)(&db, &json!(true)).path, format!("/api/approval-rules/{GONE}/restore"));
        assert!(matches!(lookup(&db, "remembered_approvals"), Lookup::Refused(_)), "the switch and new rules stay the user's");
    }

    #[test]
    fn removing_needs_no_card_in_full_mode_and_putting_back_always_does() {
        let db = scratch();
        let kept = entry(&db, &format!("approvals.rules.{KEPT}"));
        assert_eq!(change_tier(&kept, &json!(true), &json!(false)), Tier::Direct);
        assert_eq!(change_tier(&kept, &json!(false), &json!(true)), Tier::Card);
    }
}

/// `settings_set` then `settings_undo` through the real routes, as the Assistant's endpoint runs them after its card
/// (`settings_write::call`): what each changes, what it records, and which step asks even in Full mode.
#[cfg(test)]
mod round_trip_tests {
    use crate::assistant::settings_route::in_process;
    use crate::assistant::settings_tools::{apply_set, apply_undo, plan_set, plan_undo, SetPlan, ToolContext};
    use serde_json::{json, Value};

    const RULE: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn db(server: &crate::Server) -> crate::storage::Db {
        crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap()
    }
    fn ctx() -> ToolContext {
        ToolContext { session_id: None, origin: "ppm" }
    }
    fn ready(plan: Result<SetPlan, String>) -> crate::assistant::settings_tools::Plan {
        match plan.unwrap() {
            SetPlan::Ready(p) => p,
            SetPlan::Unchanged => panic!("nothing to change"),
        }
    }

    #[tokio::test]
    async fn a_projects_limit_is_set_recorded_and_undone_back_to_the_global_number() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        db(&server).execute("INSERT INTO projects(name,path,sort_order) VALUES('web','/w',0)", []).unwrap();
        let key = "collab.projects.web.max_auto_messages_per_pair";
        let plan = ready(plan_set(&db(&server), &json!({"changes":[{"key":key,"value":5}]})));
        assert!(plan.always_ask.is_none(), "5 is tighter than the global 20: no card in Full mode");
        let done = apply_set(&server, &in_process(server.clone()), &ctx(), &plan, true).await.unwrap();
        assert_eq!(done["outcome"], "changed");
        let ai = crate::chat::prepare::config(&db(&server)).unwrap();
        assert_eq!(crate::collab::pair_limit::resolve(&ai, "web", "a", "b"), Some(5));

        let id = done["changes"][0]["changeId"].as_i64().unwrap();
        let undo = plan_undo(&db(&server), &json!({"changeId":id})).unwrap();
        assert!(undo.always_ask.is_some(), "back to 20 loosens the limit: a card even in Full mode");
        let undone = apply_undo(&server, &in_process(server.clone()), &ctx(), &undo, false).await.unwrap();
        assert_eq!(undone["outcome"], "undone");
        let ai = crate::chat::prepare::config(&db(&server)).unwrap();
        assert_eq!(ai["session_collab"]["projectPairLimits"], json!({}), "the project's own number is gone again");
        assert_eq!(crate::collab::pair_limit::resolve(&ai, "web", "a", "b"), Some(20));
    }

    #[tokio::test]
    async fn a_removed_rule_is_recorded_and_its_undo_puts_it_back_with_a_card() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        db(&server)
            .execute(
                "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,use_count) VALUES(?1,'/p','ppm','bash','git status','Run git status',1,'ws',2)",
                [RULE],
            )
            .unwrap();
        let key = format!("approvals.rules.{RULE}");
        let plan = ready(plan_set(&db(&server), &json!({"changes":[{"key":key,"value":false}]})));
        assert!(plan.always_ask.is_none(), "removing a rule only makes PPM ask more");
        let done = apply_set(&server, &in_process(server.clone()), &ctx(), &plan, true).await.unwrap();
        assert_eq!(done["changes"][0]["after"], "Off");
        let left: i64 = db(&server).query_row("SELECT count(*) FROM approval_rules", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);

        let id = done["changes"][0]["changeId"].as_i64().unwrap();
        let undo = plan_undo(&db(&server), &json!({"changeId":id})).unwrap();
        assert!(undo.always_ask.as_deref().unwrap().starts_with("It lets a kind of request run again without asking you"));
        apply_undo(&server, &in_process(server.clone()), &ctx(), &undo, false).await.unwrap();
        let back: (String, i64) = db(&server).query_row("SELECT pattern, use_count FROM approval_rules WHERE id=?1", [RULE], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(back, ("git status".to_owned(), 2));
        let undone: Value = crate::assistant::settings_log::get(&db(&server), id).unwrap().unwrap();
        assert!(!undone["undoneBy"].is_null());
    }
}
