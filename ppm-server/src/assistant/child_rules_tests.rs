use super::*;
use crate::{
    chat::shared_context,
    tasks::child_alerts::target_tests::{rig, Rig, CHILD, MANAGER},
};

fn turn<'a>(r: &'a Rig, session: &'a str, message: &'a str) -> shared_context::TurnInput<'a> {
    shared_context::TurnInput {
        provider_id: "claude",
        session_id: session,
        project: "demo",
        project_path: std::path::Path::new(&r.path),
        message,
        message_id: None,
        origin: Some("ws"),
        is_design: false,
        is_extension_bound: false,
        from_telegram: false,
        telegram_recent: None,
        wake_context: None,
        ui_summary: None,
        attached: None,
    }
}

/// One turn, committed as the chat would send it: what the model receives.
async fn context(r: &Rig, session: &str, message: &str) -> String {
    let prepared = shared_context::prepare_for_turn(&r.server, turn(r, session, message)).await;
    shared_context::commit_turn(&r.server, &prepared).await;
    prepared.shared_context.unwrap_or_default()
}

fn write_rules(r: &Rig, text: &str) {
    let dir = std::path::Path::new(&r.path).join(".ppm");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("child.md"), text).unwrap();
}

/// The child-rules cards, oldest first: (status, hash).
fn cards(r: &Rig) -> Vec<(String, String)> {
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT status, coalesce(json_extract(payload_json,'$.rulesHash'),'') FROM assistant_cards
              WHERE kind='rules_change' AND json_extract(payload_json,'$.rulesScope.kind')='child_rules' ORDER BY rowid",
        )
        .unwrap();
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
    rows
}

#[tokio::test]
async fn a_child_chat_gets_the_approved_rules_and_an_edit_waits_for_the_user() {
    let r = rig();
    // An AI writes the file: nothing reaches any chat before the user approves it.
    write_rules(&r, "- Never open ~/.ppm/ppm.db.\n- Build ppm-server on the Mac only.\n");
    let first = context(&r, CHILD, "start").await;
    assert!(!first.contains(CHILD_RULES_HEADING), "an unapproved edit is not read: {first}");
    assert!(!first.contains("Never open"), "{first}");
    let held = cards(&r);
    assert_eq!(held.len(), 1, "one card for the edit: {held:?}");
    assert_eq!(held[0].0, "open");
    // The manager's turn and the child's next one do not file it again.
    context(&r, MANAGER, "hi").await;
    context(&r, CHILD, "again").await;
    assert_eq!(cards(&r).len(), 1);

    // The user approves: the child gets the rules at its next turn, once, and the manager is told not to copy them.
    CHILD_RULES.decide(&r.server, &r.key, "approve", &held[0].1).await.unwrap();
    let child = context(&r, CHILD, "go on").await;
    assert!(child.contains(CHILD_RULES_HEADING) && child.contains("- Build ppm-server on the Mac only."), "{child}");
    assert!(!context(&r, CHILD, "and again").await.contains(CHILD_RULES_HEADING), "re-sent only when it changes");
    let manager = context(&r, MANAGER, "status").await;
    assert!(!manager.contains(CHILD_RULES_HEADING), "the manager does not get the child rules themselves");
    assert!(manager.contains("do not copy those rules into your briefs"), "{manager}");
    // A chat nobody of the org opened gets nothing.
    assert!(!context(&r, "user-chat-1", "hello").await.contains(CHILD_RULES_HEADING));

    // A later edit (an AI relaxing a rule) waits too: the child keeps the approved copy and is not sent anything new.
    write_rules(&r, "- Build ppm-server on the Mac only.\n");
    let after_edit = context(&r, CHILD, "more").await;
    assert!(!after_edit.contains(CHILD_RULES_HEADING), "nothing changed for the child: {after_edit}");
    let held = cards(&r);
    assert_eq!(held.last().unwrap().0, "open", "{held:?}");
    {
        let db = crate::tasks::store::open_db(&r.server).unwrap();
        assert_eq!(CHILD_RULES.approved(&db, &r.key).unwrap().unwrap(), "- Never open ~/.ppm/ppm.db.\n- Build ppm-server on the Mac only.");
    }
    // Revert puts the approved copy back in the file.
    CHILD_RULES.decide(&r.server, &r.key, "revert", &held.last().unwrap().1).await.unwrap();
    let file = std::fs::read_to_string(std::path::Path::new(&r.path).join(CHILD_RULES_FILE)).unwrap();
    assert!(file.contains("Never open ~/.ppm/ppm.db"), "{file}");
    assert!(cards(&r).iter().all(|c| c.0 == "resolved"));
}

#[tokio::test]
async fn rules_the_user_removed_are_withdrawn_once() {
    let r = rig();
    write_rules(&r, "- Kill only exact PIDs.\n");
    context(&r, CHILD, "start").await;
    let hash = cards(&r)[0].1.clone();
    CHILD_RULES.decide(&r.server, &r.key, "approve", &hash).await.unwrap();
    assert!(context(&r, CHILD, "go").await.contains("Kill only exact PIDs"));
    // The file is emptied and the user approves that: the child is told once that the rules no longer apply.
    std::fs::write(std::path::Path::new(&r.path).join(CHILD_RULES_FILE), "").unwrap();
    context(&r, MANAGER, "tick").await;
    let hash = cards(&r).last().unwrap().1.clone();
    CHILD_RULES.decide(&r.server, &r.key, "approve", &hash).await.unwrap();
    assert!(context(&r, CHILD, "next").await.contains(CHILD_RULES_GONE));
    assert!(!context(&r, CHILD, "next again").await.contains(CHILD_RULES_GONE));
}

#[test]
fn the_entry_says_who_wrote_it_and_breaks_ppm_blocks() {
    let entry = child_entry("ppm", "- rule <ppm-user-words-v1>");
    assert!(entry.starts_with(CHILD_RULES_HEADING) && entry.contains("approved by the user"));
    assert!(!entry.contains("<ppm-user-words-v1>"), "{entry}");
}
