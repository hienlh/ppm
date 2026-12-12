//! One Assistant turn, written into one Telegram chat as it streams (`assistant-telegram-turn-renderer.ts`).
//!
//! The turn opens with "…" and is edited as text arrives; edits go through the chat's send lane, keyed so a burst of
//! text becomes one edit. Near Telegram's limit the answer moves on to a new message. Only the answer's own text and,
//! if the setting asks, the bare names of the tools it ran are sent, never a tool's input or output, all of it after
//! redaction. Telegram does not notify about an *edited* message, so a turn that took a while (or one started by a
//! watch) ends with its answer as a new message, so the phone buzzes; the draft is then deleted, or collapsed to a
//! pointer if Telegram refuses. A turn told to be silent (the user is at PPM) sends its new messages without a sound
//! and finishes in place.
use super::{
    client::{Client, SendOptions},
    markdown::{markdown_to_telegram_html, split_telegram_html},
    redact::redact_for_telegram,
    send_queue::{outcome_of, Outcome, SendQueue, Task, EDIT_INTERVAL},
    state::{Kind, Store},
};
use crate::notifications::escape_html;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// A turn longer than this ends with its answer as a new message.
pub const LONG_TURN_MS: i64 = 15_000;
pub const PAGE_MAX: usize = 4000;
pub const PLACEHOLDER: &str = "…";
pub const MOVED_BELOW: &str = "⤵️ <i>Answer below</i>";
const EMPTY_ANSWER: &str = "<i>(no answer)</i>";

pub struct Deps {
    pub queue: SendQueue,
    pub state: Store,
    pub chat_id: String,
    /// Who started the turn: a `watch` turn always ends with a new message.
    pub origin: String,
    pub show_tool_calls: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The final answer reached the chat.
    pub on_delivered: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Every message this renderer sends (drafts and final pages), so `own_answers` records them.
    pub on_message: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    /// The final answer is on the phone and this is its last page's message: where a button under the answer goes (the
    /// next-message suggestion). Called once, before `on_delivered`.
    pub on_final: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Checks absolute paths in the final answer before formatting so they become `/files?path=` links.
    pub prime_paths: Option<Arc<dyn Fn(String) -> super::ports::BoxFut<()> + Send + Sync>>,
    /// Whether the turn's new messages go out without a sound, asked as each draft page is sent (`"draft"`)
    /// and once for the final answer (`"final"`). A silent final answer is never re-sent as a new message.
    pub silent: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
}

/// `mcp__ppm-assistant__chat_search` and `ppm_assistant:chat_search` are both `chat_search`.
pub fn short_tool_name(tool: &str) -> String {
    if let Some(rest) = tool.strip_prefix("mcp__") {
        if let Some((_, name)) = rest.split_once("__") {
            return name.to_owned();
        }
    }
    let name = match tool.rfind(':') {
        Some(i) if i > 0 => &tool[i + 1..],
        _ => tool,
    };
    name.chars().take(60).collect()
}

#[derive(Default)]
struct St {
    md: String,
    footer: String,
    /// Draft-only line saying whom a waiting session tool waits on; never part of the final answer.
    status: Option<String>,
    ids: Vec<i64>,
    shown: Vec<Option<String>>,
    final_sent: usize,
    finished: bool,
    /// Whether the final answer goes out silently; decided when it is first written.
    final_silent: Option<bool>,
    /// A draft page went out without a sound: a final answer that must ring cannot be an edit of it.
    silent_draft: bool,
    attempts: u32,
    /// The message the final answer's last new page went out in, once it has.
    last_final_id: Option<i64>,
}

struct Inner {
    deps: Deps,
    st: Mutex<St>,
    key: String,
    started_ms: i64,
}

#[derive(Clone)]
pub struct Renderer(Arc<Inner>);

/// [`Renderer::downgrade`].
pub struct WeakRenderer(std::sync::Weak<Inner>);

impl WeakRenderer {
    pub fn upgrade(&self) -> Option<Renderer> {
        self.0.upgrade().map(Renderer)
    }
}

fn random_key() -> String {
    let mut b = [0u8; 8];
    crate::platform::fill_random_bytes(&mut b).expect("no random source");
    format!("turn:{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

impl Renderer {
    pub fn new(deps: Deps) -> Self {
        let started_ms = (deps.now_ms)();
        Self(Arc::new(Inner { deps, st: Mutex::default(), key: random_key(), started_ms }))
    }
    pub fn is_finished(&self) -> bool {
        self.0.st.lock().unwrap().finished
    }
    /// The same renderer (a clone shares it).
    pub fn same(&self, other: &Renderer) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    /// A handle that does not keep the renderer alive, for a callback the renderer itself holds.
    pub fn downgrade(&self) -> WeakRenderer {
        WeakRenderer(Arc::downgrade(&self.0))
    }
    pub fn start(&self) {
        self.draft();
    }
    pub fn text(&self, delta: &str) {
        {
            let mut st = self.0.st.lock().unwrap();
            if st.finished || delta.is_empty() {
                return;
            }
            st.md.push_str(delta);
        }
        self.draft();
    }
    pub fn tool(&self, name: &str) {
        if !(self.0.deps.show_tool_calls)() {
            return;
        }
        {
            let mut st = self.0.st.lock().unwrap();
            if st.finished {
                return;
            }
            let sep = if !st.md.is_empty() && !st.md.ends_with('\n') { "\n" } else { "" };
            st.md.push_str(&format!("{sep}🔧 `{}`\n", short_tool_name(name)));
        }
        self.draft();
    }
    /// A line under the draft saying what the turn waits on (plain text), or `None` to remove it.
    /// Never part of the final answer.
    pub fn waiting(&self, note: Option<String>) {
        {
            let mut st = self.0.st.lock().unwrap();
            if st.finished || st.status == note {
                return;
            }
            st.status = note;
        }
        self.draft();
    }
    /// Ends the turn; `footer_html` is already escaped (and redacted).
    pub fn finish(&self, footer_html: &str) {
        {
            let mut st = self.0.st.lock().unwrap();
            if st.finished {
                return;
            }
            st.finished = true;
            st.footer = footer_html.to_owned();
        }
        let me = self.0.clone();
        self.0.deps.queue.enqueue(
            &self.0.deps.chat_id,
            Task {
                key: Some(self.0.key.clone()),
                final_: true,
                label: "answer".into(),
                run: Arc::new(move |c| {
                    let me = me.clone();
                    Box::pin(async move { me.write_final(&c).await })
                }),
                on_dropped: None,
            },
        );
    }

    fn draft(&self) {
        let me = self.0.clone();
        self.0.deps.queue.enqueue(
            &self.0.deps.chat_id,
            Task {
                key: Some(self.0.key.clone()),
                final_: false,
                label: "answer draft".into(),
                run: Arc::new(move |c| {
                    let me = me.clone();
                    Box::pin(async move {
                        if me.st.lock().unwrap().finished {
                            Outcome::Done
                        } else {
                            me.write_draft(&c).await
                        }
                    })
                }),
                on_dropped: None,
            },
        );
    }
}

impl Inner {
    fn pages(&self, final_: bool) -> Vec<String> {
        let st = self.st.lock().unwrap();
        let mut html = if st.md.trim().is_empty() { String::new() } else { markdown_to_telegram_html(&redact_for_telegram(st.md.trim())) };
        if !st.footer.is_empty() {
            html.push_str(&format!("{}{}", if html.is_empty() { "" } else { "\n\n" }, st.footer));
        }
        let mut pages = if html.is_empty() { vec![] } else { split_telegram_html(&html, PAGE_MAX) };
        // The waiting line only ever edits the last page: one that would not fit is left out rather
        // than opening a page (a new message) of its own.
        if !final_ {
            if let Some(ref status) = st.status {
                let line = format!("⏳ <i>{}</i>", escape_html(status));
                let last = pages.last().map(String::as_str).unwrap_or("");
                let with_line = if last.is_empty() { line } else { format!("{last}\n\n{line}") };
                if with_line.encode_utf16().count() + PLACEHOLDER.encode_utf16().count() + 1 <= PAGE_MAX {
                    if let Some(tail) = pages.last_mut() {
                        *tail = with_line;
                    } else {
                        pages.push(with_line);
                    }
                }
            }
        }
        if final_ {
            return if pages.is_empty() { vec![EMPTY_ANSWER.into()] } else { pages };
        }
        match pages.last_mut() {
            None => vec![PLACEHOLDER.into()],
            Some(last) => {
                last.push_str(&format!(" {}", escape_html(PLACEHOLDER)));
                pages
            }
        }
    }

    fn attempt(&self) -> u32 {
        let mut st = self.st.lock().unwrap();
        st.attempts += 1;
        st.attempts
    }

    fn is_silent(&self, phase: &str) -> bool {
        self.deps.silent.as_ref().is_some_and(|f| f(phase))
    }

    async fn write_draft(&self, client: &Client) -> Outcome {
        let attempts = self.attempt();
        let pages = self.pages(false);
        for (i, html) in pages.iter().enumerate() {
            let known = {
                let st = self.st.lock().unwrap();
                st.ids.get(i).map(|id| (*id, st.shown[i].as_deref() == Some(html.as_str())))
            };
            match known {
                Some((_, true)) => continue,
                Some((id, false)) => match client.edit_message_text(&self.deps.chat_id, id, html, None, false).await {
                    Ok(Some(())) => self.st.lock().unwrap().shown[i] = Some(html.clone()),
                    Ok(None) => return Outcome::Retry { after: EDIT_INTERVAL, why: "edit spacing".into() },
                    Err(f) => return outcome_of(&Err(f), attempts),
                },
                None => {
                    let silent = self.is_silent("draft");
                    if let Err(o) = self.send_new(client, html, true, silent, attempts).await {
                        return o;
                    }
                    if silent {
                        self.st.lock().unwrap().silent_draft = true;
                    }
                }
            }
        }
        Outcome::Done
    }

    async fn write_final(&self, client: &Client) -> Outcome {
        let attempts = self.attempt();
        // The final answer's folder and file paths become links into PPM's file browser once
        // checked; drafts go out without them rather than wait on the disk mid-stream.
        if let Some(prime) = &self.deps.prime_paths {
            let md = self.st.lock().unwrap().md.clone();
            prime(md).await;
        }
        let pages = self.pages(true);
        // Decided at the first attempt, so a retried final answer does not change its mind.
        let existing_quiet = self.st.lock().unwrap().final_silent;
        let quiet = match existing_quiet {
            Some(q) => q,
            None => {
                let q = self.is_silent("final");
                *self.st.lock().unwrap().final_silent.get_or_insert(q)
            }
        };
        let (silent_draft, ids_len) = {
            let st = self.st.lock().unwrap();
            (st.silent_draft, st.ids.len())
        };
        // A final answer that must ring after a silent draft is a new message however short the turn:
        // Telegram never notifies about an edit.
        let as_new = !quiet && (silent_draft || self.deps.origin == "watch" || (self.deps.now_ms)() - self.started_ms > LONG_TURN_MS);
        let in_place = pages.len().min(if as_new { ids_len.saturating_sub(1) } else { ids_len });
        for i in 0..in_place {
            let (id, same) = {
                let st = self.st.lock().unwrap();
                (st.ids[i], st.shown[i].as_deref() == Some(pages[i].as_str()))
            };
            if same {
                continue;
            }
            match client.edit_message_text(&self.deps.chat_id, id, &pages[i], None, true).await {
                Ok(_) => self.st.lock().unwrap().shown[i] = Some(pages[i].clone()),
                Err(f) => return outcome_of(&Err(f), attempts),
            }
        }
        // The rest goes out as new messages before any draft is removed, so the chat never shows a gap.
        let resume = in_place + self.st.lock().unwrap().final_sent;
        for page in pages.iter().skip(resume) {
            if let Err(o) = self.send_new(client, page, false, quiet, attempts).await {
                return o;
            }
            self.st.lock().unwrap().final_sent += 1;
        }
        // Drafts the answer no longer lives in are deleted; one Telegram will not delete becomes a pointer.
        for i in in_place..ids_len {
            let (id, shown) = {
                let st = self.st.lock().unwrap();
                (st.ids[i], st.shown[i].clone())
            };
            if shown.is_none() || shown.as_deref() == Some(MOVED_BELOW) {
                continue;
            }
            if client.delete_message(&self.deps.chat_id, id).await.is_ok() {
                self.st.lock().unwrap().shown[i] = None;
                continue;
            }
            match client.edit_message_text(&self.deps.chat_id, id, MOVED_BELOW, None, true).await {
                Ok(_) => self.st.lock().unwrap().shown[i] = Some(MOVED_BELOW.into()),
                Err(f) => return outcome_of(&Err(f), attempts),
            }
        }
        let (ids, last_final_id) = {
            let st = self.st.lock().unwrap();
            (st.ids.clone(), st.last_final_id)
        };
        for id in &ids {
            self.deps.state.remove(&self.deps.chat_id, Kind::Render, *id);
        }
        // The last page is a new message when one went out, else the draft it was edited into.
        let last_id = if pages.len() > in_place { last_final_id } else { pages.len().checked_sub(1).and_then(|i| ids.get(i).copied()) };
        if let (Some(id), Some(on_final)) = (last_id, &self.deps.on_final) {
            // A listener's failure is not the answer's.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_final(id))).is_err() {
                log_warn!("telegram", "the final page's listener failed");
            }
        }
        if let Some(done) = &self.deps.on_delivered {
            done();
        }
        Outcome::Done
    }

    /// Sends a message; a draft one is remembered so a restart can mark it as cut off.
    async fn send_new(&self, client: &Client, html: &str, remember: bool, silent: bool, attempts: u32) -> Result<(), Outcome> {
        let opts = SendOptions { silent, ..Default::default() };
        match client.send_message(&self.deps.chat_id, html, &opts).await {
            Err(f) => Err(outcome_of(&Err(f), attempts)),
            Ok(sent) => {
                self.deps.queue.note_sent(&self.deps.chat_id);
                if let Some(id) = sent["message_id"].as_i64() {
                    if let Some(cb) = &self.deps.on_message {
                        cb(id);
                    }
                    if !remember {
                        self.st.lock().unwrap().last_final_id = Some(id);
                    }
                    if remember {
                        let mut st = self.st.lock().unwrap();
                        st.ids.push(id);
                        st.shown.push(Some(html.to_owned()));
                        drop(st);
                        self.deps.state.add(&self.deps.chat_id, Kind::Render, id);
                    }
                }
                Ok(())
            }
        }
    }
}

#[allow(dead_code)]
const _: Duration = EDIT_INTERVAL;

#[cfg(test)]
mod tests {
    use super::super::client::fake::*;
    use super::super::send_queue::Options;
    use super::super::state::State;
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct Rig {
        fake: Arc<Fake>,
        queue: SendQueue,
        clock: Arc<AtomicI64>,
        saved: Arc<Mutex<Vec<serde_json::Value>>>,
        delivered: Arc<Mutex<u32>>,
        store: Store,
    }
    fn rig() -> Rig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let saved = Arc::new(Mutex::new(vec![]));
        let sink = saved.clone();
        Rig {
            fake,
            queue,
            clock: Arc::new(AtomicI64::new(0)),
            saved,
            delivered: Arc::new(Mutex::new(0)),
            store: Store::new(State::default(), Arc::new(move |v| sink.lock().unwrap().push(v))),
        }
    }
    impl Rig {
        fn renderer(&self, origin: &str) -> Renderer {
            self.renderer_with_silent(origin, None)
        }
        fn renderer_with_silent(&self, origin: &str, silent: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>) -> Renderer {
            let (clock, delivered) = (self.clock.clone(), self.delivered.clone());
            Renderer::new(Deps {
                queue: self.queue.clone(),
                state: self.store.clone(),
                chat_id: "5".into(),
                origin: origin.into(),
                show_tool_calls: Arc::new(|| true),
                on_delivered: Some(Arc::new(move || *delivered.lock().unwrap() += 1)),
                on_message: None,
                on_final: None,
                now_ms: Arc::new(move || clock.load(Ordering::Relaxed)),
                prime_paths: None,
                silent,
            })
        }
    }

    #[tokio::test]
    async fn a_short_turn_edits_its_draft_into_the_answer() {
        let r = rig();
        let t = r.renderer("telegram");
        t.start();
        r.queue.when_idle().await;
        t.text("Hello **world**");
        t.tool("mcp__ppm-assistant__chat_search");
        r.queue.when_idle().await;
        t.finish("");
        r.queue.when_idle().await;
        let sends = r.fake.texts();
        assert_eq!(sends, ["…"], "one draft message, then edits");
        let edits: Vec<String> = r.fake.sent("editMessageText").iter().map(|b| b["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(edits.last().unwrap(), "Hello <b>world</b>\n🔧 <code>chat_search</code>");
        assert_eq!(*r.delivered.lock().unwrap(), 1);
        assert!(r.fake.sent("deleteMessage").is_empty());
        assert_eq!(r.saved.lock().unwrap().last().unwrap()["chats"], serde_json::json!({}), "nothing left to mark as cut off");
    }
    #[tokio::test]
    async fn a_long_turn_and_a_watch_turn_end_with_a_new_message_and_drop_the_draft() {
        for (origin, long) in [("telegram", true), ("watch", false)] {
            let r = rig();
            let t = r.renderer(origin);
            t.text("working");
            r.queue.when_idle().await;
            if long {
                r.clock.store(LONG_TURN_MS + 1, Ordering::Relaxed);
            }
            t.finish("");
            r.queue.when_idle().await;
            let texts = r.fake.texts();
            assert_eq!(texts.len(), 2, "{origin}: {texts:?}");
            assert_eq!(texts[0], "working …");
            assert_eq!(texts[1], "working");
            assert_eq!(r.fake.sent("deleteMessage").len(), 1);
        }
    }
    /// Where a button under the answer goes: the draft edited into the answer, or the new message it went out as.
    #[tokio::test]
    async fn the_final_answer_names_the_message_its_last_page_is_in() {
        for long in [false, true] {
            let r = rig();
            let finals = Arc::new(Mutex::new(Vec::new()));
            let sink = finals.clone();
            let clock = r.clock.clone();
            let t = Renderer::new(Deps {
                queue: r.queue.clone(),
                state: r.store.clone(),
                chat_id: "5".into(),
                origin: "telegram".into(),
                show_tool_calls: Arc::new(|| true),
                on_delivered: None,
                on_message: None,
                on_final: Some(Arc::new(move |id| sink.lock().unwrap().push(id))),
                now_ms: Arc::new(move || clock.load(Ordering::Relaxed)),
                prime_paths: None,
                silent: None,
            });
            t.text("working");
            r.queue.when_idle().await;
            if long {
                r.clock.store(LONG_TURN_MS + 1, Ordering::Relaxed);
            }
            t.finish("");
            r.queue.when_idle().await;
            // The fake numbers its messages from 101: the draft, then (for a long turn) the answer as a new message.
            let sent = r.fake.texts().len() as i64;
            assert_eq!(sent, if long { 2 } else { 1 });
            assert_eq!(*finals.lock().unwrap(), vec![100 + sent], "long={long}");
        }
    }
    #[tokio::test]
    async fn a_draft_telegram_will_not_delete_becomes_a_pointer() {
        let r = rig();
        r.fake.script("deleteMessage", refused(400, "Bad Request: message can't be deleted"));
        let t = r.renderer("watch");
        t.text("x");
        r.queue.when_idle().await;
        t.finish("");
        r.queue.when_idle().await;
        let edits = r.fake.sent("editMessageText");
        assert_eq!(edits.last().unwrap()["text"], MOVED_BELOW);
    }
    #[tokio::test]
    async fn the_footer_secrets_and_an_empty_answer_are_handled() {
        let r = rig();
        let t = r.renderer("telegram");
        t.text("key sk-ant-api03-abcdefghijklmnopqrstuvwxyz");
        t.finish("⚠️ boom");
        r.queue.when_idle().await;
        let all: String = r.fake.texts().join("|") + &r.fake.sent("editMessageText").iter().map(|b| b["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>().join("|");
        assert!(!all.contains("sk-ant"), "{all}");
        assert!(all.contains("[REDACTED]\n\n⚠️ boom"), "{all}");
        let r = rig();
        let t = r.renderer("telegram");
        t.finish("");
        r.queue.when_idle().await;
        assert_eq!(r.fake.texts(), ["<i>(no answer)</i>"]);
    }
    #[tokio::test]
    async fn an_answer_over_the_page_limit_moves_on_to_a_new_message() {
        let r = rig();
        let t = r.renderer("telegram");
        t.text(&"word ".repeat(1500));
        r.queue.when_idle().await;
        t.finish("");
        r.queue.when_idle().await;
        assert!(r.fake.texts().len() >= 2, "{:?}", r.fake.texts().len());
        assert!(short_tool_name("ppm_assistant:chat_search") == "chat_search" && short_tool_name("Bash") == "Bash");
    }

    #[tokio::test]
    async fn final_answer_primes_path_links_while_draft_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("answer.txt");
        std::fs::write(&file, "ok").unwrap();
        let path = file.to_string_lossy().into_owned();
        let path_for_prime = path.clone();
        let primed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_ref = primed_count.clone();
        let r = rig();
        let t = Renderer::new(Deps {
            queue: r.queue.clone(),
            state: r.store.clone(),
            chat_id: "5".into(),
            origin: "telegram".into(),
            show_tool_calls: Arc::new(|| true),
            on_delivered: None,
            on_message: None,
            on_final: None,
            now_ms: Arc::new(|| 0),
            prime_paths: Some(Arc::new(move |_md| {
                let p = path_for_prime.clone();
                let c = count_ref.clone();
                Box::pin(async move {
                    c.fetch_add(1, Ordering::Relaxed);
                    let href = super::super::path_links::file_browser_link("http://localhost:8303", &p);
                    super::super::path_links::cache_set(p, Some(href), crate::notifications::now_ms());
                })
            })),
            silent: None,
        });
        t.start();
        t.text(&format!("See `{path}`"));
        r.queue.when_idle().await;
        assert_eq!(primed_count.load(Ordering::Relaxed), 0, "drafts never wait on disk priming");
        t.finish("");
        r.queue.when_idle().await;
        assert_eq!(primed_count.load(Ordering::Relaxed), 1, "final answer primes path links once");
        let edits: Vec<String> = r.fake.sent("editMessageText").iter().map(|b| b["text"].as_str().unwrap().to_owned()).collect();
        let expected_href = super::super::path_links::file_browser_link("http://localhost:8303", &path);
        assert!(
            edits.last().unwrap().contains(&format!("<a href=\"{expected_href}\">{path}</a>")),
            "final answer must render primed path link: {:?}",
            edits
        );
    }

    #[tokio::test]
    async fn silent_draft_and_silent_final_stay_silent_and_edit_in_place_even_when_long_or_watch() {
        for (origin, long) in [("ws", true), ("watch", false)] {
            let r = rig();
            let t = r.renderer_with_silent(origin, Some(Arc::new(|_| true)));
            t.text("working");
            r.queue.when_idle().await;
            if long {
                r.clock.store(LONG_TURN_MS + 1, Ordering::Relaxed);
            }
            t.finish("");
            r.queue.when_idle().await;
            let sends = r.fake.sent("sendMessage");
            assert_eq!(sends.len(), 1, "{origin}: silent final finishes in place");
            assert_eq!(sends[0]["disable_notification"], true);
            assert!(r.fake.sent("deleteMessage").is_empty());
            let edits = r.fake.sent("editMessageText");
            assert_eq!(edits.last().unwrap()["text"], "working");
        }
    }

    #[tokio::test]
    async fn silent_draft_with_loud_final_sends_new_loud_message_and_deletes_draft() {
        let r = rig();
        let t = r.renderer_with_silent("ws", Some(Arc::new(|phase| phase == "draft")));
        t.text("quick reply");
        r.queue.when_idle().await;
        t.finish("");
        r.queue.when_idle().await;
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 2, "loud final after silent draft must send as a new message");
        assert_eq!(sends[0]["disable_notification"], true);
        assert!(sends[1].get("disable_notification").is_none(), "final must ring");
        assert_eq!(sends[1]["text"], "quick reply");
        assert_eq!(r.fake.sent("deleteMessage").len(), 1);
    }

    #[tokio::test]
    async fn retried_final_keeps_first_silence_decision() {
        use std::sync::atomic::AtomicUsize;
        let r = rig();
        let final_calls = Arc::new(AtomicUsize::new(0));
        let fc = final_calls.clone();
        let t = r.renderer_with_silent(
            "ws",
            Some(Arc::new(move |phase| {
                if phase == "draft" {
                    true
                } else {
                    // First "final" check says silent (true); any later call would say loud (false).
                    fc.fetch_add(1, Ordering::SeqCst) == 0
                }
            })),
        );
        t.text("answer");
        r.queue.when_idle().await;
        // First final edit fails transiently; the retry must keep the first quiet=true decision.
        r.fake.script("editMessageText", refused(500, "transient"));
        t.finish("");
        r.queue.when_idle().await;
        assert_eq!(final_calls.load(Ordering::SeqCst), 1, "silence asked once for final");
        let sends = r.fake.sent("sendMessage");
        assert_eq!(sends.len(), 1, "retried final must keep initial quiet=true decision and edit in place");
        assert!(r.fake.sent("deleteMessage").is_empty());
        assert_eq!(r.fake.sent("editMessageText").last().unwrap()["text"], "answer");
    }
}
