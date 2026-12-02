//! Telling the owner that reviewers wrote on a shared design (TS `design-share-notifier.ts`):
//! one notification per link that folds every comment and reply written before it went out,
//! and at most one per link per `FLOOR_MS`, with writes inside the floor folded into one
//! summary sent when it ends.
//!
//! Delivery is behind [`Sink`], which is the shape of the TS `broadcast(type, payload, {
//! coalesceKey, onSend })`: the sink calls `on_send` the moment the notification goes out and
//! answers what became of it. Counts are only forgotten then (`on_send`) or when the sink says
//! the notification was switched off or seen, so a notification still waiting out the
//! delay, or replaced by a newer one, keeps its writes for the next one. Production delivery is
//! `notify_dispatch::Dispatch` (the notification dispatcher); [`NoSink`], the default before
//! one is attached and in unit tests, reports every notification as switched off.
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

pub const FLOOR_MS: i64 = 60_000;
const NAMES_SHOWN: usize = 3;
const EXCERPT_MAX: usize = 200;
const TITLE_MAX: usize = 80;
const NAME_MAX: usize = 40;
const NAMES_KEPT: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Payload {
    pub title: String,
    pub body: String,
    /// The reviewer's words, quoted. Never empty here.
    pub detail: Option<String>,
    pub project: String,
    /// In-app link to the design, only for a valid slug and a registered project.
    pub path: Option<String>,
    pub coalesce_key: String,
}

/// What became of one notification (TS `BroadcastOutcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Off,
    Replaced,
    Seen,
}

pub type Delivery = Pin<Box<dyn Future<Output = Outcome> + Send>>;
pub type OnSend = Box<dyn FnOnce() + Send>;

pub trait Sink: Send + Sync {
    /// `on_send` must run once, when the notification actually goes out (never for one that is
    /// switched off, replaced or seen).
    fn send(&self, payload: Payload, on_send: OnSend) -> Delivery;
}

/// The default: no notification service, so the notification is switched off.
pub struct NoSink;
impl Sink for NoSink {
    fn send(&self, _: Payload, _: OnSend) -> Delivery {
        Box::pin(async { Outcome::Off })
    }
}

struct LinkState {
    project_name: String,
    slug: String,
    title: String,
    /// Writes not yet told, and the reviewer name of each (oldest first, capped).
    count: usize,
    names: Vec<String>,
    excerpt: String,
    last_sent: i64,
    floor_timer: bool,
}

pub struct Write<'a> {
    pub link_id: &'a str,
    pub project_name: &'a str,
    pub slug: &'a str,
    pub title: &'a str,
    pub name: &'a str,
    pub body: &'a str,
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct Notifier {
    links: Arc<Mutex<HashMap<String, LinkState>>>,
    sink: Arc<Mutex<Arc<dyn Sink>>>,
    floor_ms: i64,
    clock: Clock,
}
impl Default for Notifier {
    fn default() -> Self {
        Self::new(Arc::new(NoSink), FLOOR_MS, Arc::new(crate::design_share::limits::now_ms))
    }
}

/// Control characters, line breaks and bidi controls become spaces: one line, read as written.
pub fn plain_line(text: &str, max: usize) -> String {
    let unsafe_char = |c: char| {
        c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{61c}')
    };
    let spaced: String = text.chars().map(|c| if unsafe_char(c) { ' ' } else { c }).collect();
    let line = super::quote::norm(&spaced);
    truncate(&line, max)
}
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>().trim_end())
    }
}

/// "Alice", "Alice and Bob", "Alice, Bob and Carol", "Alice, Bob, Carol and 2 more".
pub fn reviewer_names(names: &[String]) -> String {
    let mut unique: Vec<&String> = vec![];
    for n in names {
        if !unique.contains(&n) {
            unique.push(n);
        }
    }
    match unique.len() {
        0 => "a reviewer".into(),
        1 => unique[0].clone(),
        n if n <= NAMES_SHOWN => format!(
            "{} and {}",
            unique[..n - 1].iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            unique[n - 1]
        ),
        n => format!(
            "{} and {} more",
            unique[..NAMES_SHOWN].iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            n - NAMES_SHOWN
        ),
    }
}

impl Notifier {
    pub fn new(sink: Arc<dyn Sink>, floor_ms: i64, clock: Clock) -> Self {
        Self { links: Default::default(), sink: Arc::new(Mutex::new(sink)), floor_ms, clock }
    }

    pub fn set_sink(&self, sink: Arc<dyn Sink>) {
        *self.sink.lock().unwrap() = sink;
    }

    /// Counts one reviewer write. Everything up to the hand-over is synchronous, so two writes
    /// arriving together cannot both pass the floor. Needs a tokio runtime: delivery and the
    /// floor's timer run on it, and a write never waits for either.
    pub fn note(&self, w: &Write) {
        let now = (self.clock)();
        let mut links = self.links.lock().unwrap();
        links.retain(|_, s| s.count > 0 || s.floor_timer || now - s.last_sent < self.floor_ms);
        let state = links.entry(w.link_id.to_owned()).or_insert_with(|| LinkState {
            project_name: String::new(),
            slug: String::new(),
            title: String::new(),
            count: 0,
            names: vec![],
            excerpt: String::new(),
            last_sent: i64::MIN / 2,
            floor_timer: false,
        });
        state.project_name = w.project_name.to_owned();
        state.slug = w.slug.to_owned();
        state.title = plain_line(w.title, TITLE_MAX);
        state.count += 1;
        if state.names.len() < NAMES_KEPT {
            let n = plain_line(w.name, NAME_MAX);
            state.names.push(if n.is_empty() { "a reviewer".into() } else { n });
        }
        state.excerpt = plain_line(w.body, EXCERPT_MAX);
        if state.floor_timer {
            return;
        }
        let wait = state.last_sent + self.floor_ms - now;
        if wait > 0 {
            state.floor_timer = true;
            let (this, link) = (self.clone(), w.link_id.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                if let Some(s) = this.links.lock().unwrap().get_mut(&link) {
                    s.floor_timer = false;
                }
                this.flush(&link);
            });
            return;
        }
        drop(links);
        self.flush(w.link_id);
    }

    fn flush(&self, link_id: &str) {
        let (payload, told_count, told_names) = {
            let links = self.links.lock().unwrap();
            let Some(state) = links.get(link_id) else { return };
            if state.count == 0 {
                return;
            }
            (payload_of(link_id, state), state.count, state.names.len())
        };
        let forget = {
            let (links, id) = (self.links.clone(), link_id.to_owned());
            move || {
                if let Some(s) = links.lock().unwrap().get_mut(&id) {
                    s.count = s.count.saturating_sub(told_count);
                    s.names.drain(..told_names.min(s.names.len()));
                }
            }
        };
        let on_send: OnSend = {
            let (links, id, clock, forget) = (self.links.clone(), link_id.to_owned(), self.clock.clone(), forget.clone());
            Box::new(move || {
                if let Some(s) = links.lock().unwrap().get_mut(&id) {
                    s.last_sent = clock();
                }
                forget();
            })
        };
        let delivery = self.sink.lock().unwrap().send(payload, on_send);
        tokio::spawn(async move {
            // Switched off or seen: nothing will ever tell these writes, so they are not carried over.
            if matches!(delivery.await, Outcome::Off | Outcome::Seen) {
                forget();
            }
        });
    }

    /// Links with something waiting.
    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.links.lock().unwrap().values().filter(|s| s.count > 0).count()
    }
}

fn payload_of(link_id: &str, s: &LinkState) -> Payload {
    let n = s.count;
    Payload {
        title: "New design feedback".into(),
        body: format!("{n} new comment{} on {} from {}", if n == 1 { "" } else { "s" }, s.title, reviewer_names(&s.names)),
        detail: (!s.excerpt.is_empty()).then(|| s.excerpt.clone()),
        project: s.project_name.clone(),
        path: (!s.project_name.is_empty() && !s.slug.is_empty()).then(|| {
            format!("/project/{}/design/{}", percent_encoding::utf8_percent_encode(&s.project_name, percent_encoding::NON_ALPHANUMERIC), s.slug)
        }),
        coalesce_key: format!("design-share:{link_id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture sink standing in for the dispatcher: it records what it was given and answers
    /// the outcome the test chose, calling `on_send` only for a sent one.
    struct Fixture {
        seen: Mutex<Vec<Payload>>,
        outcome: Mutex<Outcome>,
        held: Mutex<Vec<OnSend>>,
    }
    impl Fixture {
        fn new(outcome: Outcome) -> Arc<Self> {
            Arc::new(Self { seen: Default::default(), outcome: Mutex::new(outcome), held: Default::default() })
        }
        fn bodies(&self) -> Vec<String> {
            self.seen.lock().unwrap().iter().map(|p| p.body.clone()).collect()
        }
    }
    impl Sink for Arc<Fixture> {
        fn send(&self, p: Payload, on_send: OnSend) -> Delivery {
            self.seen.lock().unwrap().push(p);
            let outcome = *self.outcome.lock().unwrap();
            if outcome == Outcome::Sent {
                on_send();
            } else {
                self.held.lock().unwrap().push(on_send);
            }
            Box::pin(async move { outcome })
        }
    }
    fn clock() -> Clock {
        Arc::new(crate::design_share::limits::now_ms)
    }
    fn write<'a>(name: &'a str, body: &'a str) -> Write<'a> {
        Write { link_id: "aaaaaaaaaaaa", project_name: "studio", slug: "landing", title: "Landing", name, body }
    }
    async fn settle() {
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn first_write_is_sent_and_the_rest_fold_into_one_summary_after_the_floor() {
        let fx = Fixture::new(Outcome::Sent);
        let c = clock();
        let n = Notifier::new(Arc::new(fx.clone()), 60, c);
        n.note(&write("Alice", "first"));
        n.note(&write("Bob", "second\nline"));
        n.note(&write("Alice", "third"));
        settle().await;
        assert_eq!(fx.bodies(), ["1 new comment on Landing from Alice"]);
        assert_eq!(n.pending(), 1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        settle().await;
        let seen = fx.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].body, "2 new comments on Landing from Bob and Alice");
        assert_eq!(seen[1].detail.as_deref(), Some("third"));
        assert_eq!(seen[1].path.as_deref(), Some("/project/studio/design/landing"));
        assert_eq!(seen[1].coalesce_key, "design-share:aaaaaaaaaaaa");
        assert_eq!(n.pending(), 0);
    }

    #[tokio::test]
    async fn a_waiting_notification_keeps_its_writes_and_the_next_one_replaces_it() {
        // The sink has not sent yet (the delay), so nothing is forgotten and the floor has not
        // started: a second write hands over a newer payload counting both.
        let fx = Fixture::new(Outcome::Replaced);
        let c = clock();
        let n = Notifier::new(Arc::new(fx.clone()), 60_000, c);
        n.note(&write("Alice", "one"));
        settle().await;
        n.note(&write("Bob", "two"));
        settle().await;
        assert_eq!(fx.bodies(), ["1 new comment on Landing from Alice", "2 new comments on Landing from Alice and Bob"]);
        assert_eq!(n.pending(), 1);
        // The newer one finally goes out: only now are both writes told.
        let on_send = fx.held.lock().unwrap().pop().unwrap();
        on_send();
        assert_eq!(n.pending(), 0);
    }

    #[tokio::test]
    async fn switched_off_or_seen_drops_the_writes() {
        for outcome in [Outcome::Off, Outcome::Seen] {
            let fx = Fixture::new(outcome);
            let c = clock();
            let n = Notifier::new(Arc::new(fx.clone()), 60_000, c);
            n.note(&write("Alice", "x"));
            settle().await;
            assert_eq!(n.pending(), 0, "{outcome:?}");
        }
    }

    #[tokio::test]
    async fn names_and_text_are_plain_one_line() {
        let fx = Fixture::new(Outcome::Sent);
        let c = clock();
        let n = Notifier::new(Arc::new(fx.clone()), 0, c);
        n.note(&write("Al\u{202e}ice\n", "<b>x</b>\u{0}\r\nrest"));
        settle().await;
        let seen = fx.seen.lock().unwrap();
        assert_eq!(seen[0].body, "1 new comment on Landing from Al ice");
        assert_eq!(seen[0].detail.as_deref(), Some("<b>x</b> rest"));
    }

    #[test]
    fn reviewer_names_read_naturally() {
        let v = |a: &[&str]| reviewer_names(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(v(&[]), "a reviewer");
        assert_eq!(v(&["A", "A"]), "A");
        assert_eq!(v(&["A", "B", "C"]), "A, B and C");
        assert_eq!(v(&["A", "B", "C", "D", "E"]), "A, B, C and 2 more");
    }

    #[tokio::test]
    async fn the_default_sink_delivers_nothing_and_keeps_nothing() {
        let n = Notifier::default();
        n.note(&write("Alice", "x"));
        settle().await;
        assert_eq!(n.pending(), 0);
    }
}
