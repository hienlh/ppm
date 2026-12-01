//! A question card asked one question at a time, inside one Telegram message (`assistant-telegram-question-wizard.ts`).
//!
//! A card with more than one question, or one question that takes several choices, shows only the question being asked
//! ("Question 2/3", its choices and descriptions) with that question's buttons under it, each naming its whole choice.
//! Picking a single choice moves on; a question that takes several ticks choices (✓) and moves on with Next; Back returns to
//! the question before. After the last question comes a summary of every answer with Send and Back, and only Send answers the
//! card, all questions at once. A question that takes typed text has "✏️ Other" too: the user's next message (or a reply to the
//! card) becomes the answer to the question on screen and moves on like a pick does (`apply_typed_answer`).
//!
//! This module only draws and decides what a press does to the state; `approval_cards.rs` holds the state and answers.
use super::{
    approval_format::{other_button_label, question_block},
    card_format::js_space,
    questions as q,
    redact::redact_for_telegram,
};
use crate::notifications::format::escape_html;
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::LazyLock};

const LABEL_MAX: usize = 60;
/// How much of a question the summary repeats, and of its answers.
pub const SUMMARY_QUESTION_MAX: usize = 200;
pub const SUMMARY_ANSWER_MAX: usize = 300;

pub const EARLIER_STEP: &str = "This button is from an earlier step.";
const INVALID: &str = "This button is no longer valid.";

/// What a button on an approval or question card stands for. `op`: allow, allow_remember, deny, pick, toggle, next, back,
/// send, other, other_cancel.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Press {
    pub op: String,
    pub question_id: Option<String>,
    pub option: Option<String>,
    /// back: the step the button was shown on, so a press left over from another step does nothing.
    pub step: Option<usize>,
}

impl Press {
    pub fn op(op: &str) -> Self {
        Self { op: op.to_owned(), ..Self::default() }
    }
}

/// Makes the code a button carries for a press (the card holds the chat, group and request).
pub type Mint<'a> = &'a dyn Fn(Press) -> String;

/// The ticked or picked choices so far, by question id.
pub type Selection = BTreeMap<String, Vec<String>>;

/// Every button of a step-by-step card, made once.
#[derive(Clone, Debug, PartialEq)]
pub struct WizardCodes {
    /// [question][option]: a pick for a one-choice question, a toggle for one that takes several.
    pub choices: Vec<Vec<String>>,
    /// [question]: Next, made only for questions that take several choices.
    pub next: Vec<Option<String>>,
    /// [question]: Other, made only for questions that take a typed answer.
    pub other: Vec<Option<String>>,
    /// [step]: Back, made for every step after the first (the summary is step `questions.len()`).
    pub back: Vec<Option<String>>,
    pub send: String,
}

/// Where a step-by-step card is: its step (`questions.len()` is the summary) and its buttons.
#[derive(Clone, Debug)]
pub struct WizardState {
    pub step: usize,
    pub codes: WizardCodes,
}

/// Text cut to `max` characters with an ellipsis. Counted in characters, not UTF-16 units: half of an emoji is not valid text.
fn cut_chars(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    format!("{}…", chars[..max - 1].iter().collect::<String>().trim_end_matches(js_space))
}

static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());

/// User text in a card, cut to `max`: secrets hidden before the cut, so a cut cannot split one.
fn short_html(raw: &str, max: usize) -> String {
    let redacted = redact_for_telegram(raw);
    escape_html(&cut_chars(&BLANK_RUNS.replace_all(redacted.trim_matches(js_space), "\n\n"), max))
}

/// A button's text: plain, so not escaped, but redacted like everything else sent.
pub fn button_label(raw: &str) -> String {
    cut_chars(&redact_for_telegram(raw), LABEL_MAX)
}

/// One question with one choice is answered with one press; anything else is asked step by step.
pub fn asks_step_by_step(questions: &[Value]) -> bool {
    !(questions.len() == 1 && !q::multi_select(&questions[0]))
}

pub fn mint_codes(questions: &[Value], mint: Mint) -> WizardCodes {
    let with = |op: &str, question: &Value, option: Option<&str>| Press {
        op: op.to_owned(),
        question_id: Some(q::id(question).to_owned()),
        option: option.map(str::to_owned),
        step: None,
    };
    WizardCodes {
        choices: questions
            .iter()
            .map(|question| q::options(question).iter().map(|o| mint(with(if q::multi_select(question) { "toggle" } else { "pick" }, question, Some(q::label(o))))).collect())
            .collect(),
        next: questions.iter().map(|question| q::multi_select(question).then(|| mint(with("next", question, None)))).collect(),
        other: questions.iter().map(|question| q::allows_free_text(question).then(|| mint(with("other", question, None)))).collect(),
        back: (0..=questions.len()).map(|step| (step > 0).then(|| mint(Press { op: "back".into(), step: Some(step), ..Press::default() }))).collect(),
        send: mint(Press::op("send")),
    }
}

/// A press that does not answer the card: picks or ticks a choice, or moves between questions. Only a button of the step on
/// screen counts. One left over from another step (a double tap while the message was being edited) changes nothing, but asks
/// for a redraw so the message catches up with the card. Returns the toast and whether the message is redrawn.
pub fn apply_press(questions: &[Value], wizard: &mut WizardState, selection: &mut Selection, press: &Press) -> (String, bool) {
    if press.op == "back" {
        if press.step != Some(wizard.step) || wizard.step == 0 {
            return (EARLIER_STEP.into(), true);
        }
        wizard.step -= 1;
        return ("Back.".into(), true);
    }
    let Some(question) = questions.get(wizard.step) else { return (EARLIER_STEP.into(), true) };
    if press.question_id.as_deref() != Some(q::id(question)) {
        return (EARLIER_STEP.into(), true);
    }
    let moved_on = |wizard: &mut WizardState| {
        wizard.step += 1;
        (if wizard.step < questions.len() { "Next question." } else { "Check your answers, then Send." }.to_owned(), true)
    };
    if press.op == "next" {
        if !q::multi_select(question) {
            return (INVALID.into(), false);
        }
        return if selection.get(q::id(question)).is_some_and(|s| !s.is_empty()) { moved_on(wizard) } else { ("Tick at least one choice first.".into(), false) };
    }
    let option = q::options(question).iter().map(q::label).find(|l| Some(*l) == press.option.as_deref());
    let Some(option) = option else { return (INVALID.into(), false) };
    if (press.op != "pick" && press.op != "toggle") || (press.op == "pick") == q::multi_select(question) {
        return (INVALID.into(), false);
    }
    if press.op == "pick" {
        selection.insert(q::id(question).to_owned(), vec![option.to_owned()]);
        return moved_on(wizard);
    }
    let now = selection.get(q::id(question)).cloned().unwrap_or_default();
    let on = !now.iter().any(|c| c == option);
    // Kept in the order the choices are listed, whatever order they were ticked in.
    let next: Vec<String> = q::options(question).iter().map(q::label).filter(|l| if *l == option { on } else { now.iter().any(|c| c == l) }).map(str::to_owned).collect();
    if next.is_empty() {
        selection.remove(q::id(question));
    } else {
        selection.insert(q::id(question).to_owned(), next);
    }
    ((if on { "Ticked." } else { "Unticked." }).into(), true)
}

/// What a typed answer did: the toast, whether to redraw, and whether the words were taken.
pub struct Typed {
    pub toast: String,
    pub redraw: bool,
    pub taken: bool,
}

/// The user's own words as the answer to the question on screen: they replace any choice (one answer) and the card moves on, as
/// a pick does. Words meant for a question no longer on screen change nothing: the user is told, and the message is redrawn.
pub fn apply_typed(questions: &[Value], wizard: &mut WizardState, selection: &mut Selection, question_id: Option<&str>, text: &str) -> Typed {
    let no = |toast: &str, redraw: bool| Typed { toast: toast.to_owned(), redraw, taken: false };
    let Some(question) = questions.get(wizard.step) else { return no("Every question has an answer: press Send, or Back to change one.", true) };
    if question_id.is_some_and(|id| id != q::id(question)) {
        return no("That answer was for another question. Press ✏️ Other on this one again.", true);
    }
    if !q::allows_free_text(question) {
        return no("This question takes one of its choices only.", false);
    }
    selection.insert(q::id(question).to_owned(), vec![text.to_owned()]);
    wizard.step += 1;
    Typed {
        toast: (if wizard.step < questions.len() { "Got it. Next question." } else { "Got it. Check your answers, then Send." }).to_owned(),
        redraw: true,
        taken: true,
    }
}

/// A typed answer: what was chosen is not one of the question's choices.
fn typed_answer_of(question: &Value, chosen: Option<&Vec<String>>) -> Option<String> {
    let chosen = chosen.filter(|c| !c.is_empty())?;
    chosen.iter().any(|c| !q::options(question).iter().any(|o| q::label(o) == c)).then(|| chosen.join(", "))
}

/// A question as the summary repeats it.
fn asked(question: &Value) -> String {
    match q::header(question).filter(|h| !h.is_empty()) {
        Some(h) => format!("{h} — {}", q::question(question)),
        None => q::question(question).to_owned(),
    }
}

/// The text of one step: a question (`step < questions.len()`), or the summary.
pub fn step_html(questions: &[Value], step: usize, selection: &Selection, headline: &str) -> String {
    let mut lines = vec![format!("❓ <b>{}</b>", escape_html(headline))];
    if let Some(question) = questions.get(step) {
        lines.push(format!("<b>Question {}/{}</b>", step + 1, questions.len()));
        lines.push(String::new());
        lines.extend(question_block(question, true));
        if let Some(typed) = typed_answer_of(question, selection.get(q::id(question))) {
            lines.push(String::new());
            lines.push(format!("→ Your answer: <b>{}</b>", short_html(&typed, SUMMARY_ANSWER_MAX)));
        }
        return lines.join("\n");
    }
    lines.push("<b>Your answers</b> — check them, then Send.".to_owned());
    for (i, x) in questions.iter().enumerate() {
        let answer = selection.get(q::id(x)).map(|a| a.join(", ")).filter(|a| !a.is_empty());
        lines.push(String::new());
        lines.push(format!("{}. {}", i + 1, short_html(&asked(x), SUMMARY_QUESTION_MAX)));
        lines.push(match answer {
            Some(a) => format!("→ <b>{}</b>", short_html(&a, SUMMARY_ANSWER_MAX)),
            None => "→ <i>not answered</i>".to_owned(),
        });
    }
    lines.join("\n")
}

fn button(text: &str, data: &str) -> Value {
    json!({"text": text, "callback_data": data})
}

/// The buttons of one step.
pub fn step_rows(questions: &[Value], step: usize, selection: &Selection, codes: &WizardCodes) -> Vec<Value> {
    let back: Vec<Value> = codes.back.get(step).cloned().flatten().map(|c| vec![button("« Back", &c)]).unwrap_or_default();
    let Some(question) = questions.get(step) else {
        return vec![Value::Array([back, vec![button("Send", &codes.send)]].concat())];
    };
    let chosen = selection.get(q::id(question)).cloned().unwrap_or_default();
    let mut rows: Vec<Value> = q::options(question)
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let mark = if chosen.iter().any(|c| c == q::label(o)) { "✓ " } else { "" };
            Value::Array(vec![button(&format!("{mark}{}", button_label(q::label(o))), &codes.choices[step][i])])
        })
        .collect();
    if let Some(other) = &codes.other[step] {
        rows.push(Value::Array(vec![button(other_button_label(question), other)]));
    }
    let next: Vec<Value> = codes.next[step].as_ref().map(|c| vec![button("Next »", c)]).unwrap_or_default();
    if !back.is_empty() || !next.is_empty() {
        rows.push(Value::Array([back, next].concat()));
    }
    rows
}

/// What the message says once the card is no longer waiting: the questions, numbered, without their choices.
pub fn list_html(questions: &[Value], headline: &str) -> String {
    let mut lines = vec![format!("❓ <b>{}</b>", escape_html(headline))];
    for (i, question) in questions.iter().enumerate() {
        lines.push(format!("{}. {}", i + 1, short_html(&asked(question), SUMMARY_QUESTION_MAX)));
    }
    lines.join("\n")
}

/// The longest each step can get, for the length check made before the card is shown: every question as it is, and the summary
/// with every choice of every question picked.
pub fn worst_case_steps(questions: &[Value], headline: &str) -> Vec<String> {
    // A typed answer is shown cut to SUMMARY_ANSWER_MAX, under its own step and in the summary, so both shapes are measured.
    let picked: Selection = questions.iter().map(|x| (q::id(x).to_owned(), q::options(x).iter().map(|o| q::label(o).to_owned()).collect())).collect();
    let typed: Selection = questions
        .iter()
        .map(|x| {
            let answer = if q::allows_free_text(x) { vec!["x".repeat(SUMMARY_ANSWER_MAX + 1)] } else { q::options(x).iter().map(|o| q::label(o).to_owned()).collect() };
            (q::id(x).to_owned(), answer)
        })
        .collect();
    let steps = |sel: &Selection| (0..=questions.len()).map(|step| step_html(questions, step, sel, headline)).collect::<Vec<_>>();
    [steps(&picked), steps(&typed)].concat()
}
