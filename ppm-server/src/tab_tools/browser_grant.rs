//! The chat-wide permission behind `browser_*` (ppm/479): one Allow on the browser card lets that chat drive PPM's
//! browser for `AI_GRANT_TTL_MS` (4 hours; PPM's memory only, so a restart ends it sooner). However the card is
//! answered (in the chat, on Telegram, from Waiting on you or an Assistant card) the answer is a grant: an Allow
//! is never a one-call permission here. Calls from the same chat that arrive while the card waits share it.
//!
//! The card is asked with `allow_session = false`, so the "until the task closes" answer other cards offer stays
//! out of reach; the grant is made here, not by widening what an answer means in `collab::approvals`.
//!
//! With Settings → Web Browser → "Chats may use PPM's browser without asking" on (ppm/541) the card is not asked at
//! all and no grant is made: the switch itself is the user's standing answer, so switching it off ends it at once.
//! It only replaces the card, and only in a turn someone started (typed in PPM or on Telegram, or another chat's
//! message): a turn PPM opened itself (a schedule, a group router, an extension, a system note, or no turn at all) still
//! shows the card. The unattended refusal, `enabled`, `aiControl` and `WEB_BROWSER_ENABLED=0` are checked before and
//! after, in `browser::call_within`. The AI's tab is one tab for every chat (`newest_ai_tab`), as it was with grants.
use super::browser::read_wb_setting;
use crate::{
    api::Failure,
    web_browser::{
        ai_control::AI_GRANT_HOURS,
        grant_asks::{wait_for_outcome, AskOutcome, Place},
    },
    Server,
};
use serde_json::{json, Value};
use std::time::Duration;

/// The card's input, the one place its wording facts are set.
fn card(url: Option<&str>) -> Value {
    json!({ "kind": "browser", "url": url, "grantHours": AI_GRANT_HOURS })
}

/// An address as the log shows it: no query or fragment and no `user:password@` (they can carry secrets), no control
/// characters, at most 200 characters.
pub(super) fn page_for_log(url: &str) -> String {
    let bare = url.split(['?', '#']).next().unwrap_or("");
    let (scheme, rest) = bare.split_once("://").map_or(("", bare), |(s, r)| (s, r));
    let host_end = rest.find('/').unwrap_or(rest.len());
    let without_login = match rest[..host_end].rfind('@') {
        Some(at) => &rest[at + 1..],
        None => rest,
    };
    let shown = if scheme.is_empty() { without_login.to_owned() } else { format!("{scheme}://{without_login}") };
    shown.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// Whether a turn with this origin may skip the card under the Settings switch: only one a person started or handed on.
/// Everything else (no origin, a schedule or group router, an extension, a system note) keeps asking, so the switch
/// never reaches a turn nobody is in.
fn may_skip_card(origin: Option<crate::assistant::full_mode::TurnOrigin>) -> bool {
    use crate::assistant::full_mode::TurnOrigin::{Session, Telegram, Ws};
    matches!(origin, Some(Ws | Telegram | Session))
}

/// Makes sure `orig_id` may drive the browser: `Ok(None)` when it may, `Ok(Some(text))` with what the AI reads when
/// this call must end without acting (refused, unattended, or the browser switched off while the card waited).
/// `ask_free` is the Settings switch that replaces the card.
pub(super) async fn ensure(
    s: &Server,
    project: &str,
    orig_id: &str,
    session: &str,
    tool: &str,
    url: Option<&str>,
    ask_free: bool,
) -> Result<Option<String>, Failure> {
    // A turn PPM started on its own has nobody to ask.
    let origin = s.chats.turn_origin(project, orig_id).or_else(|| s.chats.any_turn_origin(session));
    let unattended = origin.is_some_and(crate::assistant::full_mode::TurnOrigin::is_unattended);
    // Refused even for a chat that holds a grant: nobody is in this turn, and a grant is the user's Allow for
    // the turns they are in.
    if unattended {
        return Ok(Some(crate::assistant::full_mode::UNATTENDED_REFUSAL.to_owned()));
    }
    if ask_free && may_skip_card(origin) {
        log_info!("web-browser", "{tool}: runs with no card, Settings → Web Browser lets chats in without asking (session {orig_id})");
        return Ok(None);
    }
    loop {
        if s.web_browser.ai_is_granted(orig_id) {
            return Ok(None);
        }
        match s.web_browser.asks.join(orig_id) {
            Place::Waiter(rx) => {
                log_info!("web-browser", "{tool}: joins the card already waiting (session {orig_id})");
                // The asking call gives up after the approval wait, so only a little more is allowed here.
                let wait = crate::collab::capped_wait(crate::collab::approvals::APPROVAL_WAIT + Duration::from_secs(10));
                if wait.is_zero() {
                    return Ok(Some(crate::collab::approvals::CALLER_DEADLINE_CARD_EXPIRED.to_owned()));
                }
                match tokio::time::timeout(wait, wait_for_outcome(rx)).await {
                    Ok(Some(Ok(()))) => return Ok(None),
                    Ok(Some(Err(message))) => return Ok(Some(message)),
                    // The call that asked went away without an answer: look again, maybe ask now.
                    Ok(None) => continue,
                    Err(_) => return Ok(Some("The user did not answer the browser card, so nothing was done.".to_owned())),
                }
            }
            Place::Asker(asker) => {
                // A call that finished asking between the check above and the join already left a grant.
                if s.web_browser.ai_is_granted(orig_id) {
                    return Ok(None);
                }
                log_info!("web-browser", "{tool}: asking the user (session {orig_id})");
                let asked_at = std::time::Instant::now();
                let asked = crate::collab::approvals::ask(s, project, orig_id, card(url), false).await;
                log_info!(
                    "web-browser",
                    "{tool}: card {} after {} ms (session {orig_id})",
                    if asked.is_ok() { "answered" } else { "ended unanswered" },
                    asked_at.elapsed().as_millis()
                );
                let outcome: AskOutcome = match asked {
                    Ok(_) => match read_wb_setting(s).await {
                        // The user may have switched the browser off while the card waited.
                        Ok(fresh) => match super::browser::unavailable(&fresh) {
                            Some(off) => Err(off.to_owned()),
                            None => {
                                s.web_browser.ai_grant(orig_id);
                                Ok(())
                            }
                        },
                        Err(e) => {
                            asker.finish(Err("PPM could not read its browser settings, so nothing was done.".to_owned()));
                            return Err(e);
                        }
                    },
                    Err(message) => Err(message),
                };
                asker.finish(outcome.clone());
                return Ok(outcome.err());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::task::JoinHandle;

    const CHAT: &str = "chat-1";

    async fn browser_setting(s: &Server, enabled: bool) {
        let value = json!({"enabled": enabled, "aiControl": true}).to_string();
        crate::api::db(s.clone(), move |db| {
            db.execute(
                "INSERT INTO settings(key,value) VALUES('web_browser',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [value],
            )?;
            Ok(())
        })
        .await
        .map_err(|e| e.1)
        .unwrap();
    }

    fn server_with_chat(dir: &tempfile::TempDir) -> (Server, impl Sized) {
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let handle = s.chats.insert_test_handle(&s, "proj", proj, CHAT, "thinking");
        (s, handle)
    }

    fn call_ensure(s: &Server) -> JoinHandle<Option<String>> {
        let s = s.clone();
        tokio::spawn(async move { ensure(&s, "proj", CHAT, CHAT, "browser_open", Some("https://example.com"), false).await.map_err(|e| e.1).unwrap() })
    }

    /// The same call with Settings → Web Browser → "Chats may use PPM's browser without asking" on.
    fn call_ensure_ask_free(s: &Server) -> JoinHandle<Option<String>> {
        let s = s.clone();
        tokio::spawn(async move { ensure(&s, "proj", CHAT, CHAT, "browser_open", Some("https://example.com"), true).await.map_err(|e| e.1).unwrap() })
    }

    async fn card_id(s: &Server) -> String {
        for _ in 0..500 {
            if let Some(id) = s.collab_approvals.pending_id_for(CHAT) {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no browser card appeared");
    }

    /// Lets the waiting calls reach their wait, then checks none of them ended or asked on a card of its own.
    async fn settle_waiters(s: &Server, calls: &[&JoinHandle<Option<String>>]) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(calls.iter().all(|c| !c.is_finished()), "calls that share the card keep waiting for it");
        assert_eq!(s.collab_approvals.pending_cards(CHAT).len(), 1, "one card for the whole chat");
    }

    /// ppm/479: three calls close together raise one card; one Allow (here pressed on Telegram, which used to turn
    /// into a one-call permission) lets them all run and the whole chat go on without asking.
    #[tokio::test]
    async fn one_allow_from_telegram_lets_every_waiting_call_and_later_calls_run() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        let first = call_ensure(&s);
        let id = card_id(&s).await;
        let card = s.collab_approvals.pending_input(&id).unwrap();
        assert_eq!(card["kind"], "browser");
        assert_eq!(card["grantHours"], 4, "the card says how long one Allow lasts");
        let (second, third) = (call_ensure(&s), call_ensure(&s));
        settle_waiters(&s, &[&first, &second, &third]).await;

        assert!(s.collab_approvals.settle_from_server(&s, &[CHAT], &id, true, false, false, "telegram"));
        for call in [first, second, third] {
            assert_eq!(call.await.unwrap(), None, "allowed");
        }
        assert!(s.web_browser.ai_is_granted(CHAT));
        assert_eq!(s.web_browser.ai_grants().len(), 1);
        assert_eq!(call_ensure(&s).await.unwrap(), None);
        assert_eq!(s.collab_approvals.pending_id_for(CHAT), None, "a granted chat is not asked again");
    }

    /// Nobody is in a turn PPM opened on its own: it is refused with or without a grant, and asks no card.
    #[tokio::test]
    async fn an_unattended_turn_is_refused_even_when_the_chat_holds_a_grant() {
        use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Watch));
        assert_eq!(call_ensure(&s).await.unwrap().as_deref(), Some(UNATTENDED_REFUSAL), "no grant");
        assert_eq!(s.collab_approvals.pending_id_for(CHAT), None, "no card for a turn nobody is in");
        s.web_browser.ai_grant(CHAT);
        assert_eq!(call_ensure(&s).await.unwrap().as_deref(), Some(UNATTENDED_REFUSAL), "with a grant");
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Ws));
        assert_eq!(call_ensure(&s).await.unwrap(), None, "the user's own turn runs on the grant");
    }

    /// ppm/541: with the switch on a chat that holds no grant is let in with no card, and no grant is made, so the
    /// switch going off puts every chat back to asking at once. Switch off, the same call raises the card.
    #[tokio::test]
    async fn the_switch_replaces_the_card_and_leaves_no_grant_behind() {
        use crate::assistant::full_mode::TurnOrigin;
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Ws));
        for _ in 0..3 {
            assert_eq!(call_ensure_ask_free(&s).await.unwrap(), None, "runs");
        }
        assert_eq!(s.collab_approvals.pending_id_for(CHAT), None, "no card");
        assert!(!s.web_browser.ai_is_granted(CHAT) && s.web_browser.ai_grants().is_empty(), "no grant either");

        let asks = call_ensure(&s);
        let id = card_id(&s).await;
        assert!(s.collab_approvals.settle_test(&id, "deny"));
        assert!(asks.await.unwrap().is_some_and(|m| m.contains("said no")), "switch off: the card is back");
    }

    /// The switch reaches turns a person started (typed in PPM, on Telegram, or another chat's message) and nothing
    /// else: a schedule or group router, an extension, a system note and a call with no turn behind it still ask.
    #[tokio::test]
    async fn a_turn_nobody_started_keeps_the_card_with_the_switch_on() {
        use crate::assistant::full_mode::TurnOrigin::{Extension, Internal, PpmUi, Session, Telegram, Ws};
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        for origin in [Ws, Telegram, Session] {
            s.chats.set_test_origin("proj", CHAT, Some(origin));
            assert_eq!(call_ensure_ask_free(&s).await.unwrap(), None, "{origin:?} runs");
            assert_eq!(s.collab_approvals.pending_id_for(CHAT), None, "{origin:?}: no card");
        }
        for origin in [None, Some(Internal), Some(PpmUi), Some(Extension)] {
            s.chats.set_test_origin("proj", CHAT, origin);
            let call = call_ensure_ask_free(&s);
            let id = card_id(&s).await;
            assert!(s.collab_approvals.settle_test(&id, "deny"), "{origin:?}");
            assert!(call.await.unwrap().is_some_and(|m| m.contains("said no")), "{origin:?} still asks");
        }
    }

    #[test]
    fn the_log_shows_a_page_without_its_login_query_or_control_characters() {
        assert_eq!(page_for_log("https://user:secret@example.com/a/b?token=x#frag"), "https://example.com/a/b");
        assert_eq!(page_for_log("example.com/path?q=1"), "example.com/path");
        assert_eq!(page_for_log("https://example.com/a\nb"), "https://example.com/ab");
        assert_eq!(page_for_log("http://a@b@host/x"), "http://host/x");
        assert_eq!(page_for_log(&format!("https://e.com/{}", "x".repeat(500))).chars().count(), 200);
    }

    /// ppm/541: the switch does not reach a turn nobody is in; that stays a refusal and never a card.
    #[tokio::test]
    async fn an_unattended_turn_is_refused_with_the_switch_on() {
        use crate::assistant::full_mode::{TurnOrigin, UNATTENDED_REFUSAL};
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Watch));
        assert_eq!(call_ensure_ask_free(&s).await.unwrap().as_deref(), Some(UNATTENDED_REFUSAL));
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Unattended));
        assert_eq!(call_ensure_ask_free(&s).await.unwrap().as_deref(), Some(UNATTENDED_REFUSAL));
        assert_eq!(s.collab_approvals.pending_id_for(CHAT), None);
        s.chats.set_test_origin("proj", CHAT, Some(TurnOrigin::Ws));
        assert_eq!(call_ensure_ask_free(&s).await.unwrap(), None, "the user's own turn runs");
    }

    /// The same one Allow when it is pressed from an Assistant card or in the chat's own card.
    #[tokio::test]
    async fn an_assistant_card_press_and_a_press_in_the_chat_both_grant_the_chat() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        let call = call_ensure(&s);
        let id = card_id(&s).await;
        assert!(s.collab_approvals.settle_from_server(&s, &[CHAT], &id, true, false, true, "assistant_card"));
        assert_eq!(call.await.unwrap(), None);
        assert!(s.web_browser.ai_is_granted(CHAT));

        assert!(s.web_browser.ai_revoke(CHAT));
        let call = call_ensure(&s);
        let id = card_id(&s).await;
        assert!(s.collab_approvals.settle_test(&id, "allow_once"));
        assert_eq!(call.await.unwrap(), None);
        assert!(s.web_browser.ai_is_granted(CHAT));
    }

    #[tokio::test]
    async fn a_deny_refuses_every_waiting_call_and_grants_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        let first = call_ensure(&s);
        let id = card_id(&s).await;
        let (second, third) = (call_ensure(&s), call_ensure(&s));
        settle_waiters(&s, &[&first, &second, &third]).await;
        assert!(s.collab_approvals.settle_from_server(&s, &[CHAT], &id, false, false, false, "telegram"));
        for call in [first, second, third] {
            assert!(call.await.unwrap().is_some_and(|m| m.contains("said no")));
        }
        assert!(!s.web_browser.ai_is_granted(CHAT));
        // Asking again after a refusal is a new card.
        let again = call_ensure(&s);
        let id = card_id(&s).await;
        assert!(s.collab_approvals.settle_test(&id, "deny"));
        assert!(again.await.unwrap().is_some());
    }

    /// Settings → Web Browser still blocks: switched off while the card waits, an Allow grants nothing.
    #[tokio::test]
    async fn the_browser_switched_off_while_a_card_waits_refuses_everyone_and_grants_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        browser_setting(&s, true).await;
        let first = call_ensure(&s);
        let id = card_id(&s).await;
        let second = call_ensure(&s);
        settle_waiters(&s, &[&first, &second]).await;
        browser_setting(&s, false).await;
        assert!(s.collab_approvals.settle_test(&id, "allow_once"));
        for call in [first, second] {
            assert!(call.await.unwrap().is_some_and(|m| m.contains("turned off")));
        }
        assert!(!s.web_browser.ai_is_granted(CHAT));
    }

    /// Another chat has its own card and its own grant; revoking one chat leaves the other.
    #[tokio::test]
    async fn grants_are_per_chat_and_revocable() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _chat) = server_with_chat(&dir);
        s.web_browser.ai_grant("chat-2");
        s.web_browser.ai_grant(CHAT);
        assert_eq!(s.web_browser.ai_grants().len(), 2);
        assert!(s.web_browser.ai_revoke(CHAT));
        assert!(!s.web_browser.ai_revoke(CHAT), "nothing left to revoke");
        assert!(s.web_browser.ai_is_granted("chat-2") && !s.web_browser.ai_is_granted(CHAT));
        assert_eq!(s.web_browser.ai_revoke_all(), 1);
        assert!(s.web_browser.ai_grants().is_empty());
    }
}
