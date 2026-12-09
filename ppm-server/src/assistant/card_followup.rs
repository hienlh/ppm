//! The manager's answer to a reply the user gave on a card, put under the card and handed to the Telegram bridge (TS
//! `card-reply-followup.ts`). A reply is a question as often as an instruction, and its answer used to stay inside the manager
//! chat, which a user on their phone never opens. The turn the reply opened is followed (`card_followup_tracker`) and, when it
//! ends, its final text is kept on the card and handed to the sink — the bridge answers in the chat the reply came from,
//! under the card's message.
//!
//! A turn that opened a card answered with it: the card is kept as the answer (`newCards`) and the turn's text is dropped,
//! since it says what the card says. The text kept on the card is cut to `CARD_FOLLOWUP_MAX_CHARS`; what goes to Telegram is
//! further redacted and subject to the project's detail level there, exactly as the card was.
use super::{
    card_followup_tracker::*,
    card_store,
    telegram::ports::{self, Lifecycle, Outcome},
};
use crate::Server;
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

/// Characters kept of the user's reply under a card it answered (`CardFollowUp.reply`, TS `plain-text-preview.ts`).
const CARD_REPLY_PREVIEW_CHARS: usize = 160;
const WORD_BOUNDARY_SLACK: usize = 24;
const PREVIEW_INPUT_FACTOR: usize = 16;

fn strip_emphasis(input: &str, marker: char) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == marker {
            let prev_ok = i == 0 || (!chars[i - 1].is_alphanumeric() && chars[i - 1] != marker);
            let next_ok = i + 1 < chars.len() && !chars[i + 1].is_whitespace() && chars[i + 1] != marker;
            if prev_ok && next_ok {
                if let Some(rel) = chars[i + 1..].iter().position(|&ch| ch == marker) {
                    let j = i + 1 + rel;
                    let inner_end_ok = j > i + 1 && !chars[j - 1].is_whitespace();
                    let after_ok = j + 1 >= chars.len() || !chars[j + 1].is_alphanumeric();
                    if inner_end_ok && after_ok {
                        for &ch in &chars[i + 1..j] {
                            out.push(ch);
                        }
                        i = j + 1;
                        continue;
                    }
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Markdown as one line of plain text: no markup, no line breaks, whitespace collapsed (TS `markdownToPlainText`).
fn markdown_to_plain_text(markdown: &str) -> String {
    struct Rules {
        escaped: Regex,
        fence: Regex,
        hr: Regex,
        table_rule: Regex,
        inline_code: Regex,
        heading: Regex,
        quote: Regex,
        list_mark: Regex,
        image: Regex,
        link: Regex,
        ref_link: Regex,
        autolink: Regex,
        html_tag: Regex,
        strong_star: Regex,
        strong_under: Regex,
        strike: Regex,
        pipe: Regex,
        pipe_edge: Regex,
        held: Regex,
        ws: Regex,
    }
    static RULES: LazyLock<Rules> = LazyLock::new(|| Rules {
        escaped: Regex::new(r"\\([\\`*_{}\[\]()#+\-.!>|~])").unwrap(),
        fence: Regex::new(r"(?m)^[ \t]{0,3}(?:```|~~~).*$").unwrap(),
        hr: Regex::new(r"(?m)^[ \t]{0,3}(?:[-*_][ \t]*){3,}$").unwrap(),
        table_rule: Regex::new(r"(?m)^[ \t]*\|?[ \t]*:?-{2,}:?[ \t]*(?:\|[ \t]*:?-{2,}:?[ \t]*)*\|?[ \t]*$").unwrap(),
        inline_code: Regex::new(r"`+([^`\n]+)`+").unwrap(),
        heading: Regex::new(r"(?m)^[ \t]{0,3}#{1,6}[ \t]+").unwrap(),
        quote: Regex::new(r"(?m)^[ \t]{0,3}(?:>[ \t]?)+").unwrap(),
        list_mark: Regex::new(r"(?m)^[ \t]*(?:[-*+]|\d{1,9}[.)])[ \t]+(?:\[[ xX]\][ \t]+)?").unwrap(),
        image: Regex::new(r"!\[([^\]]*)\]\([^)]*\)").unwrap(),
        link: Regex::new(r"\[([^\]]+)\]\([^)]*\)").unwrap(),
        ref_link: Regex::new(r"\[([^\]]+)\]\[[^\]]*\]").unwrap(),
        autolink: Regex::new(r"<((?:https?|mailto):[^>\s]+)>").unwrap(),
        html_tag: Regex::new(r"</?[a-zA-Z][^>]*>").unwrap(),
        strong_star: Regex::new(r"\*\*(\S(?:[\s\S]*?\S)?)\*\*").unwrap(),
        strong_under: Regex::new(r"__(\S(?:[\s\S]*?\S)?)__").unwrap(),
        strike: Regex::new(r"~~(\S(?:[\s\S]*?\S)?)~~").unwrap(),
        pipe: Regex::new(r"[ \t]*\|[ \t]*").unwrap(),
        pipe_edge: Regex::new(r"(?m)^ · | · $").unwrap(),
        held: Regex::new("\u{0000}(\\d+)\u{0001}").unwrap(),
        ws: Regex::new(r"\s+").unwrap(),
    });
    let r = &*RULES;
    let mut held: Vec<String> = Vec::new();
    let nfc = ComposingNormalizerBorrowed::new_nfc().normalize(markdown);
    let mut t = nfc
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace(['\u{0000}', '\u{0001}'], "");
    t = r
        .escaped
        .replace_all(&t, |caps: &regex::Captures<'_>| {
            let idx = held.len();
            held.push(caps[1].to_owned());
            format!("\u{0000}{idx}\u{0001}")
        })
        .into_owned();
    t = r.fence.replace_all(&t, "").into_owned();
    t = r.hr.replace_all(&t, "").into_owned();
    t = r.table_rule.replace_all(&t, "").into_owned();
    t = r
        .inline_code
        .replace_all(&t, |caps: &regex::Captures<'_>| {
            let idx = held.len();
            held.push(caps[1].to_owned());
            format!("\u{0000}{idx}\u{0001}")
        })
        .into_owned();
    t = r.heading.replace_all(&t, "").into_owned();
    t = r.quote.replace_all(&t, "").into_owned();
    t = r.list_mark.replace_all(&t, "").into_owned();
    t = r.image.replace_all(&t, "$1").into_owned();
    t = r.link.replace_all(&t, "$1").into_owned();
    t = r.ref_link.replace_all(&t, "$1").into_owned();
    t = r.autolink.replace_all(&t, "$1").into_owned();
    t = r.html_tag.replace_all(&t, " ").into_owned();
    t = r.strong_star.replace_all(&t, "$1").into_owned();
    t = r.strong_under.replace_all(&t, "$1").into_owned();
    t = r.strike.replace_all(&t, "$1").into_owned();
    t = strip_emphasis(&t, '*');
    t = strip_emphasis(&t, '_');
    t = r.pipe.replace_all(&t, " · ").into_owned();
    t = r.pipe_edge.replace_all(&t, "").into_owned();
    t = r
        .held
        .replace_all(&t, |caps: &regex::Captures<'_>| {
            caps[1]
                .parse::<usize>()
                .ok()
                .and_then(|i| held.get(i))
                .cloned()
                .unwrap_or_default()
        })
        .into_owned();
    r.ws.replace_all(&t, " ").trim().to_owned()
}

/// First `max` code points of `text`, cut near a word boundary with "…" (TS `cutPreview`).
fn cut_preview(text: &str, max: usize) -> String {
    static COMBINING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{M}$").unwrap());
    static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\p{P}]$").unwrap());
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub(1).max(1);
    let mut buf = [0u8; 4];
    while end > 1 && COMBINING.is_match(chars[end].encode_utf8(&mut buf)) {
        end -= 1;
    }
    if !BOUNDARY.is_match(chars[end].encode_utf8(&mut buf)) {
        if let Some(space) = chars[..=end].iter().rposition(|&c| c == ' ') {
            if space > 0 && end - space <= WORD_BOUNDARY_SLACK {
                end = space;
            }
        }
    }
    let head: String = chars[..end].iter().collect();
    let trimmed = head
        .trim_end()
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '…' | '·' | '-'));
    format!("{trimmed}…")
}

/// Markdown as a preview line of at most `max` characters; empty when there is no text in it (TS `markdownPreview`).
fn markdown_preview(markdown: &str, max: usize) -> String {
    if markdown.is_empty() {
        return String::new();
    }
    let limit = max.saturating_mul(PREVIEW_INPUT_FACTOR);
    let mut units = 0usize;
    let mut head = String::new();
    for c in markdown.chars() {
        let len = c.len_utf16();
        if units + len > limit {
            break;
        }
        units += len;
        head.push(c);
    }
    cut_preview(&markdown_to_plain_text(&head), max)
}

/// A finished follow-up, with the card as it is now and what was kept on it.
#[derive(Clone, Debug)]
pub struct CardFollowupDelivery {
    pub result: FollowupResult,
    pub card: Value,
    #[cfg(test)]
    pub stored: Value,
}

/// Where follow-ups go beyond the card in PPM: the Telegram bridge while it runs.
pub trait CardFollowupSink: Send + Sync {
    fn send(&self, delivery: CardFollowupDelivery);
}

pub trait CardDeps: Send + Sync {
    fn get(&self, card_id: &str) -> Option<Value>;
    /// Keeps the follow-up on a card that no longer waits; false when it still waits (or is gone).
    fn set_follow_up(&self, card_id: &str, follow_up: &Value) -> bool;
    fn now(&self) -> i64;
    fn sink(&self) -> Option<Arc<dyn CardFollowupSink>>;
    /// A vault value the manager repeats is replaced before the card keeps it or it is handed on.
    fn scrub(&self, text: &str) -> String {
        text.to_owned()
    }
}

/// Keeps the answer on the card, then hands it on; a sink that panics never reaches the chat.
pub fn deliver_card_followup(deps: &dyn CardDeps, input: FollowupResult) {
    // The user's words go no further than the preview kept on the card: nothing on the way out needs
    // them, and they are not scrubbed until they are stored.
    let replied = input.reply.clone();
    let result = FollowupResult { reply: None, ..input };
    let Some(card) = deps.get(&result.card_id) else { return };
    let id = result.card_id.clone();
    if result.stopped {
        // Nothing to keep under the card: partial text is not an answer. A reply typed in PPM has the manager chat a click
        // away; one typed on Telegram is told, since the user waits there.
        log_info!("assistant", "card {id}: the manager's turn was stopped before it answered the user's {} reply", result.origin.channel());
        if result.origin.channel() != "telegram" || card["status"] == "open" {
            return;
        }
        #[cfg(test)]
        let stored = json!({"text": "", "truncated": false, "at": deps.now()});
        hand_on(
            deps,
            CardFollowupDelivery {
                result,
                card,
                #[cfg(test)]
                stored,
            },
        );
        return;
    }
    // The manager's answer is the AI's own text: scrubbed before the card keeps it and before the cut, so the cut cannot
    // halve a value. The new cards' titles are the AI's text too.
    let text = deps.scrub(&result.text);
    let new_cards: Vec<NewCard> = result.new_cards.iter().map(|c| NewCard { id: c.id.clone(), title: deps.scrub(&c.title) }).collect();
    // A new card is the answer: the turn's text only says again what the card says, so only the card is named under this
    // one (and the bridge sends the card itself under the user's message).
    let answered_with_card = !new_cards.is_empty();
    let (kept, truncated) = if answered_with_card { (String::new(), false) } else { cut_followup_text(&text, CARD_FOLLOWUP_MAX_CHARS, result.overflow) };
    // The start of the user's own reply, shown with the answer on a folded card. PPM writes it into
    // `ppm.db`, so it is scrubbed like the answer, and whole before it is cut.
    let reply_preview = replied
        .as_deref()
        .map(|r| markdown_preview(&deps.scrub(r), CARD_REPLY_PREVIEW_CHARS))
        .filter(|s| !s.is_empty());
    let mut stored = json!({"text": kept, "truncated": truncated, "at": deps.now()});
    if answered_with_card {
        stored["newCards"] = Value::Array(new_cards.iter().map(|c| json!({"id": c.id, "title": c.title})).collect());
    }
    if let Some(reply) = reply_preview {
        stored["reply"] = json!(reply);
    }
    if !deps.set_follow_up(&id, &stored) {
        // The card waits again ("your answer did not reach the manager chat; send it again"): an answer on the phone would
        // contradict it, and the user would send the same words twice.
        log_info!("assistant", "card {id}: the manager's answer is not sent (the card waits again)");
        return;
    }
    if answered_with_card {
        let ids: Vec<&str> = new_cards.iter().map(|c| c.id.as_str()).collect();
        log_info!("assistant", "card {id}: the manager answered the user's {} reply with {} new card(s) ({}); its text is not passed on", result.origin.channel(), new_cards.len(), ids.join(", "));
    } else {
        log_info!("assistant", "card {id}: the manager answered the user's {} reply ({} chars{})", result.origin.channel(), text.chars().count(), if truncated { ", cut" } else { "" });
    }
    let card = deps.get(&id).unwrap_or(card);
    hand_on(
        deps,
        CardFollowupDelivery {
            result: FollowupResult { text, new_cards, ..result },
            card,
            #[cfg(test)]
            stored,
        },
    );
}

fn hand_on(deps: &dyn CardDeps, delivery: CardFollowupDelivery) {
    let Some(sink) = deps.sink() else { return };
    let id = delivery.card["id"].as_str().unwrap_or_default().to_owned();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.send(delivery))).is_err() {
        log_warn!("assistant", "card {id}: the manager's answer could not be handed on");
    }
}

static SINK: Mutex<Option<Arc<dyn CardFollowupSink>>> = Mutex::new(None);

/// The bridge started: follow-ups also go to Telegram.
pub fn attach_sink(sink: Arc<dyn CardFollowupSink>) {
    *SINK.lock().unwrap() = Some(sink);
}

/// The bridge stopped. With `Some`, only that sink is dropped, so a newer bridge's stays.
pub fn detach_sink(sink: Option<&Arc<dyn CardFollowupSink>>) {
    let mut slot = SINK.lock().unwrap();
    if sink.is_none_or(|s| slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, s))) {
        *slot = None;
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The card store on this server's database; a follow-up tells every PPM screen but not the card listeners.
struct LiveCards(Server);

impl CardDeps for LiveCards {
    fn get(&self, id: &str) -> Option<Value> {
        let db = crate::storage::open_known(&self.0.home, Some(self.0.db_id)).ok()?;
        card_store::read(&db, id).ok().flatten()
    }

    fn set_follow_up(&self, id: &str, follow_up: &Value) -> bool {
        let Ok(db) = crate::storage::open_known(&self.0.home, Some(self.0.db_id)) else { return false };
        if !card_store::set_follow_up(&db, id, follow_up, now_ms()).unwrap_or(false) {
            return false;
        }
        if let (Some(card), Ok(handle)) = (card_store::read(&db, id).ok().flatten(), tokio::runtime::Handle::try_current()) {
            let s = self.0.clone();
            handle.spawn(async move { card_store::announce_screens(&s, &card, false).await });
        }
        true
    }

    fn now(&self) -> i64 {
        now_ms()
    }

    fn sink(&self) -> Option<Arc<dyn CardFollowupSink>> {
        SINK.lock().unwrap().clone()
    }

    fn scrub(&self, text: &str) -> String {
        self.0.vault.scrubber.scrub(text, None)
    }
}

/// What the tracker asks of this server: chat state from the chat engine, the clock, timers on the runtime.
struct LiveTracker(Server);

impl Deps for LiveTracker {
    fn canonical(&self, session_id: &str) -> String {
        // This server never renames a session; a provider that does reports it as `Migrated`.
        session_id.to_owned()
    }

    fn is_idle(&self, session_id: &str) -> bool {
        !ports::get().and_then(|p| p.control.live_state(session_id)).is_some_and(|l| l.running)
    }

    fn turn_id(&self, session_id: &str) -> Option<String> {
        ports::get()?.control.live_state(session_id)?.turn_id
    }

    fn now(&self) -> i64 {
        now_ms()
    }

    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return Box::new(|| {}) };
        let task = handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms.max(0) as u64)).await;
            f();
        });
        Box::new(move || task.abort())
    }

    fn deliver(&self, result: FollowupResult) {
        deliver_card_followup(&LiveCards(self.0.clone()), result);
    }
}

static TRACKER: OnceLock<FollowupTracker> = OnceLock::new();
static LISTENERS: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

/// The process-wide tracker the card routes register a reply with; `None` until `start` ran.
pub fn tracker() -> Option<FollowupTracker> {
    TRACKER.get().cloned()
}

/// How a turn ended, for the follow-up. A Stop is not always reported as `stopped`: on the first turn of a fresh Claude
/// subprocess the provider ends an aborted turn with a normal `done`, so `turn_ended` says `done` with `cancelled_by` set.
/// Whoever asked, a turn cut short has no answer.
pub fn followup_outcome(outcome: &Outcome, cancelled_by: &Option<String>) -> Outcome {
    if cancelled_by.as_deref().is_some_and(|c| !c.is_empty()) {
        Outcome::Stopped
    } else {
        outcome.clone()
    }
}

/// Starts listening to the chat lifecycle and to new cards; the main process calls it once at startup, whether or not
/// Telegram is on (a reply typed in PPM is followed too). Calling it again replaces the listeners.
pub fn start(s: Server) {
    let tracker = TRACKER.get_or_init(|| FollowupTracker::new(Arc::new(LiveTracker(s.clone())), Config::default())).clone();
    stop();
    let mut listeners = LISTENERS.lock().unwrap();
    if let Some(p) = ports::get() {
        let (tracker, mut rx) = (tracker.clone(), p.lifecycle.subscribe());
        listeners.push(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(Lifecycle::Stream { session_id, event }) => tracker.on_stream(&session_id, &event),
                    Ok(Lifecycle::TurnEnded { session_id, outcome, final_text, error, cancelled_by, turn_still_running, stop, .. }) => {
                        // The manager signals first, as the reference starts them before the follow-ups: the reply this
                        // turn answers is still known to `answering`.
                        super::manager_signals::turn_ended(&session_id, &super::manager_signals::TurnEnd {
                            outcome: &outcome, final_text: final_text.as_deref(), error: error.as_deref(), cancelled_by: cancelled_by.as_deref(), stop: stop.as_ref(),
                        });
                        tracker.on_turn_ended(&session_id, TurnEnd { outcome: Some(followup_outcome(&outcome, &cancelled_by)), turn_still_running, error });
                    }
                    Ok(Lifecycle::Migrated { old_session_id, new_session_id }) => tracker.on_migrated(&old_session_id, &new_session_id),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
    }
    let mut cards = card_store::changes().subscribe();
    listeners.push(tokio::spawn(async move {
        loop {
            match cards.recv().await {
                Ok(change) if change.change == "created" => tracker.on_card_created(&CardCandidate::from_card(&change.card)),
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }));
}

/// `start`, unless it already runs: the Telegram bridge calls this when it starts, so a build whose main process never calls
/// `start` still follows replies while the bridge is on.
pub fn ensure_started(s: Server) {
    if LISTENERS.lock().unwrap().iter().all(|h| h.is_finished()) {
        start(s);
    }
}

/// Stops listening and forgets every reply still followed.
pub fn stop() {
    for handle in LISTENERS.lock().unwrap().drain(..) {
        handle.abort();
    }
    if let Some(t) = TRACKER.get() {
        t.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Sink(Mutex<Vec<CardFollowupDelivery>>, bool);
    impl CardFollowupSink for Sink {
        fn send(&self, d: CardFollowupDelivery) {
            if self.1 {
                panic!("a sink that throws");
            }
            self.0.lock().unwrap().push(d);
        }
    }

    struct Fake {
        cards: Mutex<HashMap<String, Value>>,
        sink: Option<Arc<Sink>>,
    }

    impl Fake {
        fn with(status: &str, sink: Option<Arc<Sink>>) -> Fake {
            let card = json!({"id": "c1", "status": status, "kind": "needs_decision", "title": "T"});
            Fake { cards: Mutex::new(HashMap::from([("c1".to_owned(), card)])), sink }
        }
    }

    impl CardDeps for Fake {
        fn get(&self, id: &str) -> Option<Value> {
            self.cards.lock().unwrap().get(id).cloned()
        }
        fn set_follow_up(&self, id: &str, f: &Value) -> bool {
            let mut cards = self.cards.lock().unwrap();
            let card = cards.get_mut(id).unwrap();
            if card["status"] == "open" {
                return false;
            }
            card["followUp"] = f.clone();
            true
        }
        fn now(&self) -> i64 {
            5_000
        }
        fn sink(&self) -> Option<Arc<dyn CardFollowupSink>> {
            self.sink.clone().map(|s| s as Arc<dyn CardFollowupSink>)
        }
        fn scrub(&self, text: &str) -> String {
            text.replace("VAULT-VALUE", "[hidden]")
        }
    }

    fn result(text: &str) -> FollowupResult {
        FollowupResult {
            card_id: "c1".into(),
            origin: Origin::Telegram { chat_id: "42".into(), reply_to: Some(7), message_id: Some(9) },
            session_id: "S".into(),
            text: text.into(),
            stopped: false,
            error: None,
            overflow: false,
            new_cards: Vec::new(),
            replied_at: 1,
            reply: Some("the user's words".into()),
        }
    }

    fn sink() -> Arc<Sink> {
        Arc::new(Sink(Mutex::new(Vec::new()), false))
    }

    #[test]
    fn an_answer_is_kept_on_the_card_and_handed_to_the_sink_without_the_users_words() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        deliver_card_followup(&fake, result("Yes, go ahead."));
        let card = fake.get("c1").unwrap();
        assert_eq!(
            card["followUp"],
            json!({"text": "Yes, go ahead.", "truncated": false, "at": 5000, "reply": "the user's words"})
        );
        let sent = sink.0.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].result.text, "Yes, go ahead.");
        assert_eq!(sent[0].result.reply, None, "the words go no further than the card");
        assert_eq!(sent[0].card["followUp"]["text"], "Yes, go ahead.", "the card as it is now");
        assert_eq!(sent[0].card["followUp"]["reply"], "the user's words");
    }

    #[test]
    fn a_vault_value_is_replaced_before_the_card_keeps_it_and_before_the_cut() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        let mut r = result("token VAULT-VALUE");
        r.reply = Some(format!("{} VAULT-VALUE tail", "a ".repeat(76)));
        deliver_card_followup(&fake, r);
        assert_eq!(fake.get("c1").unwrap()["followUp"]["text"], "token [hidden]");
        let stored_reply = fake.get("c1").unwrap()["followUp"]["reply"].as_str().unwrap().to_owned();
        assert!(!stored_reply.contains("VAULT"), "secret leaked into reply preview: {stored_reply}");
        assert!(stored_reply.chars().count() <= CARD_REPLY_PREVIEW_CHARS);
        assert_eq!(sink.0.lock().unwrap()[0].result.text, "token [hidden]");
        assert_eq!(sink.0.lock().unwrap()[0].result.reply, None);
    }

    #[test]
    fn markdown_preview_strips_formatting_and_omits_empty_reply() {
        assert_eq!(
            markdown_preview("## Ship **now**\n- Check `snake_case_name` and 2*3*4\n- See [docs](https://example.com) and _notes_\n```js\nconst x = 1;\n```", 160),
            "Ship now Check snake_case_name and 2*3*4 See docs and notes const x = 1;"
        );
        assert_eq!(markdown_preview("```txt\n```\n---", 160), "");
        let long = "alpha beta gamma ".repeat(15);
        let cut = markdown_preview(&long, 40);
        assert!(cut.ends_with('…'));
        assert!(cut.chars().count() <= 40);

        let fake = Fake::with("answered", None);
        let mut r = result("Done.");
        r.reply = Some("   \n---\n".into());
        deliver_card_followup(&fake, r);
        assert!(fake.get("c1").unwrap()["followUp"].get("reply").is_none());
    }

    #[test]
    fn an_answer_over_the_cap_is_cut_and_marked() {
        let fake = Fake::with("answered", None);
        deliver_card_followup(&fake, result(&"word ".repeat(400)));
        let stored = &fake.get("c1").unwrap()["followUp"];
        assert_eq!(stored["truncated"], true);
        assert!(stored["text"].as_str().unwrap().chars().count() <= CARD_FOLLOWUP_MAX_CHARS);
    }

    #[test]
    fn a_new_card_is_the_answer_and_the_text_is_not_kept() {
        let sink = sink();
        let fake = Fake::with("answered", Some(sink.clone()));
        let mut r = result("Card sent: see it.");
        r.new_cards = vec![NewCard { id: "n1".into(), title: "Decide VAULT-VALUE".into() }];
        deliver_card_followup(&fake, r);
        assert_eq!(
            fake.get("c1").unwrap()["followUp"],
            json!({"text": "", "truncated": false, "at": 5000, "newCards": [{"id": "n1", "title": "Decide [hidden]"}], "reply": "the user's words"})
        );
        let sent = sink.0.lock().unwrap();
        assert_eq!(sent[0].result.new_cards[0].title, "Decide [hidden]");
        assert_eq!(sent[0].result.text, "Card sent: see it.", "the sink still sees the turn's text; it decides what to say");
    }

    #[test]
    fn a_card_that_waits_again_sends_nothing() {
        let sink = sink();
        let fake = Fake::with("open", Some(sink.clone()));
        deliver_card_followup(&fake, result("Answer."));
        assert!(sink.0.lock().unwrap().is_empty());
        assert!(fake.get("c1").unwrap().get("followUp").is_none());
    }

    #[test]
    fn a_stopped_turn_is_told_only_to_a_telegram_reply_and_never_kept() {
        let stopped = |origin: Origin| FollowupResult { stopped: true, text: String::new(), origin, ..result("") };
        let sink_t = sink();
        let fake = Fake::with("answered", Some(sink_t.clone()));
        deliver_card_followup(&fake, stopped(Origin::Telegram { chat_id: "42".into(), reply_to: None, message_id: None }));
        assert_eq!(sink_t.0.lock().unwrap().len(), 1);
        assert_eq!(sink_t.0.lock().unwrap()[0].stored, json!({"text": "", "truncated": false, "at": 5000}));
        assert!(fake.get("c1").unwrap().get("followUp").is_none(), "partial text is not an answer");

        let sink_p = sink();
        deliver_card_followup(&Fake::with("answered", Some(sink_p.clone())), stopped(Origin::Ppm));
        assert!(sink_p.0.lock().unwrap().is_empty(), "a PPM reply has the chat at hand");

        let sink_o = sink();
        deliver_card_followup(&Fake::with("open", Some(sink_o.clone())), stopped(Origin::Telegram { chat_id: "42".into(), reply_to: None, message_id: None }));
        assert!(sink_o.0.lock().unwrap().is_empty(), "a card that waits again says nothing");
    }

    #[test]
    fn a_gone_card_or_a_missing_or_throwing_sink_never_reaches_the_chat() {
        let fake = Fake::with("answered", None);
        deliver_card_followup(&fake, FollowupResult { card_id: "nope".into(), ..result("x") });
        deliver_card_followup(&fake, result("kept with no sink"));
        assert_eq!(fake.get("c1").unwrap()["followUp"]["text"], "kept with no sink");
        let thrower = Arc::new(Sink(Mutex::new(Vec::new()), true));
        deliver_card_followup(&Fake::with("answered", Some(thrower)), result("x"));
    }

    #[test]
    fn the_stored_follow_up_comes_back_on_the_card_and_an_open_card_takes_none() {
        let db = card_store::memory_db();
        for (id, status, answer) in [("open1", "open", None), ("done1", "dismissed", None), ("ans1", "answered", Some(r#"{"by":"ppm","channel":"ppm","at":1}"#))] {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,title,body,status,answer_json,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, "done", "T", "B", status, answer, "sent", "none", 1, 1],
            )
            .unwrap();
        }
        let follow = json!({"text": "Yes.", "truncated": false, "at": 9});
        assert!(!card_store::set_follow_up(&db, "open1", &follow, 10).unwrap());
        assert!(!card_store::set_follow_up(&db, "missing", &follow, 10).unwrap());
        assert!(card_store::set_follow_up(&db, "done1", &follow, 10).unwrap());
        assert!(card_store::set_follow_up(&db, "ans1", &follow, 10).unwrap());
        let done = card_store::read(&db, "done1").unwrap().unwrap();
        assert_eq!(done["followUp"], follow);
        assert_eq!(done["answer"], Value::Null, "no answer is made up for a report that had none");
        assert_eq!(done["updatedAt"], 10);
        let answered = card_store::read(&db, "ans1").unwrap().unwrap();
        assert_eq!(answered["followUp"], follow);
        assert_eq!(answered["answer"]["by"], "ppm", "the answer is kept beside it");
    }

    #[test]
    fn a_stop_with_a_canceller_is_a_stop_whatever_the_provider_called_it() {
        assert_eq!(followup_outcome(&Outcome::Done, &Some("ws".into())), Outcome::Stopped);
        assert_eq!(followup_outcome(&Outcome::Done, &None), Outcome::Done);
        assert_eq!(followup_outcome(&Outcome::Failed, &None), Outcome::Failed);
    }
}
