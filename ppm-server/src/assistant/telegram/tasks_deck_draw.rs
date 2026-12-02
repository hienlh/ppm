//! Renders a `/tasks` deck's current view and inline keyboard (`assistant-telegram-tasks-deck-draw.ts`).
use super::{
    task_card::{
        children_html, deck_card_html, deck_empty_html, in_rows, status_choices, status_result_html, CardContext,
        DeckPos, StatusChoice,
    },
    task_common::{button_text, TaskOp, TaskPress},
    task_message::task_words_buttons,
    tasks_deck::{format_task_ref, open_children_lines, task_facts, today_ymd, user_timezone, Deck, DeckView},
};
use crate::tasks::store;
use rusqlite::Connection;
use serde_json::Value;

const FILTER_PROJECTS_MAX: usize = 11;

pub type KeyMaker<'a> = &'a dyn Fn(&str, TaskPress) -> Value;

/// Advances `deck.index` to the next showable, non-snoozed task (dropping gone/snoozed tasks).
pub fn card_at(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    deck: &mut Deck,
    today: &str,
    note: Option<String>,
) -> DeckView {
    if deck.index >= deck.task_ids.len() {
        deck.index = 0;
    }
    while deck.index < deck.task_ids.len() {
        let id = deck.task_ids[deck.index].clone();
        if let Some(task) = store::showable_task(db, chats, &id, today) {
            if task["snoozed"] != true {
                let revision = task["revision"].as_i64().unwrap_or(0);
                return DeckView::Card { task_id: id, revision, note };
            }
        }
        deck.task_ids.remove(deck.index);
        if deck.index >= deck.task_ids.len() {
            deck.index = 0;
        }
    }
    DeckView::Empty { finished: false }
}

/// Renders the deck's current HTML and button rows, mutating `deck.view` if the shown task vanished.
pub fn draw_deck(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    deck: &mut Deck,
    key: KeyMaker<'_>,
    now: i64,
) -> (String, Vec<Value>) {
    let zone = user_timezone(db);
    let today = today_ymd(now, zone.as_deref());
    let shown = deck.view.task_id().map(str::to_owned);
    let needs_refresh = match shown.as_deref() {
        Some(id) => store::showable_task(db, chats, id, &today).is_none(),
        None => deck.index < deck.task_ids.len(),
    };
    if needs_refresh {
        deck.view = card_at(db, chats, deck, &today, None);
    }

    let deck_id = deck.id.clone();
    let undo_row: Vec<Vec<Value>> = match &deck.undo {
        Some(u) => vec![vec![key(
            &format!("↶ Undo: {}", button_text(&u.title, 32)),
            TaskPress::op(&deck_id, TaskOp::Undo),
        )]],
        None => Vec::new(),
    };
    let total = deck.task_ids.len();
    let pos = DeckPos { index: deck.index.min(total.saturating_sub(1)), total };

    match deck.view.clone() {
        DeckView::Card { task_id, note, .. } => {
            let Some(task) = store::showable_task(db, chats, &task_id, &today) else {
                let name = deck.project_key.as_deref().map(|k| store::project_name_for_key(db, k));
                let snoozed = store::count_snoozed(db, deck.project_key.as_deref(), &today);
                let mut rows = undo_row;
                rows.extend(filter_rows(db, deck, key));
                return (
                    deck_empty_html(name.as_deref(), false, snoozed),
                    rows.into_iter().map(Value::Array).collect(),
                );
            };
            let rev = task["revision"].as_i64().unwrap_or(0);
            deck.view = DeckView::Card { task_id: task_id.clone(), revision: rev, note: note.clone() };
            let pkey = task["projectKey"].as_str().unwrap_or_default();
            let ctx = CardContext { detail: store::task_detail(db, pkey), today: &today, now };
            let snoozed = store::count_snoozed(db, deck.project_key.as_deref(), &today);
            let html = deck_card_html(&task_facts(db, chats, &task), pos, ctx, note.as_deref(), snoozed);
            let all_statuses: Vec<StatusChoice> = store::list_statuses(db, pkey)
                .into_iter()
                .map(|s| StatusChoice { id: s.id, name: s.name, base_group: s.base_group, closed_as: s.closed_as })
                .collect();
            let current_status = task["statusId"].as_str().unwrap_or_default();
            let status_buttons: Vec<Value> = status_choices(&all_statuses, current_status)
                .into_iter()
                .map(|s| {
                    let mut p = TaskPress::op(&deck_id, TaskOp::Status);
                    p.task_id = Some(task_id.clone());
                    p.status_id = Some(s.id.clone());
                    key(&button_text(&s.name, 24), p)
                })
                .collect();
            let paging: Vec<Vec<Value>> = if total > 1 {
                vec![vec![
                    key("‹", TaskPress::op(&deck_id, TaskOp::Prev)),
                    key(&format!("{} / {total}", pos.index + 1), TaskPress::op(&deck_id, TaskOp::Position)),
                    key("›", TaskPress::op(&deck_id, TaskOp::NextPage)),
                ]]
            } else {
                Vec::new()
            };
            let about = vec![task_words_buttons(db, &deck_id, key, &task)];
            let mut rows = undo_row;
            rows.extend(in_rows(&status_buttons, 3));
            rows.extend(about);
            rows.extend(paging);
            rows.extend(filter_rows(db, deck, key));
            (html, rows.into_iter().map(Value::Array).collect())
        }
        DeckView::Result(res) => {
            let Some(task) = store::showable_task(db, chats, &res.task_id, &today) else {
                let name = deck.project_key.as_deref().map(|k| store::project_name_for_key(db, k));
                let snoozed = store::count_snoozed(db, deck.project_key.as_deref(), &today);
                let mut rows = undo_row;
                rows.extend(filter_rows(db, deck, key));
                return (
                    deck_empty_html(name.as_deref(), false, snoozed),
                    rows.into_iter().map(Value::Array).collect(),
                );
            };
            let html = status_result_html(&task_facts(db, chats, &task), pos, &res.change);
            let mut rows: Vec<Vec<Value>> = if res.ask_tell {
                vec![
                    vec![key("↶ Undo", TaskPress::op(&deck_id, TaskOp::Undo))],
                    vec![
                        key("Tell manager now", TaskPress::op(&deck_id, TaskOp::Tell)),
                        key("Next turn", TaskPress::op(&deck_id, TaskOp::Later)),
                    ],
                ]
            } else {
                vec![vec![
                    key("↶ Undo", TaskPress::op(&deck_id, TaskOp::Undo)),
                    key("Next task ›", TaskPress::op(&deck_id, TaskOp::Next)),
                ]]
            };
            if res.change.open_children > 0 {
                rows.push(vec![key(
                    &format!("Show open children ({})", res.change.open_children),
                    TaskPress::op(&deck_id, TaskOp::Children),
                )]);
            }
            (html, rows.into_iter().map(Value::Array).collect())
        }
        DeckView::Children { task_id, .. } => {
            let task = store::showable_task(db, chats, &task_id, &today);
            let (parent_ref, parent_title) = match &task {
                Some(t) => {
                    let pname = store::project_name_for_key(db, t["projectKey"].as_str().unwrap_or_default());
                    (
                        Some(format_task_ref(t["number"].as_i64().unwrap_or(0), &pname)),
                        t["title"].as_str().unwrap_or("this task").to_owned(),
                    )
                }
                None => (None, "this task".to_owned()),
            };
            let html = children_html(
                parent_ref.as_deref(),
                &parent_title,
                &open_children_lines(db, chats, &task_id, &today),
            );
            let rows = vec![Value::Array(vec![key("‹ Back", TaskPress::op(&deck_id, TaskOp::Back))])];
            (html, rows)
        }
        DeckView::Empty { finished } => {
            let name = deck.project_key.as_deref().map(|k| store::project_name_for_key(db, k));
            let snoozed = store::count_snoozed(db, deck.project_key.as_deref(), &today);
            let mut rows = undo_row;
            rows.extend(filter_rows(db, deck, key));
            (
                deck_empty_html(name.as_deref(), finished, snoozed),
                rows.into_iter().map(Value::Array).collect(),
            )
        }
    }
}

fn filter_rows(db: &Connection, deck: &Deck, key: KeyMaker<'_>) -> Vec<Vec<Value>> {
    let projects = store::enabled_projects(db);
    if projects.len() < 2 {
        return Vec::new();
    }
    let mark = |on: bool, text: &str| if on { format!("● {text}") } else { text.to_owned() };
    let mut buttons = Vec::with_capacity(1 + projects.len().min(FILTER_PROJECTS_MAX));
    let all_press = TaskPress::op(&deck.id, TaskOp::Filter);
    buttons.push(key(&mark(deck.project_key.is_none(), "All"), all_press));
    for p in projects.iter().take(FILTER_PROJECTS_MAX) {
        let mut press = TaskPress::op(&deck.id, TaskOp::Filter);
        press.project_key = Some(p.project_key.clone());
        buttons.push(key(
            &mark(deck.project_key.as_deref() == Some(p.project_key.as_str()), &button_text(&p.name, 20)),
            press,
        ));
    }
    in_rows(&buttons, 4)
}
