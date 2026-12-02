//! Formats and sends a task chat's answer back to Telegram under the user's own message
//! (`assistant-telegram-task-followups.ts`).
use super::{
    card_followups::CARD_FOLLOWUP_LOUD_MS,
    card_format::{clean as clean_raw, one_line, Detail},
    followup_format::{format_card_followup, with_link, FollowupFormatInput, FormattedFollowup},
    send_queue::{send_message_task, Message, SendQueue, SendTaskOptions},
    task_message::{chat_label_html, task_label_html, TaskWordsTo},
};
use crate::{
    assistant::task_words_followup::{
        TaskChatKind, TaskFollowupContext, TaskFollowupDelivery, TaskFollowupKind, TaskFollowupSink, TaskWaitingFor,
    },
    notifications::format::truncate_text,
};
use std::sync::Arc;

const ERROR_MAX: usize = 200;

fn chat_name(c: &TaskFollowupContext) -> String {
    let label = chat_label_html(c.chat.kind, &c.chat.project_name, c.chat.chat_title.as_deref(), c.chat.detail);
    match label.strip_prefix("the ") {
        Some(rest) => format!("The {rest}"),
        None => label,
    }
}

fn task_html(c: &TaskFollowupContext) -> String {
    task_label_html(&c.task_ref.reference, &c.task_ref.title)
}

fn waiting_text(w: TaskWaitingFor) -> &'static str {
    match w {
        TaskWaitingFor::Approval => "is waiting for your approval",
        TaskWaitingFor::Question => "is waiting for your answer to a question",
        TaskWaitingFor::Ppm => "is waiting for something only PPM's screen can take",
    }
}

/// Pure formatting of a task follow-up delivery (TS `formatTaskFollowup`).
pub fn format_task_followup(d: &TaskFollowupDelivery, url: Option<&str>) -> FormattedFollowup {
    let c = &d.context;
    let who = chat_name(c);
    let t = task_html(c);
    match &d.kind {
        TaskFollowupKind::Answer { text, overflow } => {
            if text.trim().is_empty() {
                return with_link(
                    &format!("💬 {who} finished its turn about {t} without a written answer; see the chat."),
                    url,
                );
            }
            let plain_who = who.replace("<b>", "").replace("</b>", "");
            let label_html = format!("💬 <b>{plain_who}</b> answered, about {t}:");
            let mut input = FollowupFormatInput::new(text, c.chat.detail);
            input.overflow = *overflow;
            input.project_name = Some(&c.chat.project_name);
            input.url = url;
            input.label_html = Some(&label_html);
            input.title_only_note = Some("It answered; the details stay in PPM for this project.");
            format_card_followup(&input)
        }
        TaskFollowupKind::Cards { cards } => {
            let mut hidden = 0usize;
            let titles: Vec<String> = cards
                .iter()
                .take(3)
                .map(|x| format!("<b>{}</b>", clean_raw(&one_line(&x.title), &mut hidden)))
                .collect();
            let more = if cards.len() > 3 {
                format!(" <i>and {} more</i>", cards.len() - 3)
            } else {
                String::new()
            };
            with_link(
                &format!("↩ {who} answered about {t} with a card: {}{more}", titles.join(", ")),
                url,
            )
        }
        TaskFollowupKind::Waiting { waiting_for } => with_link(
            &format!("⏳ {who} {} before it can answer about {t}.", waiting_text(*waiting_for)),
            url,
        ),
        TaskFollowupKind::Stopped => {
            with_link(&format!("⏹ <i>{who} was stopped before it answered about {t}.</i>"), url)
        }
        TaskFollowupKind::Unclear => {
            with_link(&format!("↪ {who} took your message about {t}; its answer is in the chat."), url)
        }
        TaskFollowupKind::Failed { error } => {
            let first = error.split('\n').next().unwrap_or("").trim();
            let shown = if c.chat.detail == Detail::Full && !first.is_empty() {
                let mut hidden = 0usize;
                format!(": {}", clean_raw(&truncate_text(first, ERROR_MAX), &mut hidden))
            } else {
                ".".into()
            };
            with_link(
                &format!("⚠️ {who} stopped on an error before it answered about {t}{shown}"),
                url,
            )
        }
    }
}

type Flag = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct TaskFollowupDeps {
    pub queue: SendQueue,
    pub chat_link: Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>,
    pub in_ppm: Flag,
    pub quiet: Flag,
    pub can_send: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub detail_of: Arc<dyn Fn(&str) -> Detail + Send + Sync>,
    pub threaded_in: Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
    pub remember: Arc<dyn Fn(&str, i64, &str, TaskWordsTo) + Send + Sync>,
}

pub struct TelegramTaskFollowups {
    deps: TaskFollowupDeps,
}

impl TelegramTaskFollowups {
    pub fn new(deps: TaskFollowupDeps) -> Self {
        Self { deps }
    }
}

impl TaskFollowupSink for TelegramTaskFollowups {
    fn send(&self, mut d: TaskFollowupDelivery) {
        let chat_id = d.context.chat_id.clone();
        let message_id = d.context.message_id;
        if !(self.deps.can_send)(&chat_id) {
            return;
        }
        // Re-read the project's detail setting when sending, not when the user wrote.
        d.context.chat.detail = (self.deps.detail_of)(&d.context.chat.project_key);
        if let TaskFollowupKind::Cards { cards } = &mut d.kind {
            cards.retain(|c| !(self.deps.threaded_in)(&c.id, &chat_id));
            if cards.is_empty() {
                return;
            }
        }
        let url = (self.deps.chat_link)(
            &d.context.chat.project_name,
            Some(&d.context.chat.provider_id),
            &d.session_id,
        );
        let formatted = format_task_followup(&d, url.as_deref());
        let loud = (self.deps.now)() - d.replied_at <= CARD_FOLLOWUP_LOUD_MS;
        let silent: Flag = if loud {
            Arc::new(|| false)
        } else {
            let (q, p) = (self.deps.quiet.clone(), self.deps.in_ppm.clone());
            Arc::new(move || q() || p())
        };
        let mut opts = SendTaskOptions::new("task chat answer");
        opts.silent = Some(silent);
        let (rem, cid, tid, to) = (
            self.deps.remember.clone(),
            chat_id.clone(),
            d.context.task_ref.task_id.clone(),
            if d.context.chat.kind == TaskChatKind::Manager {
                TaskWordsTo::Manager
            } else {
                TaskWordsTo::Working
            },
        );
        opts.on_sent = Some(Arc::new(move |sent_id, _| rem(&cid, sent_id, &tid, to)));
        self.deps.queue.enqueue(
            &chat_id,
            send_message_task(
                &self.deps.queue,
                &chat_id,
                Message {
                    html: formatted.html,
                    markup: formatted.markup,
                    fallback_html: formatted.fallback_html,
                    reply_to: Some(message_id),
                },
                opts,
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{
        card_followup_tracker::NewCard,
        task_words_followup::{TaskChatLabel, TaskRefBrief},
        telegram::{
            client::fake::{client, Fake},
            send_queue::Options,
        },
    };
    use std::{sync::Mutex, time::Duration};

    fn sample_delivery(kind: TaskFollowupKind) -> TaskFollowupDelivery {
        TaskFollowupDelivery {
            session_id: "child-1".into(),
            replied_at: 1_000,
            context: TaskFollowupContext {
                chat_id: "5".into(),
                message_id: 4242,
                reply_to: None,
                task_ref: TaskRefBrief {
                    task_id: "0f1e2d3c-4b5a-4968-8776-655443322110".into(),
                    reference: "alpha/12".into(),
                    title: "Fix the login timeout".into(),
                },
                chat: TaskChatLabel {
                    kind: TaskChatKind::Child,
                    chat_title: Some("Client ACME fix".into()),
                    detail: Detail::Full,
                    project_key: "k-alpha".into(),
                    project_name: "alpha".into(),
                    provider_id: "claude".into(),
                },
            },
            kind,
        }
    }

    #[test]
    fn formats_all_six_task_followup_kinds_and_respects_detail() {
        let empty = format_task_followup(&sample_delivery(TaskFollowupKind::Answer { text: "  ".into(), overflow: false }), None);
        assert!(empty.html.contains("finished its turn about"));

        let wait = format_task_followup(&sample_delivery(TaskFollowupKind::Waiting { waiting_for: TaskWaitingFor::Approval }), None);
        assert!(wait.html.contains("is waiting for your approval"));

        let stopped = format_task_followup(&sample_delivery(TaskFollowupKind::Stopped), None);
        assert!(stopped.html.contains("was stopped before it answered"));

        let unclear = format_task_followup(&sample_delivery(TaskFollowupKind::Unclear), None);
        assert!(unclear.html.contains("took your message about"));

        let failed_full = format_task_followup(&sample_delivery(TaskFollowupKind::Failed { error: "ACME crashed\nstack".into() }), None);
        assert!(failed_full.html.contains("ACME crashed"));
        assert!(!failed_full.html.contains("stack"));

        let mut d_title = sample_delivery(TaskFollowupKind::Failed { error: "ACME crashed".into() });
        d_title.context.chat.detail = Detail::Title;
        let failed_title = format_task_followup(&d_title, None);
        assert!(!failed_title.html.contains("ACME"));
    }

    #[tokio::test]
    async fn sink_replies_to_user_message_rechecks_detail_remembers_and_skips_threaded_cards() {
        let fake = Fake::new();
        let queue = SendQueue::new(
            Arc::new(client(&fake)),
            Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO },
        );
        let remembered = Arc::new(Mutex::new(Vec::<(String, i64, String, TaskWordsTo)>::new()));
        let rem = remembered.clone();
        let detail = Arc::new(Mutex::new(Detail::Full));
        let det = detail.clone();
        let sink = TelegramTaskFollowups::new(TaskFollowupDeps {
            queue: queue.clone(),
            chat_link: Arc::new(|_, _, _| Some("http://localhost:8080/chat".into())),
            in_ppm: Arc::new(|| false),
            quiet: Arc::new(|| false),
            can_send: Arc::new(|_| true),
            now: Arc::new(|| 1_000),
            detail_of: Arc::new(move |_| *det.lock().unwrap()),
            threaded_in: Arc::new(|card, _| card == "c-threaded"),
            remember: Arc::new(move |c, m, t, to| rem.lock().unwrap().push((c.into(), m, t.into(), to))),
        });

        sink.send(sample_delivery(TaskFollowupKind::Answer {
            text: "The ACME payroll is fixed.".into(),
            overflow: false,
        }));
        queue.when_idle().await;
        let sent = fake.sent("sendMessage");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["reply_parameters"]["message_id"], 4242);
        let text0 = sent[0]["text"].as_str().unwrap();
        assert!(text0.contains("The chat “Client ACME fix” working on it</b> answered, about <code>alpha/12</code> · <b>Fix the login timeout</b>:"));
        assert!(text0.contains("The ACME payroll is fixed."));
        assert_eq!(remembered.lock().unwrap().len(), 1);
        assert_eq!(remembered.lock().unwrap()[0].2, "0f1e2d3c-4b5a-4968-8776-655443322110");
        assert_eq!(remembered.lock().unwrap()[0].3, TaskWordsTo::Working);

        // Switch project detail to Title: neither content nor child chat title leaks.
        *detail.lock().unwrap() = Detail::Title;
        sink.send(sample_delivery(TaskFollowupKind::Answer {
            text: "Secret ACME reply".into(),
            overflow: false,
        }));
        sink.send(sample_delivery(TaskFollowupKind::Failed { error: "ACME failed".into() }));
        queue.when_idle().await;
        let sent2 = fake.sent("sendMessage");
        assert_eq!(sent2.len(), 3);
        assert!(!sent2[1]["text"].as_str().unwrap().contains("ACME"));
        assert!(!sent2[2]["text"].as_str().unwrap().contains("ACME"));

        // Threaded card is suppressed; non-threaded card is reported.
        *detail.lock().unwrap() = Detail::Full;
        sink.send(sample_delivery(TaskFollowupKind::Cards {
            cards: vec![NewCard { id: "c-threaded".into(), title: "Already threaded".into() }],
        }));
        sink.send(sample_delivery(TaskFollowupKind::Cards {
            cards: vec![NewCard { id: "c-held".into(), title: "Held for morning".into() }],
        }));
        queue.when_idle().await;
        let sent3 = fake.sent("sendMessage");
        assert_eq!(sent3.len(), 4);
        assert!(sent3[3]["text"].as_str().unwrap().contains("Held for morning"));
        assert!(!sent3[3]["text"].as_str().unwrap().contains("Already threaded"));
    }
}
