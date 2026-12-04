//! `ppm chat mode <session-id> <mode>` (`76b70b9d1:src/cli/commands/chat-cmd-mode.ts`): switches one
//! chat's permission mode through the running PPM (`POST /chat/sessions/:id/permission-mode`).
//! Making a chat stricter happens at once. Giving it more rights shows a card in that chat — in PPM,
//! and on Telegram where the chat's cards go — and the command waits for the user's answer (up to an
//! hour; Ctrl+C gives up and takes the card back).
//!
//! From an AI chat's shell a raise is refused before anything is asked (advisory, like every
//! "refused from an AI chat" in the CLI). With no PPM running a lowered mode is stored directly; a
//! raise is refused, since nobody can be asked.

use super::chat::session_sub;
use super::project_ctx::{encode_uri_component, fail, open_db_readonly_if_present, ChatTarget, C_DIM, C_GREEN, C_RESET};
use crate::chat::permission_mode::{is_mode_raise, label, parse, stored_any_alias};
use crate::cli::{
    client::{in_ai_chat, CliClient, CliContext, ClientError},
    slice_d::{cmdr::Matches, js_field, js_truthy, with_progress},
};
use serde_json::{json, Map, Value};
use std::time::Duration;

/// How long the command waits for the user's answer to the card: the card's own hour, and a margin.
const RAISE_WAIT: Duration = Duration::from_secs(61 * 60);
const MODES_HELP: &str = "plan, default, acceptEdits, bypassPermissions";

pub(super) fn description() -> String {
    format!("Switch a chat's permission mode ({MODES_HELP}); more rights wait for the user's approval on a card")
}

/// The mode this chat is stored in, under any id it has had; None with no database or no row.
fn stored_mode(ctx: &CliContext, id: &str) -> Option<String> {
    open_db_readonly_if_present(ctx).ok().flatten().and_then(|db| stored_any_alias(&db, id))
}

/// Stores `mode` with no server running, only if it lowers or keeps the chat's stored mode. The read
/// of that mode, the decision and the writes under every id the chat has had (as the route's
/// `applyChatPermissionMode` does) are one `BEGIN IMMEDIATE` transaction: a second CLI that read the
/// same mode waits for the first to commit and then judges against what it wrote, so a stale read can
/// never turn Plan into Ask unapproved. `Ok(None)`: nothing stored (no mode of its own, or a raise);
/// `Ok(Some(from))`: stored, `from` being the mode read inside the transaction.
fn store_lowered(ctx: &CliContext, id: &str, mode: &str) -> Result<Option<String>, String> {
    let mut db = crate::storage::open_db_file(&ctx.home, &ctx.db_file, None).map_err(|e| e.to_string())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let Some(current) = stored_any_alias(&tx, id).filter(|current| !is_mode_raise(Some(current), mode)) else {
        return Ok(None);
    };
    for alias in crate::chat::permission_mode::mode_ids(&tx, id).map_err(|e| e.to_string())? {
        tx.execute(
            "INSERT INTO chat_permission_modes(id,mode) SELECT id,?2 FROM chat_sessions WHERE id=?1
             ON CONFLICT(id) DO UPDATE SET mode=excluded.mode",
            rusqlite::params![alias, mode],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(current))
}

/// With no server running: a lowered mode is stored, a raise is refused (nobody can approve it).
fn store_directly(ctx: &CliContext, t: &ChatTarget, mode: &str) {
    match store_lowered(ctx, &t.id, mode) {
        Ok(Some(current)) => {
            // Said once the decision is made (in the transaction), so a refusal never claims to store.
            eprintln!("{C_DIM}No PPM is running: storing the mode directly.{C_RESET}");
            println!("{C_GREEN}Mode:{C_RESET} {} {} → {}. Its next message starts in it.", t.id, label(&current), label(mode));
        }
        Ok(None) => fail("No PPM is running, so nobody can approve giving this chat more rights. Start PPM and run this again."),
        Err(e) => fail(&e),
    }
}

/// What the route answered, as the reference prints it: one line per `console.log`.
fn result_lines(result: &Value) -> Vec<String> {
    let message = format!("{C_DIM}{}{C_RESET}", js_field(result, "message"));
    if !js_truthy(&result["changed"]) {
        return vec![message];
    }
    let who = match result["allowedBy"].as_str() {
        Some("card") => " (allowed on the card)",
        Some("project") => " (Bypass already allowed for this project)",
        _ => "",
    };
    vec![
        format!(
            "{C_GREEN}Mode:{C_RESET} {} {} → {}{who}",
            js_field(result, "sessionId"),
            label(&js_field(result, "from")),
            label(&js_field(result, "to"))
        ),
        message,
    ]
}

pub(super) async fn run(client: &mut CliClient, t: &ChatTarget, m: &Matches) {
    let raw = m.arg(1).unwrap_or_default();
    let Some(mode) = parse(&json!(raw)) else {
        fail(&format!("\"{raw}\" is not a mode; use one of: {MODES_HELP} (or ask, edits, bypass)"));
    };
    // A raise is decided on the server, from the mode the chat really runs in; the shell's mark only
    // stops an AI from asking at all.
    if in_ai_chat() {
        let stored = stored_mode(client.context(), &t.id);
        if stored.as_deref().map_or(true, |s| is_mode_raise(Some(s), mode)) {
            fail("Not run from an AI chat: giving a chat more rights is the user's call. PPM Assistant and manager chats can ask with session_set_mode; anyone else, ask the user.");
        }
    }
    eprintln!(
        "{C_DIM}If this gives the chat more rights, a card asks the user in that chat (PPM, Telegram) and this waits for the answer.{C_RESET}"
    );
    let mut body = Map::new();
    body.insert("mode".into(), json!(mode));
    if let Some(reason) = m.value("--reason").filter(|r| !r.is_empty()) {
        body.insert("reason".into(), json!(reason));
    }
    let path = format!("/project/{}{}", encode_uri_component(&t.project), session_sub(&t.id, "/permission-mode"));
    let sent = with_progress(client.request("POST", &path, Some(Value::Object(body)), RAISE_WAIT), true).await;
    let result = match sent {
        Ok(v) => v,
        Err(ClientError::ServerDown(_)) => return store_directly(client.context(), t, mode),
        Err(e) => fail(&e.to_string()),
    };
    for line in result_lines(&result) {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &std::path::Path) -> CliContext {
        CliContext {
            home: dir.to_path_buf(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: dir.join("ppm-rs.db"),
            strict_instance: None,
        }
    }

    fn seed(dir: &std::path::Path) -> CliContext {
        let db = crate::storage::open_db_file(dir, "ppm-rs.db", None).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        for id in ["c1", "thread-1"] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','t','2026-12-04T00:00:00.000Z')", [id]).unwrap();
        }
        db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES('c1','acceptEdits')", []).unwrap();
        ctx(dir)
    }

    #[test]
    fn only_a_lowered_or_kept_mode_may_be_stored_with_no_server() {
        let dir = tempfile::tempdir().unwrap();
        let c = seed(dir.path());
        assert_eq!(store_lowered(&c, "c1", "bypassPermissions"), Ok(None), "a raise needs somebody to approve it");
        assert_eq!(stored_mode(&c, "c1").as_deref(), Some("acceptEdits"), "and writes nothing");
        assert_eq!(store_lowered(&c, "thread-1", "plan"), Ok(None), "a chat with no stored mode is refused");
        assert_eq!(store_lowered(&c, "c1", "acceptEdits"), Ok(Some("acceptEdits".into())), "keeping it is allowed");
        assert_eq!(store_lowered(&c, "c1", "plan"), Ok(Some("acceptEdits".into())));
        assert_eq!(stored_mode(&c, "c1").as_deref(), Some("plan"));
        // Plan to Ask is a raise now: the second call judges against what the first wrote.
        assert_eq!(store_lowered(&c, "c1", "default"), Ok(None));
        assert_eq!(stored_mode(&c, "c1").as_deref(), Some("plan"));
        // An id with no row of its own in `chat_sessions` is left alone.
        assert_eq!(store_lowered(&c, "nobody", "plan"), Ok(None));
    }

    /// Two CLIs both read Smart; one commits Plan; the other, asking for Ask, must see Plan and be
    /// refused rather than commit Ask over it from its stale read.
    #[test]
    fn a_second_writer_judges_against_the_mode_the_first_committed() {
        let dir = tempfile::tempdir().unwrap();
        let c = seed(dir.path());
        // The first writer holds the write lock with Plan uncommitted.
        let mut first = crate::storage::open_db_file(dir.path(), "ppm-rs.db", None).unwrap();
        let tx = first.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        assert_eq!(stored_any_alias(&tx, "c1").as_deref(), Some("acceptEdits"));
        tx.execute("UPDATE chat_permission_modes SET mode='plan' WHERE id='c1'", []).unwrap();
        let second = {
            let c = ctx(dir.path());
            std::thread::spawn(move || store_lowered(&c, "c1", "default"))
        };
        // The second call has read nothing yet: it is waiting for the lock, not deciding on Smart.
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!second.is_finished(), "the second writer must wait for the first transaction");
        tx.commit().unwrap();
        assert_eq!(second.join().unwrap(), Ok(None), "Plan to Ask is a raise");
        assert_eq!(stored_mode(&c, "c1").as_deref(), Some("plan"));
    }

    #[test]
    fn the_answer_names_who_allowed_a_raise() {
        use serde_json::json;
        let changed = |by: &str| json!({"changed": true, "sessionId": "c1", "from": "default", "to": "bypassPermissions", "allowedBy": by, "message": "done"});
        let first = |by: &str| result_lines(&changed(by)).remove(0);
        assert!(first("card").ends_with("Ask before edits → Bypass permissions (allowed on the card)"), "{}", first("card"));
        assert!(first("project").ends_with("Bypass permissions (Bypass already allowed for this project)"));
        assert!(first("none").ends_with("Bypass permissions"));
        assert_eq!(result_lines(&changed("none")).len(), 2);
        let same = result_lines(&json!({"changed": false, "message": "already there"}));
        assert_eq!(same, vec![format!("{C_DIM}already there{C_RESET}")]);
        // A message the route did not send reads like JavaScript's `undefined`.
        assert_eq!(result_lines(&json!({"changed": 0})), vec![format!("{C_DIM}undefined{C_RESET}")]);
    }

    #[test]
    fn the_description_lists_the_modes() {
        assert_eq!(
            description(),
            "Switch a chat's permission mode (plan, default, acceptEdits, bypassPermissions); more rights wait for the user's approval on a card"
        );
    }
}
