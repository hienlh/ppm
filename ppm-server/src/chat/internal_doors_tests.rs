//! ppm/25: every door that takes a session id answers an internal chat (`chat::internal`) as a chat of no project, and
//! every reader by project leaves it out. One case per door; doors private to their module have theirs beside them
//! (`collab::send`, `tab_tools::session_history`, `basic::sessions`, `basic::chat_search`, `cli::slice_c::project_ctx`,
//! `tab_tools::work_stats`). See `docs/design/sdk-host-turns-b.md` → Tests → `__internal__`.
use super::internal::fixture;
use serde_json::json;

#[tokio::test]
async fn session_id_doors_answer_an_internal_chat_as_no_chat_of_theirs() {
    let f = fixture::new();
    let db = f.db();
    let demo = crate::assistant::project_scope::Listed { name: "demo".into(), path: f.proj.to_string_lossy().into_owned() };
    for id in f.internal() {
        // `/api/sessions-mcp` `session_status`, from a project chat and from the Assistant (its caller policy).
        for project in ["demo", crate::assistant::sessions::PROJECT] {
            let out = crate::collab::status(f.server.clone(), project.into(), f.project_chat.clone(), json!({"session_ids":[id]}), false).await.unwrap();
            let shown = out.to_string();
            assert!(shown.contains("No PPM session with that id"), "{project}: {shown}");
            assert!(!shown.contains("PPM Assistant chat"), "{project}: an internal chat is not the Assistant's: {shown}");
        }
        // The session an id names inside a project (send, spawn records, links).
        for project in ["demo", crate::assistant::sessions::PROJECT] {
            assert_eq!(crate::collab::original(&db, project, id).unwrap(), None, "{project}");
        }
        assert_eq!(crate::collab::original(&db, super::internal::PROJECT, id).unwrap().as_deref(), Some(id), "only its own owner names it");
        // Session-schedule targets: `?session=`, `--session` and the `session_schedule_*` tools all resolve here.
        assert!(crate::schedules::session::resolve_target(&db, id).is_err());
        // The Assistant's project-scoped session tools (`chat_answer_approval`, `chat_read`, …).
        assert!(crate::assistant::project_scope::resolve_session_target_in(&db, std::path::Path::new("/nonexistent-ppm-home"), &demo, &json!(id), None, None).is_err());
        // A manager chat cannot be one.
        assert!(crate::assistant::managers::check_assign_in_db(&db, "demo", &demo.path, id).is_err());
    }
    // The project's own chat still resolves through the same doors.
    assert_eq!(crate::collab::original(&db, "demo", &f.project_chat).unwrap().as_deref(), Some(f.project_chat.as_str()));
}

#[tokio::test]
async fn readers_by_project_leave_internal_chats_out() {
    let f = fixture::new();
    let db = f.db();
    let none = f.tmp.path().join("no-claude");
    for project in ["demo", crate::assistant::sessions::PROJECT] {
        let listed = crate::chat::sessions::list_sessions_inner(&db, &f.server.home, project, None, "", 500, 0, Some(&none)).unwrap().to_string();
        for id in f.internal() {
            assert!(!listed.contains(id), "{project} lists {id}: {listed}");
        }
    }
    // `__internal__` is no project a list can be asked for.
    assert!(crate::chat::sessions::list_sessions_inner(&db, &f.server.home, super::internal::PROJECT, None, "", 500, 0, Some(&none)).is_err());
    // Registration refuses the name, as it refuses the Assistant's.
    assert!(crate::basic::projects::reserved(super::internal::PROJECT).is_err());
    // Attention: nothing live, and nothing recorded.
    assert!(f.server.chats.list_live().is_empty());
}
