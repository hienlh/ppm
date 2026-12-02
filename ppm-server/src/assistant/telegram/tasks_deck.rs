//! `/tasks` deck state, task-facts projection, and timezone helpers
//! (`assistant-telegram-tasks-deck.ts`).
use super::task_card::{
    task_link_web_href, waiting_detail, ChildLine, StatusChange, TaskCardFacts, TaskCardLinkLine, ME_MEMBER_ID,
};
use crate::{
    assistant::digest::Cancel,
    tasks::store::{self, TaskProjectInfo},
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::sync::LazyLock;

pub const MAX_DECKS: usize = 100;
pub const DECK_MAX_TASKS: usize = 200;

/// `/tasks nxsys`: find project by PPM name or key, case-insensitively.
pub fn find_task_project<'a>(asked: &str, projects: &'a [TaskProjectInfo]) -> Option<&'a TaskProjectInfo> {
    let q = asked.trim().to_lowercase();
    projects
        .iter()
        .find(|p| p.name.to_lowercase() == q)
        .or_else(|| projects.iter().find(|p| p.project_key.to_lowercase() == q))
}

/// The user's saved timezone from Assistant settings, if valid.
pub fn user_timezone(db: &Connection) -> Option<String> {
    db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["timezone"].as_str().filter(|z| !z.is_empty()).map(str::to_owned))
}

fn resolve_tz(zone: Option<&str>) -> jiff::tz::TimeZone {
    zone.and_then(|z| jiff::tz::TimeZone::get(z).ok())
        .unwrap_or_else(jiff::tz::TimeZone::system)
}

/// `YYYY-MM-DD` for `now_ms` in the user's configured time zone (falling back to local time).
pub fn today_ymd(now_ms: i64, zone: Option<&str>) -> String {
    let ts = jiff::Timestamp::from_millisecond(now_ms).unwrap_or_else(|_| jiff::Timestamp::now());
    let z = ts.to_zoned(resolve_tz(zone));
    z.date().to_string()
}

/// `"14:02"` in the user's configured time zone (24-hour clock).
pub fn clock_time(at_ms: i64, zone: Option<&str>) -> String {
    let ts = jiff::Timestamp::from_millisecond(at_ms).unwrap_or_else(|_| jiff::Timestamp::now());
    let z = ts.to_zoned(resolve_tz(zone));
    format!("{:02}:{:02}", z.hour(), z.minute())
}

pub fn format_task_ref(number: i64, project: &str) -> String {
    if project.is_empty() {
        format!("#{number}")
    } else {
        format!("{project}/{number}")
    }
}

fn member_display_name(db: &Connection, project_key: &str, id: Option<&str>) -> Option<String> {
    let id = id.filter(|s| !s.is_empty())?;
    if let Some(found) = store::member_name(db, project_key, id) {
        return Some(found);
    }
    (id == ME_MEMBER_ID).then(|| "You".into())
}

static PR_NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#(\d+)$").unwrap());

fn link_text(kind: &str, reference: &str, states: &[Value]) -> String {
    let state = states
        .iter()
        .find(|s| s["kind"].as_str() == Some(kind) && s["ref"].as_str() == Some(reference))
        .and_then(|s| s["state"].as_object());
    if kind == "jira" {
        return match state.and_then(|s| s.get("status")).and_then(Value::as_str) {
            Some(status) => format!("{reference} {status}"),
            None => reference.to_owned(),
        };
    }
    let name = match PR_NUM_RE.captures(reference) {
        Some(caps) => format!("PR #{}", &caps[1]),
        None => format!("PR {reference}"),
    };
    let Some(pr_state) = state.and_then(|s| s.get("state")).and_then(Value::as_str) else {
        return format!("{name} · state unknown");
    };
    let checks = state.and_then(|s| s.get("checks")).and_then(Value::as_object);
    let total = checks.and_then(|c| c.get("total")).and_then(Value::as_u64).unwrap_or(0);
    let ci = if total == 0 {
        None
    } else if checks.and_then(|c| c.get("failing")).and_then(Value::as_u64).unwrap_or(0) > 0 {
        Some("CI failing")
    } else if checks.and_then(|c| c.get("pending")).and_then(Value::as_u64).unwrap_or(0) > 0 {
        Some("CI running")
    } else {
        Some("CI passing")
    };
    match ci {
        Some(ci) => format!("{name} {pr_state} · {ci}"),
        None => format!("{name} {pr_state}"),
    }
}

pub fn link_lines(db: &Connection, chats: &crate::chat::socket::Chats, task: &Value) -> Vec<TaskCardLinkLine> {
    let links: Vec<(&str, &str)> = task["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let kind = l["kind"].as_str()?;
            let reference = l["ref"].as_str()?;
            matches!(kind, "jira" | "pr").then_some((kind, reference))
        })
        .collect();
    if links.is_empty() {
        return Vec::new();
    }
    let (states, jira_site) = store::link_states_and_jira(db, chats, task);
    links
        .into_iter()
        .map(|(kind, reference)| TaskCardLinkLine {
            text: link_text(kind, reference, &states),
            href: task_link_web_href(kind, reference, jira_site.as_deref()),
        })
        .collect()
}

pub fn task_facts(db: &Connection, chats: &crate::chat::socket::Chats, task: &Value) -> TaskCardFacts {
    let project_key = task["projectKey"].as_str().unwrap_or_default();
    let project_name = store::project_name_for_key(db, project_key);
    let status_id = task["statusId"].as_str().unwrap_or_default();
    let statuses = store::list_statuses(db, project_key);
    let status_name = statuses
        .iter()
        .find(|s| s.id == status_id)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| "Unknown status".into());
    let number = task["number"].as_i64().unwrap_or(0);
    let base_group = task["baseGroup"].as_str().unwrap_or("not_started");
    let waiting = waiting_detail(
        base_group,
        task["waitingOnMemberId"].as_str(),
        task["waitingSince"].as_i64(),
        task["waitingStartedAt"].as_i64(),
        task["dueDate"].as_str(),
        Some(&status_name),
        |id| member_display_name(db, project_key, Some(id)),
    );
    TaskCardFacts {
        reference: format_task_ref(number, &project_name),
        project_name,
        title: task["title"].as_str().unwrap_or_default().to_owned(),
        task_type: task["type"].as_str().unwrap_or("task").to_owned(),
        status_name,
        closed: base_group == "closed",
        urgency: task["effectiveUrgency"].as_str().unwrap_or("later").to_owned(),
        urgency_raised: task["urgencyRaised"] == true,
        importance: task["importance"].as_str().unwrap_or("should").to_owned(),
        due_date: task["dueDate"].as_str().map(str::to_owned),
        assignee: member_display_name(db, project_key, task["assigneeMemberId"].as_str()),
        waiting,
        next_step: task["nextStep"].as_str().map(str::to_owned),
        link_lines: link_lines(db, chats, task),
    }
}

pub fn open_children_lines(
    db: &Connection,
    chats: &crate::chat::socket::Chats,
    task_id: &str,
    today: &str,
) -> Vec<ChildLine> {
    let children = store::open_children(db, chats, task_id, today);
    let Some(first) = children.first() else {
        return Vec::new();
    };
    let project_key = first["projectKey"].as_str().unwrap_or_default();
    let project_name = store::project_name_for_key(db, project_key);
    let statuses = store::list_statuses(db, project_key);
    children
        .iter()
        .map(|c| {
            let sid = c["statusId"].as_str().unwrap_or_default();
            let status_name = statuses
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Unknown status".into());
            ChildLine {
                reference: format_task_ref(c["number"].as_i64().unwrap_or(0), &project_name),
                title: c["title"].as_str().unwrap_or_default().to_owned(),
                status_name,
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct StatusUndo {
    pub task_id: String,
    pub title: String,
    pub from_status_id: String,
    pub revision_after: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultView {
    pub task_id: String,
    pub ask_tell: bool,
    pub change: StatusChange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeckView {
    Card { task_id: String, revision: i64, note: Option<String> },
    Result(ResultView),
    Children { task_id: String, back: ResultView },
    Empty { finished: bool },
}

impl DeckView {
    pub fn task_id(&self) -> Option<&str> {
        match self {
            DeckView::Card { task_id, .. }
            | DeckView::Result(ResultView { task_id, .. })
            | DeckView::Children { task_id, .. } => Some(task_id),
            DeckView::Empty { .. } => None,
        }
    }
}

pub struct Deck {
    pub id: String,
    pub chat_id: String,
    pub message_id: Option<i64>,
    pub project_key: Option<String>,
    pub task_ids: Vec<String>,
    pub index: usize,
    pub view: DeckView,
    pub undo: Option<StatusUndo>,
    pub asked: std::collections::HashSet<String>,
    pub cancel_advance: Option<Cancel>,
    pub seq: u64,
}

impl Deck {
    pub fn group(&self) -> String {
        format!("tasks:{}:{}", self.id, self.seq)
    }

    pub fn cancel_timer(&mut self) {
        if let Some(cancel) = self.cancel_advance.take() {
            cancel();
        }
    }
}

/// Ordered store of open `/tasks` decks (oldest first, capped at `MAX_DECKS`).
#[derive(Default)]
pub struct DeckStore {
    decks: Vec<Deck>,
}

impl DeckStore {
    pub fn create(
        &mut self,
        chat_id: &str,
        project_key: Option<String>,
        task_ids: Vec<String>,
        mut on_evicted: impl FnMut(&Deck),
    ) -> String {
        while self.decks.len() >= MAX_DECKS {
            let mut old = self.decks.remove(0);
            old.cancel_timer();
            on_evicted(&old);
        }
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        self.decks.push(Deck {
            id: id.clone(),
            chat_id: chat_id.to_owned(),
            message_id: None,
            project_key,
            task_ids,
            index: 0,
            view: DeckView::Empty { finished: false },
            undo: None,
            asked: Default::default(),
            cancel_advance: None,
            seq: 0,
        });
        id
    }

    pub fn get(&self, id: &str, chat_id: &str) -> Option<&Deck> {
        self.decks.iter().find(|d| d.id == id && d.chat_id == chat_id)
    }

    pub fn get_mut(&mut self, id: &str, chat_id: &str) -> Option<&mut Deck> {
        self.decks.iter_mut().find(|d| d.id == id && d.chat_id == chat_id)
    }

    pub fn task_at(&self, chat_id: &str, message_id: i64) -> Option<String> {
        self.decks
            .iter()
            .find(|d| d.chat_id == chat_id && d.message_id == Some(message_id))
            .and_then(|d| d.view.task_id().map(str::to_owned))
    }

    pub fn drop_id(&mut self, id: &str) -> Option<Deck> {
        let pos = self.decks.iter().position(|d| d.id == id)?;
        let mut deck = self.decks.remove(pos);
        deck.cancel_timer();
        Some(deck)
    }

    pub fn drop_chat(&mut self, chat_id: &str) -> Vec<Deck> {
        let mut dropped = Vec::new();
        let mut i = 0;
        while i < self.decks.len() {
            if self.decks[i].chat_id == chat_id {
                let mut d = self.decks.remove(i);
                d.cancel_timer();
                dropped.push(d);
            } else {
                i += 1;
            }
        }
        dropped
    }

    pub fn clear(&mut self) -> Vec<Deck> {
        let mut all = std::mem::take(&mut self.decks);
        for d in &mut all {
            d.cancel_timer();
        }
        all
    }
}
