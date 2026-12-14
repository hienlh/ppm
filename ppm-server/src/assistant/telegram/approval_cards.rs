//! A bound session's approval and question cards, on Telegram, with buttons that answer them (`assistant-telegram-cards.ts`).
//!
//! It is the same card PPM shows, answered through the same `ChatControl::answer_approval` the browser uses, so whichever
//! answer comes first wins and the other is told the card is gone. Every way a card leaves (answered here, in PPM or by the
//! Assistant, the turn ending, a new message) arrives as `ApprovalResolved`, and the Telegram card then loses its buttons and
//! says why. Each card is a new message (an edit would not buzz the phone). Pressing Allow or Deny spends every button of that
//! card. A question card with more than one question, or one question that takes several choices, is asked one question at a
//! time in that same message and answered only by Send on its summary (`question_wizard.rs`). A question that takes typed text
//! has "✏️ Other" too, and a reply to the card answers it in words (`typed_answers.rs`).
//!
//! A press is trusted only through the card it names: the button's code is random and made for one chat, and the card must
//! still be waiting, belong to the group the code was made in and to the session the press names; anything else is a stale or
//! forged button, which drops the group and answers "This card is no longer waiting." The request id and the decision come
//! from the stored code, never from Telegram.
use super::{
    approval_format::*,
    buttons::Codes,
    card_format::{js_space, prefix, visible_length},
    card_reminders::{CardReminders, ReminderRequest},
    cards_desk::{CardsDesk, DeskEntry},
    deciding_input::deciding_input,
    followup_format::{place_link, OPEN_IN_PPM},
    inbound::Action,
    ports::ChatControl,
    question_wizard::{self as wiz, Press, Selection, WizardState, EARLIER_STEP},
    questions as q,
    redact::redact_for_telegram,
    send_queue::{outcome_of, send_message_task, Message, Outcome, SendQueue, SendTaskOptions, Task, EDIT_INTERVAL},
    state::{Kind, Store},
    typed_answers::{self as typed, Armed, ArmedAnswers, TypedMessage, WaitEnded, TYPED_ANSWER_WINDOW_MS},
};
use crate::{assistant::card_actions::answers_by_id_error, notifications::format::{escape_html, truncate_text}};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// Room left under Telegram's 4096 for what a card may grow by.
const CARD_VISIBLE_MAX: usize = 3900;
const CARD_TITLE_MAX: usize = 80;

/// A button on an approval or question card: the request it was made for and what pressing it does.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalPress {
    pub session_id: String,
    pub request_id: String,
    pub press: Press,
}

pub struct Deps {
    pub queue: SendQueue,
    pub codes: Arc<Codes<Action>>,
    /// The chat engine, asked at each answer: until it installs its ports there is none, and the card then reads as stale.
    pub control: Arc<dyn Fn() -> Option<Arc<dyn ChatControl>> + Send + Sync>,
    pub state: Store,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// What the Assistant is called in a card's headline.
    pub name: Arc<dyn Fn() -> String + Send + Sync>,
    /// The time zone saved in the Assistant's settings, for a card's expiry clock.
    pub zone: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// Whether the Assistant's quiet hours are on now.
    pub in_quiet: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Whether the user is at PPM, so a card goes out without a sound unless asked on the phone.
    pub silent: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// The pinned card desk, where every card shown here is listed while it waits.
    pub desk: Option<Arc<CardsDesk>>,
    /// One reminder with a sound when a card sent silently while at PPM is left unanswered.
    pub reminders: Option<Arc<CardReminders>>,
    /// Link that opens the card's chat in PPM (`(project, provider, session_id)`).
    pub chat_link: Option<Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>>,
    /// Why a card was withdrawn when a message reached its chat (TS `withdrawnCardNote`), for its end line and a late press.
    pub withdrawn: Option<WithdrawnNote>,
}

pub type WithdrawnNote = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A card of a chat other than the Assistant's own.
pub struct Relayed {
    pub target_session_id: String,
    pub target_project: String,
    pub target_provider: Option<String>,
    pub target_title: String,
    pub card: Value,
    /// A manager chat's card on a project whose Telegram detail is "title": only this title is shown, and only Deny is
    /// offered, since Allow would approve what the phone was not shown.
    pub title_only: Option<String>,
    /// Called with the message id once the card is on the phone (replies to it are matched by it).
    pub on_sent: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    /// The pinned desk sent the card again at the bottom as `new`: replies to it are matched by it now.
    pub on_moved: Option<Arc<dyn Fn(i64, i64) + Send + Sync>>,
    /// The old message after that move: deleted (true), or left saying the card moved down (false).
    pub on_retired: Option<Arc<dyn Fn(i64, bool) + Send + Sync>>,
    /// A project's manager chat: its turn is stopped on this card, so the headline says so.
    pub manager: bool,
    /// Never silent: the user asked for it on the phone (`/status`).
    pub asked_on_phone: bool,
}

struct How {
    approval_headline: String,
    question_headline: String,
    title_only: Option<String>,
    on_sent: Option<Arc<dyn Fn(i64) + Send + Sync>>,
    on_moved: Option<Arc<dyn Fn(i64, i64) + Send + Sync>>,
    on_retired: Option<Arc<dyn Fn(i64, bool) + Send + Sync>>,
    asked_on_phone: bool,
    project: Option<String>,
    provider: Option<String>,
    chat_title: Option<String>,
}

/// The card's place on the pinned card desk.
pub fn desk_key(request_id: &str) -> String {
    format!("card:{request_id}")
}

fn card_question_parts(card: &Value) -> (bool, Vec<Value>) {
    let is_question = super::super::card_store::truthy(&card["isQuestion"])
        || card["tool"] == "AskUserQuestion";
    if !is_question {
        return (false, vec![]);
    }
    let questions = q::from_wire(&card["questions"])
        .unwrap_or_else(|| q::normalize_claude(&card["input"]));
    (true, questions)
}

fn desk_title(card: &Value, title_only: Option<&str>, chat_title: Option<&str>) -> String {
    if let Some(t) = title_only {
        return t.to_owned();
    }
    let (is_question, questions) = card_question_parts(card);
    let what = if is_question {
        let q0 = questions.first();
        q0.and_then(|q| q["header"].as_str().filter(|s| !s.trim().is_empty()).or_else(|| q["question"].as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("A question")
            .to_owned()
    } else {
        deciding_input(card).title
    };
    let chat = chat_title
        .map(|c| c.split(js_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "))
        .filter(|c| !c.is_empty());
    match chat {
        Some(c) => format!("{c}: {what}"),
        None => what,
    }
}

struct Shown {
    chat_id: String,
    session_id: String,
    request_id: String,
    group: String,
    /// What it says once it is no longer waiting; on a card shown in one step, also what it says until then.
    html: String,
    is_question: bool,
    questions: Vec<Value>,
    /// Choices picked or ticked on a card asked step by step, sent together by Send.
    selection: Selection,
    /// A card asked one question at a time: the step it is on (`questions.len()` is the summary).
    wizard: Option<WizardState>,
    /// The buttons of a card that is not step by step.
    rows: Vec<Value>,
    headline: String,
    message_id: Option<i64>,
    done: bool,
    /// True while an `answer_approval` call is awaiting provider acknowledgement.
    answering: bool,
    /// Why it is no longer waiting, shown under it once it is done.
    end_line: Option<String>,
    /// Its questions are shown whole with buttons, so words typed to it may answer them.
    takes_words: bool,
    /// Inline link line appended to wizard steps when PPM has no public https button URL.
    inline_link: String,
    /// Public https URL button row appended to every step/view when available.
    link_row: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerOutcome {
    Answered,
    Stale,
    Busy,
    Failed,
}

impl Shown {
    /// Its text and buttons as they stand now.
    fn view(&self) -> (String, Vec<Value>) {
        match &self.wizard {
            Some(w) => {
                let mut html = wiz::step_html(&self.questions, w.step, &self.selection, &self.headline);
                if !self.inline_link.is_empty() {
                    html.push_str(&self.inline_link);
                }
                let mut rows = wiz::step_rows(&self.questions, w.step, &self.selection, &w.codes);
                if let Some(lr) = &self.link_row {
                    rows.push(lr.clone());
                }
                (html, rows)
            }
            None => (self.html.clone(), self.rows.clone()),
        }
    }
}

type Card = Arc<Mutex<Shown>>;

fn key_of(chat: &str, request: &str) -> String {
    format!("{chat}|{request}")
}

/// A chat or project name inside a card's headline: plain (the headline is escaped), redacted, short.
fn title_for_card(raw: &str) -> String {
    let flat = raw.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    truncate_text(&redact_for_telegram(if flat.is_empty() { "Untitled" } else { &flat }), CARD_TITLE_MAX)
}

/// The task a pair-limit card offers "Allow until <task> closes" for, as its reference (`ppm/270`).
fn until_task_ref(card: &Value) -> Option<String> {
    let input = &card["input"];
    (card["tool"] == "ppm:session_collab" && input["kind"] == "pair_limit")
        .then(|| input["task"]["ref"].as_str())
        .flatten()
        .filter(|r| !r.is_empty() && r.chars().count() <= 40)
        .map(str::to_owned)
}

fn markup(rows: &[Value]) -> Value {
    json!({"inline_keyboard": rows})
}

fn button(text: &str, data: &str) -> Value {
    json!({"text": text, "callback_data": data})
}

struct Inner {
    deps: Deps,
    cards: Mutex<HashMap<String, Card>>,
    armed: ArmedAnswers,
}

#[derive(Clone)]
pub struct ApprovalCards(Arc<Inner>);

struct Aimed {
    card: Card,
    armed: Option<Arc<Armed>>,
    via_other: bool,
    q: Option<Value>,
}

impl ApprovalCards {
    pub fn new(deps: Deps) -> Self {
        // A wait ends for one of several reasons; the "type your answer" line then says which, so it never claims to wait.
        let queue = deps.queue.clone();
        let armed = ArmedAnswers::new(move |chat, waited, _| close_prompt(&queue, chat, waited));
        Self(Arc::new(Inner { deps, cards: Mutex::default(), armed }))
    }

    /// The cards of one running bridge: the chat engine from the installed ports, the name, zone and quiet hours from `backend`.
    #[cfg(test)]
    pub fn for_backend(queue: SendQueue, codes: Arc<Codes<Action>>, state: Store, backend: Arc<dyn super::backend::Backend>, now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self::for_backend_with(queue, codes, state, backend, now, None, None, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn for_backend_with(
        queue: SendQueue,
        codes: Arc<Codes<Action>>,
        state: Store,
        backend: Arc<dyn super::backend::Backend>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        silent: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        desk: Option<Arc<CardsDesk>>,
        reminders: Option<Arc<CardReminders>>,
        chat_link: Option<Arc<dyn Fn(&str, Option<&str>, &str) -> Option<String> + Send + Sync>>,
        withdrawn: Option<WithdrawnNote>,
    ) -> Self {
        let (name, zone, quiet) = (backend.clone(), backend.clone(), backend);
        Self::new(Deps {
            queue,
            codes,
            control: Arc::new(|| super::ports::get().map(|p| p.control)),
            state,
            now,
            name: Arc::new(move || name.assistant_name()),
            zone: Arc::new(move || zone.assistant_zone()),
            in_quiet: Arc::new(move || quiet.in_quiet_hours()),
            silent,
            desk,
            reminders,
            chat_link,
            withdrawn,
        })
    }

    /// A card of the Assistant's own session.
    pub fn shown(&self, chat: &str, session_id: &str, card: &Value) {
        let name = (self.0.deps.name)();
        self.show(
            chat,
            session_id,
            card,
            How {
                approval_headline: format!("{name} wants to"),
                question_headline: format!("{name} asks"),
                title_only: None,
                on_sent: None,
                on_moved: None,
                on_retired: None,
                asked_on_phone: false,
                project: None,
                provider: None,
                chat_title: None,
            },
        );
    }

    /// Another chat's card, shown here because the user asked to hear about that chat (a watch). Same rules, same buttons;
    /// they answer that chat directly.
    pub fn relayed(&self, chat: &str, r: Relayed) {
        let place = format!("“{}” in {}", title_for_card(&r.target_title), title_for_card(&r.target_project));
        let (approval_headline, question_headline) = if r.manager {
            (format!("Manager chat {place} is stopped, waiting for your decision"), format!("Manager chat {place} is stopped, waiting for your answer"))
        } else {
            (format!("Chat {place} needs your decision"), format!("Chat {place} asks"))
        };
        self.show(
            chat,
            &r.target_session_id,
            &r.card,
            How {
                approval_headline,
                question_headline,
                title_only: r.title_only,
                on_sent: r.on_sent,
                on_moved: r.on_moved,
                on_retired: r.on_retired,
                asked_on_phone: r.asked_on_phone,
                project: Some(r.target_project),
                provider: r.target_provider,
                chat_title: Some(r.target_title),
            },
        );
    }

    /// Whether this chat already shows (or is about to show) that card.
    pub fn is_showing(&self, chat: &str, request_id: &str) -> bool {
        self.0.cards.lock().unwrap().contains_key(&key_of(chat, request_id))
    }

    fn show(&self, chat: &str, session_id: &str, card: &Value, how: How) {
        let inner = &self.0;
        let request_id = card["requestId"].as_str().unwrap_or("").to_owned();
        let key = key_of(chat, &request_id);
        if inner.cards.lock().unwrap().contains_key(&key) {
            return;
        }
        let group = format!("card:{key}");
        let (is_question, questions) = card_question_parts(card);
        let headline = if is_question { how.question_headline.clone() } else { how.approval_headline.clone() };
        let mint = |press: Press| inner.deps.codes.mint(chat, &group, Action::Approval(ApprovalPress { session_id: session_id.to_owned(), request_id: request_id.clone(), press }));
        let mut shown = Shown {
            chat_id: chat.to_owned(),
            session_id: session_id.to_owned(),
            request_id: request_id.clone(),
            group: group.clone(),
            html: String::new(),
            is_question,
            questions: questions.clone(),
            selection: Selection::new(),
            wizard: None,
            rows: vec![],
            headline: headline.clone(),
            message_id: None,
            done: false,
            answering: false,
            end_line: None,
            takes_words: false,
            inline_link: String::new(),
            link_row: None,
        };
        if let Some(title) = &how.title_only {
            // The project keeps its details off the phone: the title, and nothing that acts on the rest.
            shown.html = format!("{} <b>{}</b>\n<b>{}</b>", if is_question { "❓" } else { "🔐" }, escape_html(&headline), escape_html(&title_for_card(title)));
            if !is_question {
                shown.rows = vec![Value::Array(vec![button("Deny", &mint(Press::op("deny")))])];
            }
        } else if is_question {
            let too_long = format!("❓ <b>{}</b>\nThis question is too long to show here — answer it in PPM.", escape_html(&headline));
            let answerable = !questions.is_empty() && !questions.iter().any(needs_ppm);
            if answerable && wiz::asks_step_by_step(&questions) {
                if wiz::worst_case_steps(&questions, &headline).iter().any(|h| visible_length(h) > CARD_VISIBLE_MAX) {
                    shown.html = too_long;
                } else {
                    let codes = wiz::mint_codes(&questions, &mint);
                    shown.wizard = Some(WizardState { step: 0, codes });
                    shown.html = wiz::list_html(&questions, &headline);
                    if visible_length(&shown.html) > CARD_VISIBLE_MAX {
                        shown.html = format!("❓ <b>{}</b>", escape_html(&headline));
                    }
                    shown.takes_words = true;
                }
            } else {
                // One question, one choice, or a question only PPM can take, shown whole with no buttons.
                shown.html = format_question_card(&questions, &headline, answerable);
                if visible_length(&shown.html) > CARD_VISIBLE_MAX {
                    shown.html = too_long;
                } else if answerable {
                    let only = &questions[0];
                    // A button per option answers it at once, and "✏️ Other" takes the user's next message as the answer.
                    let mut rows: Vec<Value> = q::options(only)
                        .iter()
                        .map(|o| {
                            let press = Press { op: "pick".into(), question_id: Some(q::id(only).to_owned()), option: Some(q::label(o).to_owned()), step: None };
                            Value::Array(vec![button(&wiz::button_label(q::label(o)), &mint(press))])
                        })
                        .collect();
                    if q::allows_free_text(only) {
                        rows.push(Value::Array(vec![button(other_button_label(only), &mint(Press { op: "other".into(), question_id: Some(q::id(only).to_owned()), ..Press::default() }))]));
                    }
                    shown.rows = rows;
                    shown.takes_words = true;
                }
            }
        } else {
            // The deciding part is capped well under Telegram's limit, so the card always fits.
            let formatted = format_approval_card(card, &headline);
            shown.html = formatted.html;
            // "Allow, and approve this kind next time": PPM works the kind out from the request itself; the button only says
            // which card was pressed. Offered only where Allow is.
            let remember = card["remember"]["label"].as_str().filter(|_| formatted.allow);
            if let Some(label) = remember {
                shown.html += &format!("\n\n{}", remember_line(label, card["remember"]["suggest"] == true));
            }
            let mut buttons = vec![];
            if formatted.allow {
                buttons.push(button("Allow", &mint(Press::op("allow"))));
            }
            buttons.push(button("Deny", &mint(Press::op("deny"))));
            shown.rows = vec![Value::Array(buttons)];
            // Two chats at their limit of automatic messages while they work on one task: the user can let them run until
            // that task closes, as in PPM.
            if let Some(reference) = until_task_ref(card).filter(|_| formatted.allow) {
                shown.rows.push(Value::Array(vec![button(&format!("Allow until {reference} closes"), &mint(Press::op("allow_task")))]));
            }
            if remember.is_some() {
                shown.rows.push(Value::Array(vec![button("Allow & remember", &mint(Press::op("allow_remember")))]));
            }
        }
        // A card that gives up by itself says when, worked out as it goes out (it may have waited in quiet hours).
        if let Some(at) = card["expiresAt"].as_i64().filter(|a| *a != 0) {
            shown.html += &format!("\n\n{}", expiry_line(at, (inner.deps.now)(), (inner.deps.zone)().as_deref()));
        }
        let mut fallback_html = None;
        let mut link_url: Option<String> = None;
        if let Some(ref link_fn) = inner.deps.chat_link {
            let link_project = how.project.as_deref().unwrap_or(crate::assistant::sessions::PROJECT);
            if let Some(url) = link_fn(link_project, how.provider.as_deref(), session_id).filter(|u| !u.is_empty()) {
                link_url = Some(url.clone());
                let placed = place_link(&url, OPEN_IN_PPM);
                if let Some(inline) = placed.inline {
                    let suffix = format!("\n\n{inline}");
                    shown.html.push_str(&suffix);
                    shown.inline_link = suffix;
                } else if let Some((text, addr)) = placed.button {
                    let row = json!([{"text": text, "url": addr}]);
                    shown.rows.push(row.clone());
                    shown.link_row = Some(row);
                    fallback_html = Some(format!("{}\n\n{}: {}", shown.view().0, escape_html(&text), escape_html(&addr)));
                }
            }
        }
        let d_title = desk_title(card, how.title_only.as_deref(), how.chat_title.as_deref());
        let d_answers: Vec<String> = if is_question && questions.len() == 1 && how.title_only.is_none() {
            q::options(&questions[0]).iter().map(|o| q::label(o).to_owned()).collect()
        } else {
            vec![]
        };
        let d_project = how.project.clone();
        let rem_headline = shown.headline.clone();
        let (first_html, first_rows) = shown.view();
        let card: Card = Arc::new(Mutex::new(shown));
        inner.cards.lock().unwrap().insert(key.clone(), card.clone());

        let mut opts = SendTaskOptions::new("approval card");
        if let Some(ref silent) = inner.deps.silent {
            let s_fn = silent.clone();
            let asked = how.asked_on_phone;
            opts.silent = Some(Arc::new(move || !asked && s_fn()));
        }
        let (me, c, chat_s, on_sent, req_s, group_sent, key_sent) =
            (self.clone(), card.clone(), chat.to_owned(), how.on_sent.clone(), request_id.clone(), group.clone(), key.clone());
        let (on_moved, on_retired) = (how.on_moved.clone(), how.on_retired.clone());
        opts.on_sent = Some(Arc::new(move |message_id, was_silent| {
            super::recent_sent::record_approval(&chat_s, message_id, &rem_headline);
            let (done, moved, is_q) = {
                let mut s = c.lock().unwrap();
                s.message_id = Some(message_id);
                (s.done, s.wizard.is_some() && (s.wizard.as_ref().is_some_and(|w| w.step > 0) || !s.selection.is_empty()), s.is_question)
            };
            // Every card here waits on a decision: sent silently, it gets one reminder if nobody answers.
            if was_silent {
                if let Some(ref rem) = me.0.deps.reminders {
                    let (me_r, c_r, k_r) = (me.clone(), c.clone(), key_sent.clone());
                    rem.schedule(ReminderRequest {
                        chat_id: chat_s.clone(),
                        message_id,
                        still_waiting: Arc::new(move || {
                            !c_r.lock().unwrap().done
                                && me_r.0.cards.lock().unwrap().get(&k_r).is_some_and(|x| Arc::ptr_eq(x, &c_r))
                        }),
                        label: "approval card".into(),
                        project: None,
                        title: Some(rem_headline.clone()),
                        url: link_url.clone(),
                    });
                }
            }
            if let Some(f) = &on_sent {
                f(message_id);
            }
            if done {
                me.finish(&c);
            } else {
                me.0.deps.state.add(&chat_s, Kind::Cards, message_id);
                if let Some(desk) = &me.0.deps.desk {
                    let (me_w, c_w, k_w) = (me.clone(), c.clone(), key_sent.clone());
                    let c_v = c.clone();
                    // Sent again at the bottom of the chat: every later edit, end line and reply uses the new message.
                    let (me_m, c_m, chat_m, on_moved) = (me.clone(), c.clone(), chat_s.clone(), on_moved.clone());
                    let moved: Arc<dyn Fn(i64, i64) + Send + Sync> = Arc::new(move |old_id, new_id| {
                        c_m.lock().unwrap().message_id = Some(new_id);
                        me_m.0.deps.state.add(&chat_m, Kind::Cards, new_id);
                        if let Some(rem) = &me_m.0.deps.reminders {
                            rem.moved(&chat_m, old_id, new_id);
                        }
                        if let Some(f) = &on_moved {
                            f(old_id, new_id);
                        }
                    });
                    // The old message leaves the saved list only once it is gone or has no buttons left:
                    // a restart in between still clears its buttons.
                    let (me_r, chat_r, on_retired) = (me.clone(), chat_s.clone(), on_retired.clone());
                    let retired: Arc<dyn Fn(i64, bool) + Send + Sync> = Arc::new(move |old_id, deleted| {
                        me_r.0.deps.state.remove(&chat_r, Kind::Cards, old_id);
                        if let Some(f) = &on_retired {
                            f(old_id, deleted);
                        }
                    });
                    desk.put(
                        &chat_s,
                        DeskEntry {
                            key: desk_key(&req_s),
                            icon: if is_q { "❓" } else { "🔐" }.into(),
                            project: d_project.clone(),
                            title: d_title.clone(),
                            since: (me.0.deps.now)(),
                            urgent: false,
                            report: false,
                            message_id: Some(message_id),
                            still_waiting: Arc::new(move || {
                                !c_w.lock().unwrap().done
                                    && me_w.0.cards.lock().unwrap().get(&k_w).is_some_and(|x| Arc::ptr_eq(x, &c_w))
                            }),
                            view: Arc::new(move || Some(c_v.lock().unwrap().view())),
                            groups: vec![group_sent.clone()],
                            answers: d_answers.clone(),
                            moved: Some(moved),
                            retired: Some(retired),
                        },
                    );
                }
                // Pressed on before Telegram said the message was there: it still shows the first step.
                if moved {
                    me.redraw(&c);
                }
            }
        }));
        let (me, group_s, key_s, chat_drop, req_drop) = (self.clone(), group.clone(), key.clone(), chat.to_owned(), request_id);
        opts.on_dropped = Some(Arc::new(move |_| {
            me.0.cards.lock().unwrap().remove(&key_s);
            me.0.deps.codes.drop_group(&group_s);
            if let Some(desk) = &me.0.deps.desk {
                desk.remove(&chat_drop, &desk_key(&req_drop));
            }
        }));
        let sent_markup = (!first_rows.is_empty()).then(|| markup(&first_rows));
        inner.deps.queue.enqueue(chat, send_message_task(&inner.deps.queue, chat, Message { html: first_html, markup: sent_markup, fallback_html, reply_to: None }, opts));
    }

    /// A card left (answered anywhere, or its turn moved on): its buttons go and it says why.
    pub fn resolved(&self, request_id: &str, approved: bool, reason: &str, by: Option<&str>, answers: Option<&Value>) {
        let cards: Vec<Card> = self.0.cards.lock().unwrap().values().cloned().collect();
        for card in cards {
            let expired = {
                let mut s = card.lock().unwrap();
                if s.request_id != request_id || s.done {
                    continue;
                }
                s.done = true;
                let resolved = json!({"approved": approved, "reason": reason, "by": by, "answers": answers.map(|a| ordered_answers(a, &s.questions))});
                s.end_line = Some(match self.withdrawn_note(request_id) {
                    Some(note) => format!("<i>{}</i>", escape_html(&note)),
                    None => resolution_line(&resolved, s.is_question),
                });
                self.0.deps.codes.drop_group(&s.group);
                reason == "expired"
            };
            self.finish(&card);
            if expired {
                self.say_expired(&card);
            }
        }
    }

    /// One line under a card that ran out: an edit does not buzz the phone, and the user should learn that what they were
    /// asked about did not happen. Not in quiet hours, like any other reminder.
    fn say_expired(&self, card: &Card) {
        let (chat, message_id, headline) = {
            let s = card.lock().unwrap();
            (s.chat_id.clone(), s.message_id, s.headline.clone())
        };
        let Some(message_id) = message_id else { return };
        if (self.0.deps.in_quiet)() {
            return;
        }
        let queue = &self.0.deps.queue;
        queue.enqueue(&chat, send_message_task(queue, &chat, Message { html: expired_notice_html(&headline), markup: None, fallback_html: None, reply_to: Some(message_id) }, SendTaskOptions::new("card expired")));
    }

    pub fn forget_chat(&self, chat: &str) {
        self.0.cards.lock().unwrap().retain(|_, c| c.lock().unwrap().chat_id != chat);
        self.0.armed.forget(chat);
    }

    /// The chat's next message is meant for something else now: it stops waiting for a typed answer.
    pub fn stop_typed(&self, chat: &str) {
        self.0.armed.end(chat, WaitEnded::Elsewhere);
    }

    fn get(&self, chat: &str, request_id: &str) -> Option<Card> {
        self.0.cards.lock().unwrap().get(&key_of(chat, request_id)).cloned()
    }

    fn withdrawn_note(&self, request_id: &str) -> Option<String> {
        self.0.deps.withdrawn.as_ref().and_then(|f| f(request_id))
    }

    /// The toast for a press on a card that no longer waits: why it was withdrawn, when it was.
    fn stale_toast(&self, request_id: &str) -> String {
        match self.withdrawn_note(request_id) {
            Some(note) => note.chars().take(190).collect(),
            None => "This card is no longer waiting.".into(),
        }
    }

    /// A press on a card button. Returns what to tell the user in the toast.
    pub async fn press(&self, chat: &str, p: &ApprovalPress, group: &str) -> String {
        let deps = &self.0.deps;
        let card = self.get(chat, &p.request_id).filter(|c| {
            let s = c.lock().unwrap();
            !s.done && s.group == group && s.session_id == p.session_id
        });
        let Some(card) = card else {
            deps.codes.drop_group(group);
            return self.stale_toast(&p.request_id);
        };
        let op = p.press.op.as_str();
        let key = key_of(chat, &p.request_id);
        if op == "other" {
            return self.arm_other(&card, p.press.question_id.as_deref());
        }
        if op == "other_cancel" {
            let armed = self.0.armed.get(chat, (deps.now)());
            if armed.is_none_or(|a| a.card_key != key) {
                return "Not waiting for an answer to this card.".into();
            }
            self.0.armed.end(chat, WaitEnded::Cancelled);
            return WaitEnded::Cancelled.text().into();
        }
        let (has_wizard, wizard_step, n_questions) = {
            let s = card.lock().unwrap();
            (s.wizard.is_some(), s.wizard.as_ref().map(|w| w.step), s.questions.len())
        };
        // Any other button on the card (a choice, Back, Next, Send) ends a wait for words to it: the next message must not
        // answer a question the user has just answered, or left, with a button.
        self.0.armed.end_card(&key, if has_wizard && op != "send" { WaitEnded::Moved } else { WaitEnded::Ended });
        if has_wizard && !["send", "allow", "allow_remember", "allow_task", "deny"].contains(&op) {
            return self.step(&card, &p.press);
        }
        if ["toggle", "next", "back"].contains(&op) {
            return "This button is no longer valid.".into();
        }
        if op == "send" && wizard_step != Some(n_questions) {
            if has_wizard {
                self.redraw(&card);
            }
            return EARLIER_STEP.into();
        }
        let answer = match op {
            "allow" | "deny" => json!({"approved": op == "allow"}),
            "allow_remember" => json!({"approved": true, "remember": true}),
            "allow_task" => json!({"approved": true, "untilTaskCloses": true}),
            _ => {
                let (questions, selection) = {
                    let s = card.lock().unwrap();
                    (s.questions.clone(), s.selection.clone())
                };
                let by_id = match (op, &p.press.question_id, &p.press.option) {
                    ("pick", Some(qid), Some(option)) => json!({ qid.as_str(): [option] }),
                    _ => json!(selection),
                };
                if let Some(error) = answers_by_id_error(&questions, &by_id, true) {
                    return prefix(&error, 180).to_owned();
                }
                json!({"approved": true, "answersById": by_id})
            }
        };
        match self.answer(&card, &answer, WaitEnded::Ended).await {
            AnswerOutcome::Stale => return self.stale_toast(&p.request_id),
            AnswerOutcome::Busy => return "Already sending an answer for this request.".into(),
            AnswerOutcome::Failed => return "Could not deliver the answer to the chat. Please try again.".into(),
            AnswerOutcome::Answered => {}
        }
        match op {
            "deny" => "Denied.",
            "allow" => "Allowed.",
            "allow_remember" => "Allowed. PPM will approve this kind by itself from now on.",
            "allow_task" => "Allowed until the task closes.",
            _ => "Answer sent.",
        }
        .into()
    }

    /// Answers the chat the card waits on, awaiting provider acknowledgement:
    /// - `Answered`: drops button codes and ends the armed prompt with `answered_why` (`ApprovalResolved` closes the card).
    /// - `Stale` (also `answered_elsewhere`: another answer was taken first): drops button codes and closes the card with
    ///   "No longer waiting.".
    /// - `Busy`: another caller's answer is already in flight; keeps button codes and the card open.
    /// - `Failed`: keeps button codes and the card open so the user is told delivery failed and can retry.
    ///
    /// The whole answer, from marking the card `answering` to clearing it, runs in a task of its own that this only
    /// awaits: a press or typed answer dropped mid-way (its update handler cancelled) leaves no card busy for good.
    async fn answer(&self, card: &Card, answer: &Value, answered_why: WaitEnded) -> AnswerOutcome {
        let (this, owned, answer) = (self.clone(), card.clone(), answer.clone());
        match tokio::spawn(async move { this.answer_owned(&owned, &answer, answered_why).await }).await {
            Ok(outcome) => outcome,
            // Only a panic or a runtime shutting down ends that task early: tell the user it did not go through.
            Err(_) => {
                card.lock().unwrap().answering = false;
                AnswerOutcome::Failed
            }
        }
    }

    async fn answer_owned(&self, card: &Card, answer: &Value, answered_why: WaitEnded) -> AnswerOutcome {
        let (chat, request, session, group) = {
            let mut s = card.lock().unwrap();
            if s.done {
                return AnswerOutcome::Stale;
            }
            if s.answering {
                return AnswerOutcome::Busy;
            }
            s.answering = true;
            (s.chat_id.clone(), s.request_id.clone(), s.session_id.clone(), s.group.clone())
        };
        let control = (self.0.deps.control)();
        let result = match control {
            Some(c) => c.answer_approval(&session, &request, answer, "telegram").await,
            None => None,
        };
        match result.as_deref() {
            Some("answered") => {
                // Answered from this Telegram chat: a manager's `open_for_user` sends its link here.
                crate::assistant::user_devices::DEVICES.note(
                    &session,
                    crate::assistant::user_devices::UserDevice::Telegram { chat_id: chat.clone(), at: jiff::Timestamp::now().as_millisecond() },
                );
                self.0.deps.codes.drop_group(&group);
                self.0.armed.end_card(&key_of(&chat, &request), answered_why);
                card.lock().unwrap().answering = false;
                AnswerOutcome::Answered
            }
            Some("busy") => {
                card.lock().unwrap().answering = false;
                AnswerOutcome::Busy
            }
            Some("failed") => {
                card.lock().unwrap().answering = false;
                AnswerOutcome::Failed
            }
            _ => {
                self.0.deps.codes.drop_group(&group);
                self.0.armed.end_card(&key_of(&chat, &request), WaitEnded::Ended);
                let mut s = card.lock().unwrap();
                s.answering = false;
                if !s.done {
                    s.done = true;
                    s.end_line = Some(match self.withdrawn_note(&request) {
                        Some(note) => format!("<i>{}</i>", escape_html(&note)),
                        None => "<i>No longer waiting.</i>".into(),
                    });
                    drop(s);
                    self.finish(card);
                }
                AnswerOutcome::Stale
            }
        }
    }

    /// "✏️ Other" on a question: the chat's next message answers it. Says so on a line of its own, under the card, with Cancel.
    /// On a card asked step by step only the question on screen can be armed.
    fn arm_other(&self, card: &Card, question_id: Option<&str>) -> String {
        let deps = &self.0.deps;
        let (chat, request, group, session, message_id, question, wrong_step) = {
            let s = card.lock().unwrap();
            let question = s.questions.iter().find(|x| Some(q::id(x)) == question_id).cloned();
            let wrong = match (&s.wizard, &question) {
                (Some(w), Some(question)) => s.questions.get(w.step).is_none_or(|on_screen| q::id(on_screen) != q::id(question)),
                _ => false,
            };
            let usable = question.as_ref().is_some_and(|x| s.takes_words && q::allows_free_text(x) && !needs_ppm(x));
            (s.chat_id.clone(), s.request_id.clone(), s.group.clone(), s.session_id.clone(), s.message_id, question.filter(|_| usable), wrong)
        };
        let Some(question) = question else { return "This button is no longer valid.".into() };
        if wrong_step {
            self.redraw(card);
            return EARLIER_STEP.into();
        }
        deps.codes.touch_group(&group);
        let now = (deps.now)();
        let armed = self.0.armed.arm(&chat, Armed::new(key_of(&chat, &request), q::id(&question).to_owned(), now + TYPED_ANSWER_WINDOW_MS, typed::prompt_head(&question)), now);
        let cancel = deps.codes.mint(&chat, &group, Action::Approval(ApprovalPress { session_id: session, request_id: request, press: Press { op: "other_cancel".into(), question_id: Some(q::id(&question).to_owned()), ..Press::default() } }));
        let mut opts = SendTaskOptions::new("typed answer prompt");
        let (queue, chat_s) = (deps.queue.clone(), chat.clone());
        opts.on_sent = Some(Arc::new(move |id, _| {
            armed.set_prompt_message_id(id);
            // The wait ended while the line was on its way: it says so at once.
            if armed.ended_why().is_some() {
                close_prompt(&queue, &chat_s, &armed);
            }
        }));
        deps.queue.enqueue(&chat, send_message_task(&deps.queue, &chat, Message { html: typed::prompt_html(&question), markup: Some(markup(&[Value::Array(vec![button("Cancel", &cancel)])])), fallback_html: None, reply_to: message_id }, opts));
        "Type your answer and send it.".into()
    }

    /// A message that may be words for a question card: a reply to the card (or to its "type your answer" line), or the next
    /// message after Other. Returns what to tell the user when the card took it (or refused it), and `None` when it is not for
    /// a card here: the message then goes on as usual.
    ///
    /// A plain reply the card cannot take as the answer (a photo, a question taking choices only, a card shown without buttons,
    /// the summary of a card asked step by step) is left alone. Only after Other is a message refused here.
    pub async fn typed(&self, chat: &str, m: &TypedMessage) -> Option<String> {
        if m.not_the_users {
            return None;
        }
        let Aimed { card, armed, via_other, q: question } = self.aimed_card(chat, m.reply_to_message_id)?;
        let text = m.text.trim_matches(js_space);
        if !via_other {
            if m.has_photo || text.is_empty() || !self.takes_plain_reply(&card, question.as_ref()) {
                return None;
            }
        } else {
            if m.has_photo {
                return Some("Send your answer as text, without a photo or file.".into());
            }
            if text.is_empty() {
                return Some("Send your answer as text.".into());
            }
        }
        let group = card.lock().unwrap().group.clone();
        if card.lock().unwrap().wizard.is_some() {
            self.0.deps.codes.touch_group(&group);
            let asked = armed.as_ref().filter(|_| via_other).map(|a| a.question_id.clone());
            let r = {
                let mut s = card.lock().unwrap();
                let s = &mut *s;
                wiz::apply_typed(&s.questions, s.wizard.as_mut().unwrap(), &mut s.selection, asked.as_deref(), text)
            };
            if via_other {
                self.0.armed.end(chat, if r.taken { WaitEnded::Answered } else { WaitEnded::Moved });
            }
            if r.redraw {
                self.redraw(&card);
            }
            return Some(escape_html(&r.toast));
        }
        let question = question?;
        let by_id = json!({ q::id(&question): [text] });
        let questions = card.lock().unwrap().questions.clone();
        if let Some(error) = answers_by_id_error(&questions, &by_id, true) {
            return Some(escape_html(prefix(&error, 180)));
        }
        let why = if via_other { WaitEnded::Answered } else { WaitEnded::Ended };
        match self.answer(&card, &json!({"approved": true, "answersById": by_id}), why).await {
            AnswerOutcome::Answered => Some(typed::answer_sent_html(text)),
            AnswerOutcome::Stale => Some("This card is no longer waiting.".into()),
            AnswerOutcome::Busy => Some("Already sending an answer for this request.".into()),
            AnswerOutcome::Failed => Some("Could not deliver the answer to the chat. Please try again.".into()),
        }
    }

    /// Whether words in a message arriving now (a reply to `reply_to`, or the next message after Other) would be taken by a
    /// question card: what `typed` would answer for a text message, without answering anything. A voice message asks before it
    /// is read, so its transcript goes where typed words would have gone.
    pub fn wants_words(&self, chat: &str, reply_to: Option<i64>) -> bool {
        self.aimed_card(chat, reply_to).is_some_and(|a| a.via_other || self.takes_plain_reply(&a.card, a.q.as_ref()))
    }

    /// A card that takes words as a plain reply: its question on screen asks for free text PPM need not handle.
    fn takes_plain_reply(&self, card: &Card, question: Option<&Value>) -> bool {
        card.lock().unwrap().takes_words && question.is_some_and(|x| q::allows_free_text(x) && !needs_ppm(x))
    }

    /// The question card a message is for: the one it replies to (or whose "type your answer" line it replies to), else the one
    /// the chat pressed Other on. A card found already done ends its wait.
    fn aimed_card(&self, chat: &str, reply_to: Option<i64>) -> Option<Aimed> {
        let armed = self.0.armed.get(chat, (self.0.deps.now)());
        let all: Vec<Card> = self.0.cards.lock().unwrap().values().cloned().collect();
        let card: Option<Card> = match reply_to {
            Some(to) => all.into_iter().find(|c| {
                let s = c.lock().unwrap();
                s.chat_id == chat
                    && s.is_question
                    && !s.done
                    && (s.message_id == Some(to) || armed.as_ref().is_some_and(|a| a.card_key == key_of(&s.chat_id, &s.request_id) && a.prompt_message_id() == Some(to)))
            }),
            None => armed.as_ref().and_then(|a| self.0.cards.lock().unwrap().get(&a.card_key).cloned()),
        };
        let Some(card) = card else { return None };
        let (done, key, question) = {
            let s = card.lock().unwrap();
            let on_screen = match &s.wizard {
                Some(w) => s.questions.get(w.step),
                None => s.questions.first(),
            };
            (s.done, key_of(&s.chat_id, &s.request_id), on_screen.cloned())
        };
        if done {
            self.0.armed.end_card(&key, WaitEnded::Ended);
            return None;
        }
        let via_other = armed.as_ref().is_some_and(|a| a.card_key == key);
        Some(Aimed { card, armed, via_other, q: question })
    }

    /// A press on a step-by-step card that does not answer it: records a choice or moves between questions, then redraws the
    /// message, also after a press left over from another step, which changes nothing but says the message is behind the card.
    fn step(&self, card: &Card, press: &Press) -> String {
        let (toast, redraw) = {
            let mut s = card.lock().unwrap();
            // A card in use keeps its buttons longest when the code store is full.
            self.0.deps.codes.touch_group(&s.group);
            let s = &mut *s;
            wiz::apply_press(&s.questions, s.wizard.as_mut().unwrap(), &mut s.selection, press)
        };
        if redraw {
            self.redraw(card);
        }
        toast
    }

    /// Edits the card's message to its current step. Queued under one key per card, so presses faster than Telegram takes edits
    /// become one edit, drawn from the card as it is when it runs.
    fn redraw(&self, card: &Card) {
        let (chat, message_id, group) = {
            let s = card.lock().unwrap();
            (s.chat_id.clone(), s.message_id, s.group.clone())
        };
        let Some(message_id) = message_id else { return };
        if let Some(desk) = &self.0.deps.desk {
            desk.changed(&chat, false, false);
        }
        let attempts = Arc::new(Mutex::new(0u32));
        let (c, me) = (card.clone(), self.clone());
        let chat_run = chat.clone();
        let run = Arc::new(move |client: Arc<super::client::Client>| {
            let (c, attempts, chat) = (c.clone(), attempts.clone(), chat_run.clone());
            Box::pin(async move {
                // Read when it runs: the pinned desk may have moved the card to a new message meanwhile.
                let (done, html, rows, message_id) = {
                    let s = c.lock().unwrap();
                    let (html, rows) = s.view();
                    (s.done, html, rows, s.message_id.unwrap_or(message_id))
                };
                if done {
                    return Outcome::Done;
                }
                let n = {
                    let mut a = attempts.lock().unwrap();
                    *a += 1;
                    *a
                };
                match client.edit_message_text(&chat, message_id, &html, Some(&markup(&rows)), false).await {
                    Ok(Some(())) => Outcome::Done,
                    Ok(None) => Outcome::Retry { after: EDIT_INTERVAL, why: "edit spacing".into() },
                    Err(f) => outcome_of(&Err(f), n),
                }
            }) as super::ports::BoxFut<Outcome>
        });
        // Refused for good, or failing past the deadline: buttons that no longer match what the message says would only answer
        // "from an earlier step", so the card ends here instead.
        let on_dropped: Arc<dyn Fn(&str) + Send + Sync> = {
            let c = card.clone();
            Arc::new(move |_| me.give_up(&c))
        };
        self.0.deps.queue.enqueue(&chat, Task { key: Some(format!("step:{group}")), final_: true, label: "question step".into(), run, on_dropped: Some(on_dropped) });
    }

    /// Ends a card on Telegram that cannot be kept up to date there; it still waits in PPM.
    fn give_up(&self, card: &Card) {
        {
            let mut s = card.lock().unwrap();
            if s.done {
                return;
            }
            s.done = true;
            s.end_line = Some("<i>This card could not be updated here — answer it in PPM.</i>".into());
            self.0.deps.codes.drop_group(&s.group);
        }
        self.finish(card);
    }

    /// Takes the card's buttons away and says why it is no longer waiting (once it was sent).
    fn finish(&self, card: &Card) {
        let (chat, request, message_id, html) = {
            let s = card.lock().unwrap();
            (s.chat_id.clone(), s.request_id.clone(), s.message_id, match &s.end_line { Some(end) => format!("{}\n\n{end}", s.html), None => s.html.clone() })
        };
        let key = key_of(&chat, &request);
        self.0.armed.end_card(&key, WaitEnded::Ended);
        if let Some(desk) = &self.0.deps.desk {
            desk.remove(&chat, &desk_key(&request));
        }
        let Some(message_id) = message_id else { return };
        self.0.cards.lock().unwrap().remove(&key);
        let (attempts, state, chat_run) = (Arc::new(Mutex::new(0u32)), self.0.deps.state.clone(), chat.clone());
        let run = Arc::new(move |client: Arc<super::client::Client>| {
            let (attempts, state, chat, html) = (attempts.clone(), state.clone(), chat_run.clone(), html.clone());
            Box::pin(async move {
                let n = {
                    let mut a = attempts.lock().unwrap();
                    *a += 1;
                    *a
                };
                // An edit without a keyboard takes the buttons away.
                match client.edit_message_text(&chat, message_id, &html, None, true).await {
                    Ok(_) => {
                        state.remove(&chat, Kind::Cards, message_id);
                        Outcome::Done
                    }
                    Err(f) => outcome_of(&Err(f), n),
                }
            }) as super::ports::BoxFut<Outcome>
        });
        self.0.deps.queue.enqueue(&chat, Task { key: None, final_: true, label: "card result".into(), run, on_dropped: None });
    }
}

/// Edits a "type your answer" line whose wait ended: the question stays, Cancel goes, a line says why.
fn close_prompt(queue: &SendQueue, chat: &str, waited: &Armed) {
    let (Some(message_id), Some(why)) = (waited.prompt_message_id(), waited.ended_why()) else { return };
    let html = typed::prompt_ended_html(&waited.prompt_head, why);
    let attempts = Arc::new(Mutex::new(0u32));
    let chat_run = chat.to_owned();
    let run = Arc::new(move |client: Arc<super::client::Client>| {
        let (attempts, chat, html) = (attempts.clone(), chat_run.clone(), html.clone());
        Box::pin(async move {
            let n = {
                let mut a = attempts.lock().unwrap();
                *a += 1;
                *a
            };
            match client.edit_message_text(&chat, message_id, &html, None, true).await {
                Ok(_) => Outcome::Done,
                Err(f) => outcome_of(&Err(f), n),
            }
        }) as super::ports::BoxFut<Outcome>
    });
    queue.enqueue(chat, Task { key: None, final_: true, label: "typed answer prompt ended".into(), run, on_dropped: None });
}

/// A question card's answers in question order, as the cards list them. Claude's shape is keyed by the question's text, Codex's
/// by its id; anything else keeps the order it arrives in (the JSON map keeps keys sorted).
fn ordered_answers(answers: &Value, questions: &[Value]) -> Value {
    let Some(map) = answers.as_object() else { return answers.clone() };
    let mut out = vec![];
    let mut used: Vec<&str> = vec![];
    for question in questions {
        for key in [q::question(question), q::id(question)] {
            if let Some(v) = map.get(key).filter(|_| !used.contains(&key)) {
                out.push(v.clone());
                used.push(key);
                break;
            }
        }
    }
    out.extend(map.iter().filter(|(k, _)| !used.contains(&k.as_str())).map(|(_, v)| v.clone()));
    Value::Array(out)
}

#[cfg(test)]
mod tests {
    use super::super::{
        buttons::Take,
        client::fake::*,
        ports::{BoxFut, Delivery, SendRequest},
        send_queue::Options,
        state::State,
    };
    use super::*;
    use std::{sync::atomic::{AtomicI64, Ordering}, time::Duration};

    const T0: i64 = 1_700_000_000_000;

    #[derive(Default)]
    struct Control {
        answered: Mutex<Vec<(String, String, Value, String)>>,
        result: Mutex<Option<String>>,
        /// When set, each answer waits for a permit before it returns.
        gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    }
    impl ChatControl for Control {
        fn send_user_message(&self, _: SendRequest) -> BoxFut<Result<Delivery, String>> {
            Box::pin(async { Ok(Delivery::Started) })
        }
        fn cancel_turn(&self, _: &str, _: &'static str) -> BoxFut<bool> {
            Box::pin(async { false })
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn answer_approval(&self, session_id: &str, request_id: &str, answer: &Value, by: &'static str) -> BoxFut<Option<String>> {
            self.answered.lock().unwrap().push((session_id.into(), request_id.into(), answer.clone(), by.into()));
            let out = self.result.lock().unwrap().clone();
            let gate = self.gate.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                out
            })
        }
    }

    struct Rig {
        fake: Arc<Fake>,
        queue: SendQueue,
        cards: ApprovalCards,
        codes: Arc<Codes<Action>>,
        control: Arc<Control>,
        now: Arc<AtomicI64>,
        quiet: Arc<Mutex<bool>>,
        /// `false`: the chat engine has installed no ports.
        engine: Arc<Mutex<bool>>,
        /// Why a card was withdrawn, by request id (`chat::card_withdrawal`).
        notes: Arc<Mutex<std::collections::HashMap<String, String>>>,
    }

    fn rig() -> Rig {
        let fake = Fake::new();
        let queue = SendQueue::new(Arc::new(unthrottled(&fake)), Options { can_send: Arc::new(|_| true), scale: |_| Duration::ZERO });
        let now = Arc::new(AtomicI64::new(T0));
        let clock = now.clone();
        let codes = Arc::new(Codes::new(Arc::new({
            let now = now.clone();
            move || now.load(Ordering::Relaxed)
        })));
        let control = Arc::new(Control { result: Mutex::new(Some("answered".into())), ..Default::default() });
        let (quiet, engine) = (Arc::new(Mutex::new(false)), Arc::new(Mutex::new(true)));
        let notes: Arc<Mutex<std::collections::HashMap<String, String>>> = Default::default();
        let cards = ApprovalCards::new(Deps {
            queue: queue.clone(),
            codes: codes.clone(),
            control: Arc::new({
                let (control, engine) = (control.clone(), engine.clone());
                move || (*engine.lock().unwrap()).then(|| control.clone() as Arc<dyn ChatControl>)
            }),
            state: Store::new(State::default(), Arc::new(|_| {})),
            now: Arc::new(move || clock.load(Ordering::Relaxed)),
            name: Arc::new(|| "PPM Assistant".into()),
            zone: Arc::new(|| Some("UTC".into())),
            in_quiet: Arc::new({
                let quiet = quiet.clone();
                move || *quiet.lock().unwrap()
            }),
            silent: None,
            desk: None,
            reminders: None,
            chat_link: None,
            withdrawn: Some(Arc::new({
                let notes = notes.clone();
                move |id: &str| notes.lock().unwrap().get(id).cloned()
            })),
        });
        Rig { fake, queue, cards, codes, control, now, quiet, engine, notes }
    }

    fn bash(id: &str, command: &str) -> Value {
        json!({"requestId": id, "tool": "Bash", "input": {"command": command}, "isQuestion": false})
    }
    fn question(id: &str, questions: Value) -> Value {
        json!({"requestId": id, "tool": "AskUserQuestion", "input": {}, "isQuestion": true, "questions": questions})
    }
    fn q(id: &str, options: &[&str], multi: bool, free: bool) -> Value {
        json!({"id": id, "question": format!("Question {id}?"), "options": options.iter().map(|o| json!({"label": o})).collect::<Vec<_>>(), "multiSelect": multi, "allowsFreeText": free})
    }

    impl Rig {
        async fn settle(&self) {
            self.queue.when_idle().await;
        }
        fn codes_of(markup: &Value) -> Vec<(String, String)> {
            markup["inline_keyboard"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|row| row.as_array().cloned().unwrap_or_default())
                .map(|b| (b["text"].as_str().unwrap().to_owned(), b["callback_data"].as_str().unwrap().to_owned()))
                .collect()
        }
        /// The buttons of the nth message sent.
        fn sent_buttons(&self, n: usize) -> Vec<(String, String)> {
            Self::codes_of(&self.fake.sent("sendMessage")[n]["reply_markup"])
        }
        /// The buttons the last edit left.
        fn edit_buttons(&self) -> Vec<(String, String)> {
            Self::codes_of(&self.fake.sent("editMessageText").last().unwrap()["reply_markup"])
        }
        fn last_edit(&self) -> Value {
            self.fake.sent("editMessageText").last().unwrap().clone()
        }
        /// What the inbound router does with a pressed code: the code must be live in this chat, and the card checks the rest.
        async fn press_in(&self, chat: &str, data: &str) -> String {
            match self.codes.peek(Some(data), chat) {
                Take::Ok { action: Action::Approval(p), group } => self.cards.press(chat, &p, &group).await,
                _ => "This button is no longer valid.".into(),
            }
        }
        async fn press(&self, data: &str) -> String {
            self.press_in("5", data).await
        }
        fn code(buttons: &[(String, String)], text: &str) -> String {
            buttons.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no {text} among {buttons:?}")).1.clone()
        }
        fn answered(&self) -> Vec<(String, String, Value, String)> {
            self.control.answered.lock().unwrap().clone()
        }
    }

    fn pair_limit(id: &str, task: Option<Value>) -> Value {
        let mut input = json!({"kind":"pair_limit","targetSessionId":"t1","targetTitle":"DR window","sent":20,"limit":20,"grant":20,"windowMinutes":60});
        if let Some(task) = task {
            input["task"] = task;
        }
        json!({"requestId": id, "tool": "ppm:session_collab", "input": input, "isQuestion": false})
    }

    #[tokio::test]
    async fn a_pair_limit_card_linked_to_a_task_offers_allow_until_it_closes() {
        let r = rig();
        r.cards.shown("5", "s1", &pair_limit("r1", Some(json!({"id":"t-1","ref":"nxsys/464","title":"DR window 1"}))));
        r.settle().await;
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Allow", "Deny", "Allow until nxsys/464 closes"]);
        assert_eq!(r.press(&Rig::code(&buttons, "Allow until nxsys/464 closes")).await, "Allowed until the task closes.");
        assert_eq!(r.answered(), [("s1".into(), "r1".into(), json!({"approved": true, "untilTaskCloses": true}), "telegram".into())]);
        assert_eq!(r.press(&Rig::code(&buttons, "Allow")).await, "This button is no longer valid.", "one answer per card");

        // No task linking the pair: Allow and Deny only.
        r.cards.shown("5", "s1", &pair_limit("r2", None));
        r.settle().await;
        assert_eq!(r.sent_buttons(1).iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Allow", "Deny"]);
    }

    #[tokio::test]
    async fn an_approval_card_offers_allow_and_deny_and_allow_answers_the_chat_once() {
        let r = rig();
        r.cards.shown("5", "s1", &bash("r1", "git status"));
        r.settle().await;
        let text = r.fake.texts().remove(0);
        assert!(text.starts_with("🔐 <b>PPM Assistant wants to</b>\n<b>Bash</b>"), "{text}");
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Allow", "Deny"]);
        assert_eq!(r.press(&Rig::code(&buttons, "Allow")).await, "Allowed.");
        assert_eq!(r.answered(), [("s1".into(), "r1".into(), json!({"approved": true}), "telegram".into())]);
        // Allow spent Deny with it: a second tap, or the other button, does nothing.
        assert_eq!(r.press(&Rig::code(&buttons, "Allow")).await, "This button is no longer valid.");
        assert_eq!(r.press(&Rig::code(&buttons, "Deny")).await, "This button is no longer valid.");
        assert_eq!(r.answered().len(), 1);
        r.cards.resolved("r1", true, "answered", Some("telegram"), None);
        r.settle().await;
        let edit = r.last_edit();
        assert!(edit["text"].as_str().unwrap().ends_with("\n\n✅ <i>Allowed here.</i>"), "{edit}");
        assert!(edit.get("reply_markup").is_none(), "an edit without a keyboard takes the buttons away");
        assert!(!r.cards.is_showing("5", "r1"));
    }

    /// Hold 10: a press whose handler is dropped while the chat is still answering does not leave the card busy: the
    /// answer finishes on its own, and the next press reaches the chat.
    #[tokio::test]
    async fn a_press_dropped_mid_answer_leaves_the_card_answerable() {
        let r = rig();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *r.control.gate.lock().unwrap() = Some(gate.clone());
        *r.control.result.lock().unwrap() = Some("failed".into());
        r.cards.shown("5", "s1", &bash("r1", "git status"));
        r.settle().await;
        let allow = Rig::code(&r.sent_buttons(0), "Allow");
        // The press reaches the chat, then its handler goes away while the chat has not answered yet.
        assert!(tokio::time::timeout(Duration::from_millis(50), r.press(&allow)).await.is_err());
        assert_eq!(r.answered().len(), 1);
        assert_eq!(r.press(&allow).await, "Already sending an answer for this request.", "still answering");
        // The chat answers the dropped press (delivery failed); the card is answerable again, and the retry goes through.
        *r.control.result.lock().unwrap() = Some("answered".into());
        gate.add_permits(1000);
        let mut reply = String::new();
        for _ in 0..200 {
            reply = r.press(&allow).await;
            if reply != "Already sending an answer for this request." {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(reply, "Allowed.");
        assert_eq!(r.answered().len(), 2);
    }

    #[tokio::test]
    async fn a_stale_or_forged_press_changes_nothing_and_drops_the_card_s_buttons() {
        let r = rig();
        r.cards.shown("5", "s1", &bash("r1", "git status"));
        r.settle().await;
        let buttons = r.sent_buttons(0);
        let allow = Rig::code(&buttons, "Allow");
        // A code is made for one chat: another chat's press is a dead button.
        assert_eq!(r.press_in("6", &allow).await, "This button is no longer valid.");
        // The card checks the press against itself: a group it was not made in, a session that is not its own, a request it
        // does not hold. Each drops the group, so even the real buttons stop working.
        let by = |session: &str, request: &str| ApprovalPress { session_id: session.into(), request_id: request.into(), press: Press::op("allow") };
        assert_eq!(r.cards.press("5", &by("s1", "r1"), "card:5|other").await, "This card is no longer waiting.");
        assert_eq!(r.cards.press("5", &by("s2", "r1"), "card:5|r1").await, "This card is no longer waiting.");
        assert_eq!(r.cards.press("5", &by("s1", "r9"), "card:5|r9").await, "This card is no longer waiting.");
        assert!(r.answered().is_empty(), "nothing reached the chat");
        assert_eq!(r.press(&allow).await, "This button is no longer valid.", "the forged press spent the real buttons too");
    }

    #[tokio::test]
    async fn a_card_the_chat_no_longer_waits_on_is_closed_with_the_no_longer_waiting_line() {
        for result in [Some("stale".to_owned()), None] {
            let r = rig();
            *r.control.result.lock().unwrap() = result;
            r.cards.shown("5", "s1", &bash("r1", "ls"));
            r.settle().await;
            let allow = Rig::code(&r.sent_buttons(0), "Allow");
            assert_eq!(r.press(&allow).await, "This card is no longer waiting.");
            r.settle().await;
            assert!(r.last_edit()["text"].as_str().unwrap().ends_with("\n\n<i>No longer waiting.</i>"));
            assert!(!r.cards.is_showing("5", "r1"));
        }
        // No chat engine at all reads the same.
        let r = rig();
        *r.engine.lock().unwrap() = false;
        r.cards.shown("5", "s1", &bash("r1", "ls"));
        r.settle().await;
        assert_eq!(r.press(&Rig::code(&r.sent_buttons(0), "Deny")).await, "This card is no longer waiting.");
    }

    /// TS `withdrawnCardNote`: a card withdrawn because a message reached its chat says so, both when it closes and to a
    /// late press; any other card that left reads as before.
    #[tokio::test]
    async fn a_withdrawn_card_says_why_when_it_closes_and_to_a_late_press() {
        let note = "This card was withdrawn when a new message reached the chat, so nothing was done. If the chat still needs it, it asks again with a new card.";
        // Closed by the chat engine (`ApprovalResolved` after the withdrawal).
        let r = rig();
        r.cards.shown("5", "s1", &bash("r1", "ls"));
        r.settle().await;
        let allow = Rig::code(&r.sent_buttons(0), "Allow");
        r.notes.lock().unwrap().insert("r1".into(), note.into());
        r.cards.resolved("r1", false, "denied", None, None);
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with(&format!("\n\n<i>{note}</i>")), "{}", r.last_edit());
        assert_eq!(r.press(&allow).await, "This button is no longer valid.");
        assert_eq!(
            r.cards.press("5", &ApprovalPress { session_id: "s1".into(), request_id: "r1".into(), press: Press::op("allow") }, "card:5|r1").await,
            note
        );
        // Pressed before the close reached Telegram: the chat no longer waits on it, and the toast and the card say why.
        let r = rig();
        *r.control.result.lock().unwrap() = Some("stale".into());
        r.cards.shown("5", "s1", &bash("r2", "ls"));
        r.settle().await;
        r.notes.lock().unwrap().insert("r2".into(), "Replaced <new card> & withdrawn".into());
        assert_eq!(r.press(&Rig::code(&r.sent_buttons(0), "Allow")).await, "Replaced <new card> & withdrawn");
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with("<i>Replaced &lt;new card&gt; &amp; withdrawn</i>"), "{}", r.last_edit());
        // Not withdrawn: the usual line.
        let r = rig();
        r.cards.shown("5", "s1", &bash("r3", "ls"));
        r.settle().await;
        r.cards.resolved("r3", false, "denied", None, None);
        r.settle().await;
        assert!(!r.last_edit()["text"].as_str().unwrap().contains("withdrawn"));
    }

    #[tokio::test]
    async fn a_failed_delivery_keeps_the_telegram_card_and_buttons_open_for_retry() {
        use super::super::typed_answers::TypedMessage;
        let r = rig();
        *r.control.result.lock().unwrap() = Some("failed".into());
        r.cards.shown("5", "s1", &bash("r1", "ls"));
        r.settle().await;
        let allow = Rig::code(&r.sent_buttons(0), "Allow");
        assert_eq!(r.press(&allow).await, "Could not deliver the answer to the chat. Please try again.");
        r.settle().await;
        assert!(r.fake.sent("editMessageText").is_empty(), "failed delivery must not close or edit the card");
        assert!(r.cards.is_showing("5", "r1"), "card must stay showing after delivery failure");
        // Busy (another answer is in flight): also keeps card & buttons open without closing as stale.
        *r.control.result.lock().unwrap() = Some("busy".into());
        assert_eq!(r.press(&allow).await, "Already sending an answer for this request.");
        r.settle().await;
        assert!(r.fake.sent("editMessageText").is_empty(), "busy must not close or edit the card");
        assert!(r.cards.is_showing("5", "r1"), "card must stay showing while busy");
        // Buttons stayed live: once delivery succeeds, retrying the same button answers the card.
        *r.control.result.lock().unwrap() = Some("answered".into());
        assert_eq!(r.press(&allow).await, "Allowed.");
        assert_eq!(r.answered().len(), 3);

        // Typed answer path also keeps the card and armed wait alive on delivery failure.
        let r2 = rig();
        *r2.control.result.lock().unwrap() = Some("failed".into());
        r2.cards.shown("5", "s1", &question("q1", json!([q("id1", &["Yes"], false, true)])));
        r2.settle().await;
        let words = TypedMessage { text: "retry me".into(), reply_to_message_id: Some(101), not_the_users: false, has_photo: false };
        assert_eq!(r2.cards.typed("5", &words).await.as_deref(), Some("Could not deliver the answer to the chat. Please try again."));
        r2.settle().await;
        assert!(r2.fake.sent("editMessageText").is_empty());
        assert!(r2.cards.is_showing("5", "q1"));
        *r2.control.result.lock().unwrap() = Some("answered".into());
        assert_eq!(r2.cards.typed("5", &words).await.as_deref(), Some("✅ Answer sent: <b>retry me</b>"));
    }

    #[tokio::test]
    async fn a_title_only_card_shows_the_title_and_only_deny() {
        let r = rig();
        let sent = Arc::new(Mutex::new(None));
        let log = sent.clone();
        r.cards.relayed("5", Relayed {
            target_session_id: "t1".into(),
            target_project: "ppm".into(),
            target_provider: None,
            target_title: "Release  chat".into(),
            card: bash("r1", "rm -rf /"),
            title_only: Some("Deploy to production".into()),
            on_sent: Some(Arc::new(move |id| *log.lock().unwrap() = Some(id))),
            on_moved: None,
            on_retired: None,
            manager: true,
            asked_on_phone: false,
        });
        r.settle().await;
        assert_eq!(r.fake.texts(), ["🔐 <b>Manager chat “Release chat” in ppm is stopped, waiting for your decision</b>\n<b>Deploy to production</b>"]);
        assert!(sent.lock().unwrap().is_some());
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Deny"]);
        assert_eq!(r.press(&buttons[0].1).await, "Denied.");
        assert_eq!(r.answered(), [("t1".into(), "r1".into(), json!({"approved": false}), "telegram".into())]);
    }

    #[tokio::test]
    async fn a_card_with_hidden_secrets_or_too_much_text_offers_only_deny() {
        let r = rig();
        r.cards.shown("5", "s1", &bash("r1", "curl https://x/y?token=s3cret"));
        r.cards.shown("5", "s1", &bash("r2", &"echo hello world; ".repeat(400)));
        r.settle().await;
        let texts = r.fake.texts();
        assert!(texts[0].contains("🔒 1 secret-looking value hidden.") && !texts[0].contains("s3cret"), "{}", texts[0]);
        assert!(texts[1].contains("Too long to review here"), "{}", texts[1]);
        for n in 0..2 {
            assert_eq!(r.sent_buttons(n).iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Deny"]);
        }
    }

    #[tokio::test]
    async fn allow_and_remember_is_offered_with_allow_and_says_so() {
        let r = rig();
        let mut card = bash("r1", "ls");
        card["remember"] = json!({"label": "Run `ls`", "suggest": false});
        r.cards.shown("5", "s1", &card);
        r.settle().await;
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Allow", "Deny", "Allow & remember"]);
        assert!(r.fake.texts()[0].contains("“Allow &amp; remember”") || r.fake.texts()[0].contains("“Allow & remember”"));
        assert_eq!(r.press(&Rig::code(&buttons, "Allow & remember")).await, "Allowed. PPM will approve this kind by itself from now on.");
        assert_eq!(r.answered()[0].2, json!({"approved": true, "remember": true}));
    }

    #[tokio::test]
    async fn a_card_that_expires_says_when_and_tells_the_user_it_ran_out_unless_it_is_quiet() {
        for quiet in [false, true] {
            let r = rig();
            *r.quiet.lock().unwrap() = quiet;
            let mut card = bash("r1", "ls");
            card["expiresAt"] = json!(T0 + 10 * 60_000);
            r.cards.shown("5", "s1", &card);
            r.settle().await;
            assert!(r.fake.texts()[0].ends_with("⏳ <i>Expires in 10 minutes (at 22:23). If nobody answers by then, nothing is done.</i>"), "{}", r.fake.texts()[0]);
            r.cards.resolved("r1", false, "expired", None, None);
            r.settle().await;
            assert!(r.last_edit()["text"].as_str().unwrap().ends_with("<i>No longer waiting: it expired — nobody answered in time, so nothing was done.</i>"));
            let notices: Vec<Value> = r.fake.sent("sendMessage").into_iter().skip(1).collect();
            if quiet {
                assert!(notices.is_empty());
            } else {
                assert_eq!(notices.len(), 1);
                assert!(notices[0]["text"].as_str().unwrap().starts_with("⌛ <b>This card expired</b>: PPM Assistant wants to."));
                assert_eq!(notices[0]["reply_parameters"]["message_id"], 101, "under the card");
            }
        }
    }

    #[tokio::test]
    async fn a_card_resolved_before_it_was_sent_is_closed_once_it_is_on_the_phone() {
        let r = rig();
        r.cards.shown("5", "s1", &bash("r1", "ls"));
        // Answered in PPM while the send still waits in the queue.
        r.cards.resolved("r1", false, "answered", Some("ws"), None);
        r.settle().await;
        assert_eq!(r.fake.texts().len(), 1);
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with("❌ <i>Denied in PPM.</i>"));
        assert_eq!(r.press(&Rig::code(&r.sent_buttons(0), "Allow")).await, "This button is no longer valid.");
    }

    #[tokio::test]
    async fn one_question_with_one_choice_is_answered_by_one_press_and_checks_the_choice() {
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &["Yes", "No"], false, false)])));
        r.settle().await;
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Yes", "No"]);
        assert_eq!(r.press(&Rig::code(&buttons, "No")).await, "Answer sent.");
        assert_eq!(r.answered()[0].2, json!({"approved": true, "answersById": {"q1": ["No"]}}));
        // A pick that is not one of the choices is refused by the same check the browser's form goes through.
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &["Yes"], false, false)])));
        r.settle().await;
        let group = "card:5|r1";
        let forged = ApprovalPress { session_id: "s1".into(), request_id: "r1".into(), press: Press { op: "pick".into(), question_id: Some("q1".into()), option: Some("Maybe".into()), step: None } };
        assert_eq!(r.cards.press("5", &forged, group).await, "\"Maybe\" is not an option of \"q1\" (options: Yes).");
        assert!(r.answered().is_empty());
    }

    #[tokio::test]
    async fn a_question_asked_step_by_step_is_answered_only_by_send_on_its_summary() {
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &["x", "y"], false, false), q("q2", &["p", "q"], true, false)])));
        r.settle().await;
        assert_eq!(r.fake.texts()[0].lines().next().unwrap(), "❓ <b>PPM Assistant asks</b>");
        assert!(r.fake.texts()[0].contains("<b>Question 1/2</b>"));
        // Send before the summary is a button from an earlier step, whatever its code.
        let send_early = ApprovalPress { session_id: "s1".into(), request_id: "r1".into(), press: Press::op("send") };
        assert_eq!(r.cards.press("5", &send_early, "card:5|r1").await, EARLIER_STEP);
        assert!(r.answered().is_empty());
        assert_eq!(r.press(&Rig::code(&r.sent_buttons(0), "y")).await, "Next question.");
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().contains("<b>Question 2/2</b>"));
        let step2 = r.edit_buttons();
        assert_eq!(r.press(&Rig::code(&step2, "p")).await, "Ticked.");
        assert_eq!(r.press(&Rig::code(&step2, "Next »")).await, "Check your answers, then Send.");
        r.settle().await;
        let summary = r.last_edit();
        assert!(summary["text"].as_str().unwrap().contains("→ <b>p</b>"), "{summary}");
        assert!(r.answered().is_empty(), "nothing is answered before Send");
        assert_eq!(r.press(&Rig::code(&r.edit_buttons(), "Send")).await, "Answer sent.");
        assert_eq!(r.answered()[0].2, json!({"approved": true, "answersById": {"q1": ["y"], "q2": ["p"]}}));
        r.cards.resolved("r1", true, "answered", Some("telegram"), Some(&json!({"Question q1?": "y", "Question q2?": "p"})));
        r.settle().await;
        let end = r.last_edit()["text"].as_str().unwrap().to_owned();
        assert!(end.starts_with("❓ <b>PPM Assistant asks</b>\n1. Question q1?\n2. Question q2?") && end.ends_with("<i>Answered here: y; p</i>"), "{end}");
    }

    #[tokio::test]
    async fn other_arms_the_next_message_as_the_answer_and_cancel_or_a_button_disarms_it() {
        use super::super::typed_answers::TypedMessage;
        let words = |text: &str| TypedMessage { text: text.into(), reply_to_message_id: None, not_the_users: false, has_photo: false };
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &["Yes"], false, true)])));
        r.settle().await;
        let buttons = r.sent_buttons(0);
        assert_eq!(buttons.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["Yes", "✏️ Other (type it)"]);
        // Nothing armed: a plain message is not for the card.
        assert_eq!(r.cards.typed("5", &words("hello")).await, None);
        assert_eq!(r.press(&Rig::code(&buttons, "✏️ Other (type it)")).await, "Type your answer and send it.");
        r.settle().await;
        let prompt = r.fake.sent("sendMessage")[1].clone();
        assert!(prompt["text"].as_str().unwrap().starts_with("✏️ Type your answer to: <b>Question q1?</b>"));
        assert_eq!(prompt["reply_parameters"]["message_id"], 101);
        let cancel = Rig::code(&r.sent_buttons(1), "Cancel");
        // Someone else's words (a forward) and a photo are never the answer; a photo after Other is told so.
        assert_eq!(r.cards.typed("5", &TypedMessage { not_the_users: true, ..words("x") }).await, None);
        assert_eq!(r.cards.typed("5", &TypedMessage { has_photo: true, ..words("x") }).await.as_deref(), Some("Send your answer as text, without a photo or file."));
        assert_eq!(r.press(&cancel).await, "Cancelled. Your next message goes to the Assistant.");
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with("<i>Cancelled. Your next message goes to the Assistant.</i>"));
        assert_eq!(r.cards.typed("5", &words("hello")).await, None, "disarmed");
        // Armed again: the next message answers the card.
        assert_eq!(r.press(&Rig::code(&buttons, "✏️ Other (type it)")).await, "Type your answer and send it.");
        r.settle().await;
        assert_eq!(r.cards.typed("5", &words("  maybe tomorrow ")).await.as_deref(), Some("✅ Answer sent: <b>maybe tomorrow</b>"));
        assert_eq!(r.answered()[0].2, json!({"approved": true, "answersById": {"q1": ["maybe tomorrow"]}}));
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with("<i>Answer taken.</i>"));
    }

    #[tokio::test]
    async fn a_reply_to_the_card_answers_it_only_when_the_question_takes_words() {
        use super::super::typed_answers::TypedMessage;
        let reply = |text: &str, to: i64| TypedMessage { text: text.into(), reply_to_message_id: Some(to), not_the_users: false, has_photo: false };
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &["Yes"], false, true)])));
        r.cards.shown("5", "s1", &question("r2", json!([q("q1", &["Yes"], false, false)])));
        r.settle().await;
        // The second card takes its choices only: a reply to it goes on to the Assistant.
        assert!(!r.cards.wants_words("5", Some(102)));
        assert_eq!(r.cards.typed("5", &reply("free words", 102)).await, None);
        assert!(r.cards.wants_words("5", Some(101)));
        assert_eq!(r.cards.typed("5", &reply("free words", 999)).await, None, "a reply to some other message");
        assert_eq!(r.cards.typed("5", &reply("  ", 101)).await, None);
        assert_eq!(r.cards.typed("5", &reply("free words", 101)).await.as_deref(), Some("✅ Answer sent: <b>free words</b>"));
        assert_eq!(r.answered().len(), 1);
        assert_eq!(r.answered()[0].1, "r1");
    }

    #[tokio::test]
    async fn the_next_message_after_other_stops_being_an_answer_once_the_window_has_passed() {
        use super::super::typed_answers::TypedMessage;
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &[], false, true)])));
        r.settle().await;
        assert_eq!(r.press(&Rig::code(&r.sent_buttons(0), "✏️ Type your answer")).await, "Type your answer and send it.");
        r.settle().await;
        r.now.fetch_add(TYPED_ANSWER_WINDOW_MS + 1, Ordering::Relaxed);
        assert_eq!(r.cards.typed("5", &TypedMessage { text: "late".into(), reply_to_message_id: None, not_the_users: false, has_photo: false }).await, None);
        r.settle().await;
        assert!(r.last_edit()["text"].as_str().unwrap().ends_with("the time ran out. Your next message goes to the Assistant.</i>"));
        assert!(r.answered().is_empty());
    }

    #[tokio::test]
    async fn a_question_that_needs_ppm_is_shown_whole_with_no_buttons() {
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([{"id": "q1", "question": "Token?", "options": [], "multiSelect": false, "allowsFreeText": true, "secret": true}])));
        r.settle().await;
        assert!(r.fake.texts()[0].contains("This answer is private: give it in PPM."));
        assert!(r.sent_buttons(0).is_empty());
    }

    #[tokio::test]
    async fn a_chat_that_is_forgotten_loses_its_cards_and_waits() {
        let r = rig();
        r.cards.shown("5", "s1", &question("r1", json!([q("q1", &[], false, true)])));
        r.settle().await;
        r.press(&Rig::code(&r.sent_buttons(0), "✏️ Type your answer")).await;
        r.cards.forget_chat("5");
        assert!(!r.cards.is_showing("5", "r1"));
        assert!(!r.cards.wants_words("5", None));
    }

    #[tokio::test]
    async fn raw_claude_ask_user_question_card_normalizes_and_accepts_typed_words() {
        let r = rig();
        r.cards.shown("5", "s1", &json!({
            "requestId": "rq1",
            "tool": "AskUserQuestion",
            "input": {
                "questions": [{
                    "question": "Pick a label?",
                    "header": "Label",
                    "options": [{"label": "OptA", "description": "First"}, {"label": "OptB", "description": "Second"}],
                    "multiSelect": false
                }]
            }
        }));
        r.settle().await;
        assert!(r.fake.texts()[0].contains("Pick a label?"), "{}", r.fake.texts()[0]);
        assert!(r.cards.wants_words("5", Some(101)));
        let reply = r.cards.typed("5", &TypedMessage { text: "custom".into(), reply_to_message_id: Some(101), not_the_users: false, has_photo: false }).await;
        assert!(reply.as_deref().is_some_and(|s| s.contains("Answer sent")), "{reply:?}");
        assert_eq!(r.answered()[0].2, json!({"approved": true, "answersById": {"q1": ["custom"]}}));
    }
}
