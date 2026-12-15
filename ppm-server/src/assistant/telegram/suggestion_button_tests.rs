//! `tests/integration/assistant-telegram-suggestion-button.test.ts`: the button under the Assistant's answer, its
//! press, and the parts that need no state.
use super::{
    backend::Bound,
    buttons::{Codes, Take},
    client::fake::{unthrottled, Fake},
    inbound::{
        tests::{rig, PORTS_LOCK},
        Action,
    },
    send_queue::{Options, SendQueue},
    suggestion_button::{Deps, NextSource, Source, SuggestionButtons, TEST_NEXT_SOURCE, TEST_SOURCE},
    suggestion_parts::*,
};
use crate::next_step::service::{News as NextNews, Shown as NextShown};
use crate::next_step::Step;
use crate::suggestions::service::{News, Shown};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::broadcast;

struct FakeSource {
    tx: broadcast::Sender<News>,
    current: Mutex<HashMap<String, Shown>>,
    fed: Mutex<Vec<(String, bool)>>,
}

impl FakeSource {
    fn new() -> Arc<Self> {
        Arc::new(Self { tx: broadcast::channel(16).0, current: Mutex::default(), fed: Mutex::default() })
    }
    fn show(&self, s: &Shown) {
        self.current.lock().unwrap().insert(s.session_id.clone(), s.clone());
        let _ = self.tx.send(News::Suggested(s.clone()));
    }
    fn clear(&self, s: &Shown) {
        self.current.lock().unwrap().remove(&s.session_id);
        let _ = self.tx.send(News::Cleared { session_id: s.session_id.clone(), id: s.id.clone() });
    }
}

impl Source for FakeSource {
    fn subscribe(&self) -> broadcast::Receiver<News> {
        self.tx.subscribe()
    }
    fn current(&self, session_id: &str) -> Option<Shown> {
        self.current.lock().unwrap().get(session_id).cloned()
    }
    fn feedback(&self, id: &str, used: bool) {
        self.fed.lock().unwrap().push((id.into(), used));
    }
}

struct FakeNextSource {
    tx: broadcast::Sender<NextNews>,
    current: Mutex<HashMap<String, NextShown>>,
}

impl FakeNextSource {
    fn new() -> Arc<Self> {
        Arc::new(Self { tx: broadcast::channel(16).0, current: Mutex::default() })
    }
    fn show(&self, b: &NextShown) {
        self.current.lock().unwrap().insert(b.session_id.clone(), b.clone());
        let _ = self.tx.send(NextNews::Shown(b.clone()));
    }
    fn clear(&self, b: &NextShown) {
        self.current.lock().unwrap().remove(&b.session_id);
        let _ = self.tx.send(NextNews::Cleared { session_id: b.session_id.clone(), id: b.id.clone() });
    }
}

impl NextSource for FakeNextSource {
    fn subscribe(&self) -> broadcast::Receiver<NextNews> {
        self.tx.subscribe()
    }
    fn current(&self, session_id: &str) -> Option<NextShown> {
        self.current.lock().unwrap().get(session_id).cloned()
    }
}

fn next_box(id: &str, turn: &str) -> NextShown {
    NextShown {
        id: id.into(),
        session_id: "s1".into(),
        turn_id: Some(turn.into()),
        step: Step { recap: "Fixed.".into(), ask: Some("Commit it?".into()), replies: vec!["Commit".into(), "Not yet".into()] },
        source: "tool",
    }
}

fn shown(id: &str, turn: &str, text: &str) -> Shown {
    Shown { id: id.into(), session_id: "s1".into(), turn_id: Some(turn.into()), text: text.into(), source: "one-shot", used: false }
}

struct Rig {
    fake: Arc<Fake>,
    queue: SendQueue,
    codes: Arc<Codes<Action>>,
    source: Arc<FakeSource>,
    on: Arc<Mutex<bool>>,
    next: Arc<FakeNextSource>,
    buttons: Arc<SuggestionButtons>,
}

fn buttons_rig() -> Rig {
    let fake = Fake::new();
    let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
    let codes = Arc::new(Codes::system_clock());
    let source = FakeSource::new();
    let on = Arc::new(Mutex::new(true));
    let next = FakeNextSource::new();
    let (src, flag, nsrc, nflag) = (source.clone(), on.clone(), next.clone(), on.clone());
    let buttons = SuggestionButtons::new(Deps {
        queue: queue.clone(),
        codes: codes.clone(),
        source: Arc::new(move || Some(src.clone() as Arc<dyn Source>)),
        on: Arc::new(move || *flag.lock().unwrap()),
        turn_id_of: Arc::new(|_| Some("t1".into())),
        next_source: Arc::new(move || Some(nsrc.clone() as Arc<dyn NextSource>)),
        next_on: Arc::new(move |_| *nflag.lock().unwrap()),
    });
    Rig { fake, queue, codes, source, on, next, buttons }
}

impl Rig {
    /// Lets the listener read the news, then the lane send what it queued.
    async fn settle(&self) {
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.queue.when_idle().await;
    }
    fn markups(&self) -> Vec<Value> {
        self.fake.sent("editMessageReplyMarkup")
    }
}

#[test]
fn labels_are_one_line_at_most_40_characters_cut_with_an_ellipsis() {
    assert_eq!(suggestion_label("Ship it"), "Ship it");
    let long = suggestion_label(&"word ".repeat(30));
    assert!(!suggestion_fits_label(&"word ".repeat(30)));
    assert!(suggestion_fits_label(&"x".repeat(SUGGESTION_LABEL_MAX)));
    assert_eq!(long.chars().count(), SUGGESTION_LABEL_MAX);
    assert!(long.ends_with('…'));
    assert_eq!(suggestion_label("two\nlines"), "two lines");
}

#[test]
fn a_button_is_removed_alone_keeping_the_message_s_other_buttons() {
    let rows = json!([[{"text":"Open","callback_data":"a:x"}],[{"text":"Next","callback_data":"a:s"}]]);
    assert_eq!(without_button(Some(&rows), Some("a:s")), Some(json!({"inline_keyboard":[[{"text":"Open","callback_data":"a:x"}]]})));
    assert_eq!(without_button(Some(&json!([[{"text":"Next","callback_data":"a:s"}]])), Some("a:s")), None);
}

#[test]
fn a_press_is_stale_once_the_chat_moved_on() {
    let press = SuggestionPress { session_id: "s1".into(), suggestion_id: "g1".into(), turn_id: Some("t1".into()), text: "x".into() };
    let never = |_: &str, _: &str| false;
    let migrated = |a: &str, b: &str| (a, b) == ("s1-new", "s1");
    let live = |running: bool, turn: &str| Some(super::ports::Live { running, card: false, provider_id: None, turn_id: Some(turn.into()) });
    fn facts<'a>(bound: Option<&'a str>, current: Option<&str>, live: Option<super::ports::Live>, same: &'a dyn Fn(&str, &str) -> bool) -> StaleFacts<'a> {
        StaleFacts { bound_session_id: bound, current_id: current.map(str::to_owned), live, same_session: same }
    }
    assert!(!suggestion_stale(&press, &facts(Some("s1"), Some("g1"), live(false, "t1"), &never)));
    assert!(!suggestion_stale(&press, &facts(Some("s1-new"), Some("g1"), None, &migrated)), "the chat's id moved on, the chat did not");
    assert!(suggestion_stale(&press, &facts(None, Some("g1"), None, &never)), "no session bound");
    assert!(suggestion_stale(&press, &facts(Some("s2"), Some("g1"), None, &never)), "talks to another session");
    assert!(suggestion_stale(&press, &facts(Some("s1"), Some("g1"), live(true, "t1"), &never)), "running");
    assert!(suggestion_stale(&press, &facts(Some("s1"), Some("g1"), live(false, "t2"), &never)), "a newer turn");
    assert!(suggestion_stale(&press, &facts(Some("s1"), Some("g2"), None, &never)), "replaced");
    assert!(suggestion_stale(&press, &facts(Some("s1"), None, None, &never)), "withdrawn, or no service");
}

#[tokio::test]
async fn puts_one_button_with_the_suggestion_on_the_answer_s_last_message() {
    let r = buttons_rig();
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.source.show(&shown("g1", "t1", "Run the tests"));
    r.settle().await;
    assert!(r.markups().is_empty(), "no page yet");
    r.buttons.page_sent("5", "r1", 42);
    r.settle().await;
    let edits = r.markups();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["message_id"], 42);
    let button = &edits[0]["reply_markup"]["inline_keyboard"][0][0];
    assert_eq!(button["text"], "Run the tests");
    let Take::Ok { action: Action::Suggestion(press), .. } = r.codes.peek(button["callback_data"].as_str(), "5") else { panic!("not a suggestion code") };
    assert_eq!(press, SuggestionPress { session_id: "s1".into(), suggestion_id: "g1".into(), turn_id: Some("t1".into()), text: "Run the tests".into() });
    // Withdrawn: the button goes.
    r.source.clear(&shown("g1", "t1", "Run the tests"));
    r.settle().await;
    let edits = r.markups();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[1]["reply_markup"], json!({"inline_keyboard":[]}));
}

#[tokio::test]
async fn a_suggestion_shown_before_the_turn_end_reached_telegram_is_found_there() {
    let r = buttons_rig();
    r.source.current.lock().unwrap().insert("s1".into(), shown("g1", "t1", "Next"));
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.buttons.page_sent("5", "r1", 7);
    r.settle().await;
    assert_eq!(r.markups().len(), 1);
}

#[tokio::test]
async fn never_attaches_a_suggestion_withdrawn_before_the_page_was_sent_or_of_another_turn() {
    let r = buttons_rig();
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.source.show(&shown("g1", "t1", "Early"));
    r.settle().await;
    r.source.clear(&shown("g1", "t1", "Early"));
    r.settle().await;
    r.buttons.page_sent("5", "r1", 42);
    r.settle().await;
    assert!(r.markups().is_empty());
    // Another turn's suggestion waits for its own answer.
    r.source.show(&shown("g2", "t2", "Later"));
    r.settle().await;
    assert!(r.markups().is_empty());
}

#[tokio::test]
async fn no_button_while_switched_off_and_no_entry_for_a_chat_telegram_never_showed() {
    let r = buttons_rig();
    *r.on.lock().unwrap() = false;
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.buttons.page_sent("5", "r1", 42);
    r.source.show(&shown("g1", "t1", "x"));
    r.settle().await;
    assert!(r.markups().is_empty());
    r.buttons.turn_ended("unseen", &[]);
    assert_eq!(r.buttons.sessions_len(), 1, "only s1");
}

#[tokio::test]
async fn a_suggestion_too_long_for_its_button_gets_none() {
    let r = buttons_rig();
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.buttons.page_sent("5", "r1", 42);
    r.source.show(&shown("g1", "t1", &"long ".repeat(20)));
    r.settle().await;
    assert!(r.markups().is_empty());
}

#[tokio::test]
async fn a_renamed_session_keeps_its_answer() {
    let r = buttons_rig();
    r.buttons.turn_ended("old", &[("5".into(), "r1".into())]);
    r.buttons.renamed("old", "s1");
    r.buttons.page_sent("5", "r1", 3);
    r.source.show(&shown("g1", "t1", "x"));
    r.settle().await;
    assert_eq!(r.markups().len(), 1);
}

fn press(code: &str) -> Value {
    json!({"update_id":2,"callback_query":{"id":"q","data":code,"from":{"id":5},"message":{"message_id":9,"chat":{"id":5,"type":"private"},
        "reply_markup":{"inline_keyboard":[[{"text":"x","callback_data":code}]]}}}})
}

#[tokio::test]
async fn a_pressed_suggestion_is_sent_as_the_user_s_message_and_a_stale_one_is_refused() {
    let _g = PORTS_LOCK.lock().await;
    let r = rig();
    let source = FakeSource::new();
    *TEST_SOURCE.lock().unwrap() = Some(source.clone());
    *r.backend.bound.lock().unwrap() = Some(Bound { session_id: "s1".into(), provider_id: "claude".into() });
    let s = shown("g1", "t1", "Run the tests");
    source.current.lock().unwrap().insert("s1".into(), s.clone());
    let mint = |id: &str| {
        r.inbound.mint("5", &format!("suggestion:{id}:5"), Action::Suggestion(SuggestionPress {
            session_id: "s1".into(),
            suggestion_id: id.into(),
            turn_id: None,
            text: "Run the tests".into(),
        }))
    };
    let stale = mint("old");
    r.inbound.dispatch(press(&stale));
    r.settle().await;
    assert!(r.control.sent.lock().unwrap().is_empty(), "nothing sent");
    let current = mint("g1");
    r.inbound.dispatch(press(&current));
    r.settle().await;
    *TEST_SOURCE.lock().unwrap() = None;
    let sent = r.control.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str(), sent[0].2), ("s1", "Run the tests", "telegram"));
    let toasts: Vec<String> = r.fake.sent("answerCallbackQuery").iter().map(|b| b["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(toasts, [SUGGESTION_OUT_OF_DATE, SUGGESTION_SENT]);
    assert!(r.fake.texts().contains(&"↳ Run the tests".to_owned()));
    assert_eq!(*source.fed.lock().unwrap(), [("g1".to_owned(), true)]);
    // Each press took its own button away, leaving the message no buttons.
    let removals = r.fake.sent("editMessageReplyMarkup");
    assert_eq!(removals.len(), 2);
    assert!(removals.iter().all(|b| b["reply_markup"] == json!({"inline_keyboard":[]})));
}

#[tokio::test]
async fn the_next_step_box_s_replies_replace_the_suggestion_on_the_answer_and_go_with_it() {
    let r = buttons_rig();
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.source.show(&shown("g1", "t1", "Run the tests"));
    r.buttons.page_sent("5", "r1", 42);
    r.settle().await;
    assert_eq!(r.markups().len(), 1, "the suggestion first");
    r.next.show(&next_box("b1", "t1"));
    r.settle().await;
    let edits = r.markups();
    assert_eq!(edits.len(), 2, "{edits:?}");
    assert_eq!(edits[1]["message_id"], 42);
    let row = edits[1]["reply_markup"]["inline_keyboard"][0].as_array().unwrap().clone();
    assert_eq!(row.iter().map(|b| b["text"].as_str().unwrap()).collect::<Vec<_>>(), ["Commit", "Not yet"]);
    let Take::Ok { action: Action::NextStep(press), .. } = r.codes.peek(row[0]["callback_data"].as_str(), "5") else { panic!("not a next-step code") };
    assert_eq!(press, SuggestionPress { session_id: "s1".into(), suggestion_id: "b1".into(), turn_id: Some("t1".into()), text: "Commit".into() });
    // The box withdrawn: the suggestion, still offered, comes back.
    r.next.clear(&next_box("b1", "t1"));
    r.settle().await;
    let edits = r.markups();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2]["reply_markup"]["inline_keyboard"][0][0]["text"], "Run the tests");
    // Both gone: no buttons.
    r.source.clear(&shown("g1", "t1", "Run the tests"));
    r.settle().await;
    assert_eq!(r.markups()[3]["reply_markup"], json!({"inline_keyboard":[]}));
}

#[tokio::test]
async fn a_box_shown_before_the_turn_end_reached_telegram_is_found_there_and_another_turn_s_waits() {
    let r = buttons_rig();
    r.next.current.lock().unwrap().insert("s1".into(), next_box("b1", "t1"));
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.buttons.page_sent("5", "r1", 7);
    r.settle().await;
    assert_eq!(r.markups().len(), 1);

    let r = buttons_rig();
    r.buttons.turn_ended("s1", &[("5".into(), "r1".into())]);
    r.buttons.page_sent("5", "r1", 7);
    r.next.show(&next_box("b2", "t2"));
    r.settle().await;
    assert!(r.markups().is_empty());
}

#[tokio::test]
async fn a_pressed_reply_is_sent_as_the_user_s_message_and_a_stale_one_is_refused() {
    let _g = PORTS_LOCK.lock().await;
    let r = rig();
    let next = FakeNextSource::new();
    *TEST_NEXT_SOURCE.lock().unwrap() = Some(next.clone());
    *r.backend.bound.lock().unwrap() = Some(Bound { session_id: "s1".into(), provider_id: "claude".into() });
    next.current.lock().unwrap().insert("s1".into(), next_box("b1", "t1"));
    let mint = |id: &str| {
        r.inbound.mint("5", &format!("suggestion:{id}:5"), Action::NextStep(SuggestionPress {
            session_id: "s1".into(),
            suggestion_id: id.into(),
            turn_id: None,
            text: "Commit".into(),
        }))
    };
    let stale = mint("old");
    r.inbound.dispatch(press(&stale));
    r.settle().await;
    assert!(r.control.sent.lock().unwrap().is_empty(), "nothing sent");
    let current = mint("b1");
    r.inbound.dispatch(press(&current));
    r.settle().await;
    *TEST_NEXT_SOURCE.lock().unwrap() = None;
    let sent = r.control.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str(), sent[0].2), ("s1", "Commit", "telegram"));
    assert!(r.fake.texts().contains(&"↳ Commit".to_owned()));
}
