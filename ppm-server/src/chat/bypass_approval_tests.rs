//! Exercise the real turn actor, hooks and fallback permissions, without executing any tool.
use super::{approval_test_support::run_probe, *};

async fn probe(kind: &str, scope: Option<&str>) {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("demo");
    std::fs::create_dir_all(project.join("designs/sample")).unwrap();
    std::fs::write(project.join("designs/sample/index.html"), "sample").unwrap();
    std::fs::write(project.join("designs/sample/design.json"),
        r#"{"title":"Sample","entry":"index.html"}"#).unwrap();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(&home);
    let sid = uuid::Uuid::new_v4().to_string();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [project.to_str().unwrap()]).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('remembered_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [json!({"enabled":true}).to_string()]).unwrap();
        if kind == "design" {
            db.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?1,'sample')", [&sid]).unwrap();
        }
    }
    let cli = tmp.path().join("probe.py");
    let marker = tmp.path().join("completed");
    let script = include_str!("bypass_approval_probe.py")
        .replace("__MARKER__", &serde_json::to_string(&marker).unwrap())
        .replace("__SCOPE__", &serde_json::to_string(&scope).unwrap());
    crate::test_fakes::write_fake(&cli, &script);
    let mode = if scope.is_some() { "acceptEdits" } else { "bypassPermissions" };
    let prompt = if kind == "skill" { "/ak-engineer:ak-ui-ux-pro-max UI hiện tại chưa đẹp" } else { "probe" };
    let (cards, _) = run_probe(&server, &project, &cli, &sid, mode, prompt).await;
    assert!(marker.exists(), "provider must complete every allow assertion");
    if let Some(scope) = scope {
        assert_eq!(cards.len(), 2, "only the first PowerShell and Skill calls ask: {cards:?}");
        for card in &cards {
            assert!(card.get("rule").is_some());
            assert!(card.get("remember").is_some());
        }
        if scope == "remember" {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            let (count, uses): (i64, i64) = db.query_row(
                "SELECT COUNT(*), SUM(use_count) FROM approval_rules", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!((count, uses), (2, 4));
        } else if scope == "project" {
            let reloaded = super::super::approval_rules::ChatRules::default();
            assert!(reloaded.saved_approval(&home, "another-chat", project.to_str(), "Skill",
                &json!({"skill":"ak-engineer:ak-ui-ux-pro-max"})).is_some());
        }
    } else {
        assert!(cards.is_empty(), "Bypass must create no tool approval card: {cards:?}");
    }
}

#[tokio::test]
async fn design_bypass_never_asks_for_six_tools() { probe("design", None).await; }

#[tokio::test]
async fn skill_bypass_never_asks_for_six_tools() { probe("skill", None).await; }

#[tokio::test]
async fn normal_bypass_never_asks_for_six_tools() { probe("normal", None).await; }

#[tokio::test]
async fn design_remembers_chat_allow_on_the_next_callback() { probe("design", Some("chat")).await; }

#[tokio::test]
async fn design_remembers_project_allow_on_the_next_callback() { probe("design", Some("project")).await; }

#[tokio::test]
async fn design_remembers_database_allow_on_the_next_callback() { probe("design", Some("remember")).await; }
