//! What a watch has to tell Telegram that the Assistant session's own conversation does not
//! (`assistant-telegram-relay.ts` + `assistant-telegram-quiet-hold.ts`):
//!
//! - `watch_decision`: a watched chat put an approval or question card on its screen — relayed to
//!   the Telegram chats bound to the Assistant session that set the watch (or every connected chat
//!   when none is bound), held during quiet hours until they end (and dropped if no longer waiting).
//! - `watch_reported`: a watch reported into an Assistant session with no Telegram chat bound —
//!   sends one line naming the chat and its report to every connected chat.
use super::{
    approval_cards::Relayed,
    card_format::js_space,
    followup_format::{place_link, OPEN_IN_PPM},
    redact::redact_for_telegram,
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
};
use crate::{
    assistant::digest::{Cancel, Clock},
    notifications::{escape_html, format::truncate_text},
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub const RELAYED_REPORT_MAX: usize = 1500;
const TITLE_MAX: usize = 80;
const MIN_TIMER_MS: i64 = 1000;
const MAX_HELD: usize = 100;

pub struct WatchRelayDeps {
    pub queue: SendQueue,
    pub relay_card: Arc<dyn Fn(&str, Relayed) + Send + Sync>,
    pub chat_link: Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>,
    pub bound_chats: Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>,
    pub connected_chats: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub can_send: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub provider_of: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub silent: Arc<dyn Fn() -> bool + Send + Sync>,
    pub clock: Arc<dyn Clock>,
    /// When the quiet window now running ends; `None` outside quiet hours.
    pub quiet_end: Arc<dyn Fn() -> Option<i64> + Send + Sync>,
    /// Whether the chat still shows this request.
    pub still_waiting: Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
}

#[derive(Default)]
struct QuietState {
    held: Vec<(String, Value)>,
    timer: Option<Cancel>,
}

pub struct WatchRelay {
    deps: WatchRelayDeps,
    quiet: Mutex<QuietState>,
}

fn how_text(kind: &str) -> &str {
    match kind {
        "done" => "finished",
        "stopped" => "stopped",
        "interrupted" => "was cut off by a PPM restart",
        "expired" => "is no longer watched (24 hours passed)",
        other => other,
    }
}

impl WatchRelay {
    pub fn new(deps: WatchRelayDeps) -> Arc<Self> {
        Arc::new(Self { deps, quiet: Mutex::default() })
    }

    pub fn stop(&self) {
        let mut q = self.quiet.lock().unwrap();
        q.held.clear();
        if let Some(cancel) = q.timer.take() {
            cancel();
        }
    }

    pub fn recipients(&self, assistant_session_id: &str) -> Vec<String> {
        let bound = (self.deps.bound_chats)(assistant_session_id);
        let chats = if bound.is_empty() { (self.deps.connected_chats)() } else { bound };
        chats.into_iter().filter(|c| (self.deps.can_send)(c)).collect()
    }

    pub fn handle(self: &Arc<Self>, kind: &str, payload: &Value) {
        match kind {
            "watch_decision" => self.on_decision(payload),
            "watch_reported" => self.on_reported(payload),
            _ => {}
        }
    }

    fn on_decision(self: &Arc<Self>, p: &Value) {
        if self.offer_quiet(p) {
            return;
        }
        self.relay_decision(p);
    }

    fn offer_quiet(self: &Arc<Self>, p: &Value) -> bool {
        let Some(end) = (self.deps.quiet_end)() else {
            return false;
        };
        let req_id = p["card"]["requestId"].as_str().unwrap_or_default().to_owned();
        let mut q = self.quiet.lock().unwrap();
        q.held.retain(|(id, _)| id != &req_id);
        q.held.push((req_id, p.clone()));
        while q.held.len() > MAX_HELD {
            q.held.remove(0);
        }
        if q.timer.is_none() {
            let delay = (end - self.deps.clock.now()).max(MIN_TIMER_MS);
            let me = self.clone();
            q.timer = Some(self.deps.clock.set_timer(
                Box::new(move || {
                    me.quiet.lock().unwrap().timer = None;
                    me.flush_quiet();
                }),
                delay,
            ));
        }
        true
    }

    pub fn flush_quiet(self: &Arc<Self>) {
        if let Some(end) = (self.deps.quiet_end)() {
            let mut q = self.quiet.lock().unwrap();
            if !q.held.is_empty() {
                if let Some(cancel) = q.timer.take() {
                    cancel();
                }
                let delay = (end - self.deps.clock.now()).max(MIN_TIMER_MS);
                let me = self.clone();
                q.timer = Some(self.deps.clock.set_timer(
                    Box::new(move || {
                        me.quiet.lock().unwrap().timer = None;
                        me.flush_quiet();
                    }),
                    delay,
                ));
            }
            return;
        }
        let items: Vec<Value> = {
            let mut q = self.quiet.lock().unwrap();
            q.held.drain(..).map(|(_, v)| v).collect()
        };
        let mut sent = 0usize;
        for item in &items {
            let sid = item["targetSessionId"].as_str().unwrap_or_default();
            let req = item["card"]["requestId"].as_str().unwrap_or_default();
            if !(self.deps.still_waiting)(sid, req) {
                continue;
            }
            sent += 1;
            self.relay_decision(item);
        }
        if !items.is_empty() {
            log_info!("telegram", "quiet hours over: {sent} of {} held watched-chat card(s) still waiting, sent", items.len());
        }
    }

    fn relay_decision(&self, p: &Value) {
        let assistant_session = p["assistantSessionId"].as_str().unwrap_or_default();
        let target_session = p["targetSessionId"].as_str().unwrap_or_default();
        let target_project = p["targetProject"].as_str().unwrap_or("project");
        let target_provider = p["targetProvider"].as_str().map(str::to_owned);
        let target_title = p["targetTitle"].as_str().unwrap_or("Untitled");
        let card = p["card"].clone();
        for chat_id in self.recipients(assistant_session) {
            (self.deps.relay_card)(
                &chat_id,
                Relayed {
                    target_session_id: target_session.to_owned(),
                    target_project: target_project.to_owned(),
                    target_provider: target_provider.clone(),
                    target_title: target_title.to_owned(),
                    card: card.clone(),
                    title_only: None,
                    on_sent: None,
                    on_moved: None,
                    on_retired: None,
                    manager: false,
                    asked_on_phone: false,
                },
            );
        }
    }

    fn on_reported(&self, p: &Value) {
        let assistant_session = p["assistantSessionId"].as_str().unwrap_or_default();
        if !(self.deps.bound_chats)(assistant_session).is_empty() {
            return;
        }
        let chats: Vec<String> = (self.deps.connected_chats)().into_iter().filter(|c| (self.deps.can_send)(c)).collect();
        if chats.is_empty() {
            return;
        }
        let raw_title = p["targetTitle"]
            .as_str()
            .unwrap_or("")
            .split(js_space)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let title = truncate_text(&redact_for_telegram(if raw_title.is_empty() { "Untitled" } else { &raw_title }), TITLE_MAX);
        let project = redact_for_telegram(p["targetProject"].as_str().unwrap_or(""));
        let report = redact_for_telegram(&truncate_text(p["text"].as_str().unwrap_or("").trim(), RELAYED_REPORT_MAX));
        let kind = p["kind"].as_str().unwrap_or("");
        let mut html = format!(
            "🔔 <b>{}</b> in {} {}.",
            escape_html(&title),
            escape_html(&project),
            escape_html(how_text(kind))
        );
        if !report.is_empty() {
            html.push_str(&format!("\n\n{}", escape_html(&report)));
        }
        let target_session = p["targetSessionId"].as_str().unwrap_or_default();
        let provider = (self.deps.provider_of)(target_session);
        let url = (self.deps.chat_link)(p["targetProject"].as_str().unwrap_or(""), provider.as_deref(), target_session);
        let link = url.as_deref().map(|u| place_link(u, OPEN_IN_PPM));
        if let Some(inline) = link.as_ref().and_then(|l| l.inline.as_deref()) {
            html.push_str(&format!("\n\n{inline}"));
        }
        let (markup, fallback_html) = match link.and_then(|l| l.button) {
            Some((text, addr)) => (
                Some(json!({"inline_keyboard":[[{"text": text, "url": addr}]]})),
                Some(format!("{html}\n\n{}: {}", escape_html(&text), escape_html(&addr))),
            ),
            None => (None, None),
        };
        for chat_id in chats {
            let mut opts = SendTaskOptions::new("watch report");
            opts.silent = Some(self.deps.silent.clone());
            self.deps.queue.enqueue(
                &chat_id,
                send_message_task(
                    &self.deps.queue,
                    &chat_id,
                    Message {
                        html: html.clone(),
                        markup: markup.clone(),
                        fallback_html: fallback_html.clone(),
                        reply_to: None,
                    },
                    opts,
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::{
        client::fake::{client, Fake},
        send_queue::Options,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> i64 {
            1_000
        }
        fn set_timer(&self, _f: Box<dyn FnOnce() + Send>, _ms: i64) -> Cancel {
            Box::new(|| {})
        }
    }

    #[tokio::test]
    async fn watch_decision_relays_to_bound_or_connected_and_holds_during_quiet_hours() {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(client(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let relayed: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let rel = relayed.clone();
        let quiet = Arc::new(AtomicBool::new(false));
        let q_flag = quiet.clone();
        let relay = WatchRelay::new(WatchRelayDeps {
            queue: queue.clone(),
            relay_card: Arc::new(move |chat, r| rel.lock().unwrap().push((chat.into(), r.card["requestId"].as_str().unwrap_or("").into()))),
            chat_link: Arc::new(|_, _, _| Some("http://localhost:8080/".into())),
            bound_chats: Arc::new(|sid| if sid == "a1" { vec!["5".into()] } else { vec![] }),
            connected_chats: Arc::new(|| vec!["5".into(), "6".into()]),
            can_send: Arc::new(|_| true),
            provider_of: Arc::new(|_| Some("claude".into())),
            silent: Arc::new(|| false),
            clock: Arc::new(ZeroClock),
            quiet_end: Arc::new(move || q_flag.load(Ordering::Relaxed).then_some(5_000)),
            still_waiting: Arc::new(|_, req| req == "r2"),
        });

        // Bound Assistant session -> goes only to chat 5.
        relay.handle(
            "watch_decision",
            &json!({"assistantSessionId":"a1","targetSessionId":"t1","targetProject":"ppm","targetTitle":"Build","card":{"requestId":"r1"}}),
        );
        assert_eq!(*relayed.lock().unwrap(), [("5".into(), "r1".into())]);

        // Unbound Assistant session during quiet hours -> held, then flushed when quiet ends (only r2 still waiting).
        quiet.store(true, Ordering::Relaxed);
        relay.handle(
            "watch_decision",
            &json!({"assistantSessionId":"a2","targetSessionId":"t1","targetProject":"ppm","targetTitle":"Build","card":{"requestId":"r2"}}),
        );
        relay.handle(
            "watch_decision",
            &json!({"assistantSessionId":"a2","targetSessionId":"t1","targetProject":"ppm","targetTitle":"Build","card":{"requestId":"r3"}}),
        );
        assert_eq!(relayed.lock().unwrap().len(), 1);
        quiet.store(false, Ordering::Relaxed);
        relay.flush_quiet();
        assert_eq!(
            *relayed.lock().unwrap(),
            [("5".into(), "r1".into()), ("5".into(), "r2".into()), ("6".into(), "r2".into())]
        );

        // watch_reported for unbound session goes to all connected chats; bound session sends nothing here.
        relay.handle(
            "watch_reported",
            &json!({"assistantSessionId":"a1","targetSessionId":"t1","targetProject":"ppm","targetTitle":"Build","kind":"done","text":"All green"}),
        );
        relay.handle(
            "watch_reported",
            &json!({"assistantSessionId":"a2","targetSessionId":"t1","targetProject":"ppm","targetTitle":"Build","kind":"done","text":"All green"}),
        );
        queue.when_idle().await;
        assert_eq!(fake.sent("sendMessage").len(), 2);
        assert!(fake.texts()[0].contains("Build") && fake.texts()[0].contains("All green"));
    }
}
