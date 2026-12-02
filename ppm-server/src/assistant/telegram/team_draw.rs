//! What a `/team` deck's message shows and the buttons under it (`assistant-telegram-team-draw.ts`).
//!
//! - list: the members of the chart in chart order (indented under who they report to), ten to a
//!   page, with a button per member, paging, the project filter and Refresh. Each member's name is
//!   a link that opens its chat straight in PPM when PPM has a public https address.
//! - detail: one member — who it reports to, its department, what it is working on, its schedules
//!   and rule lines — with Open in PPM, Back and Refresh.
//!
//! A project set to Telegram detail `"title"` shows an agent's name, state and chart position;
//! never a chat title, task or schedule. Every string is redacted BEFORE truncating, then cleaned
//! and HTML-escaped.
use super::{
    card_format::{clean as clean_raw, one_line, Detail},
    followup_format::{is_public_https_url, PlacedLink},
    redact::redact_for_telegram,
    task_card::in_rows,
    task_common::button_text,
    team_list::{page_of, team_project_names, team_rows, OrgChatState, TeamRow, TEAM_PAGE_SIZE},
};
use crate::notifications::format::{escape_html, truncate_text};
use serde_json::{json, Value};
use std::collections::HashMap;

const LEGEND: &str = "🟢 working · 🔴 needs you · ⚪ idle";
const FILTER_PROJECTS_MAX: usize = 11;
const ROLE_MAX: usize = 40;
const CHAT_TITLE_MAX: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamOp {
    Open,
    Prev,
    Next,
    Position,
    Filter,
    Back,
    Refresh,
}

/// A `/team` deck button press (`TeamPress` in `assistant-telegram-actions.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamPress {
    pub ref_id: String,
    pub op: TeamOp,
    pub session_id: Option<String>,
    pub project_name: Option<String>,
}

/// What a deck is looking at; `page` and the filter survive a refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamDeckView {
    pub project_name: Option<String>,
    pub page: usize,
    pub detail: Option<String>,
}

pub struct TeamDrawContext<'a> {
    pub view: &'a Value,
    /// How much of a project's members may reach the phone.
    pub detail_of: &'a dyn Fn(&str) -> Detail,
    /// Merged rule line count for a member session.
    pub rule_lines_of: &'a dyn Fn(&str) -> u64,
    /// The link that opens the member in PPM, for the detail card.
    pub link: Option<&'a PlacedLink>,
    /// Chat links of the list's members by session id; only public https links are drawn.
    pub row_links: Option<&'a HashMap<String, String>>,
    /// A note above the card (`"That agent is no longer on the team."`).
    pub note: Option<&'a str>,
}

pub struct DrawnTeam {
    pub html: String,
    pub rows: Vec<Vec<Value>>,
    pub view: TeamDeckView,
}

fn state_icon(s: OrgChatState) -> &'static str {
    match s {
        OrgChatState::Working => "🟢",
        OrgChatState::Needs => "🔴",
        OrgChatState::Idle => "⚪",
    }
}

fn state_word(s: OrgChatState) -> &'static str {
    match s {
        OrgChatState::Working => "working",
        OrgChatState::Needs => "needs you",
        OrgChatState::Idle => "idle",
    }
}

/// Redacted before cutting: a cut through a secret leaves a prefix no pattern recognises.
fn clean_cell(text: &str, max: usize, hidden: &mut usize) -> String {
    let redacted = one_line(&redact_for_telegram(text));
    clean_raw(&truncate_text(&redacted, max), hidden)
}

/// The member the deck's detail card names, if it is still on the team.
pub fn find_team_row(view: &Value, session_id: &str) -> Option<TeamRow> {
    team_rows(view, None).into_iter().find(|r| r.session_id == session_id)
}

pub fn draw_team(
    deck: &TeamDeckView,
    ctx: &TeamDrawContext<'_>,
    key: &dyn Fn(&str, TeamOp, Option<String>, Option<String>) -> Value,
) -> DrawnTeam {
    let mut hidden = 0usize;
    let mut current = deck.clone();
    let mut note = ctx.note;
    if let Some(ref sid) = current.detail {
        if let Some(row) = find_team_row(ctx.view, sid) {
            let (html, rows) = detail_card(&row, ctx, note, key, &mut hidden);
            return DrawnTeam { html, rows, view: current };
        }
        // The member left the team since the card was drawn: back to the list, with a word about it.
        current.detail = None;
        note = Some("That agent is no longer on the team.");
    }
    let (html, rows) = list_card(&mut current, ctx, note, key, &mut hidden);
    DrawnTeam { html, rows, view: current }
}

fn list_card(
    deck: &mut TeamDeckView,
    ctx: &TeamDrawContext<'_>,
    note: Option<&str>,
    key: &dyn Fn(&str, TeamOp, Option<String>, Option<String>) -> Value,
    hidden: &mut usize,
) -> (String, Vec<Vec<Value>>) {
    let names = team_project_names(ctx.view);
    // A filter on a project that has no one any more shows that, rather than quietly widening.
    let all = team_rows(ctx.view, deck.project_name.as_deref());
    let paged = page_of(&all, deck.page);
    deck.page = paged.page;

    let head = format!(
        "👥 <b>Team</b>{}{}",
        deck.project_name
            .as_deref()
            .map(|p| format!(" · {}", clean_cell(p, 40, hidden)))
            .unwrap_or_default(),
        if paged.pages > 1 {
            format!(" · {} / {}", paged.page + 1, paged.pages)
        } else {
            String::new()
        }
    );
    let mut lines = vec![head];
    if let Some(n) = note {
        lines.push(format!("<i>{}</i>", clean_cell(n, 120, hidden)));
    }
    if all.is_empty() {
        lines.push(String::new());
        lines.push(
            if deck.project_name.is_some() {
                "No one is on this project's team yet."
            } else {
                "No one is on the team yet."
            }
            .to_owned(),
        );
    } else {
        let mut project: Option<&str> = None;
        for (i, row) in paged.rows.iter().enumerate() {
            if deck.project_name.is_none() && project != Some(row.project_name.as_str()) {
                project = Some(row.project_name.as_str());
                lines.push(String::new());
                lines.push(format!("<b>{}</b>", clean_cell(&row.project_name, 40, hidden)));
            }
            let link = ctx.row_links.and_then(|m| m.get(&row.session_id)).map(String::as_str);
            lines.push(row_line(
                row,
                paged.page * TEAM_PAGE_SIZE + i + 1,
                (ctx.detail_of)(&row.project_name),
                link,
                hidden,
            ));
        }
        lines.push(String::new());
        lines.push(LEGEND.to_owned());
    }

    let members: Vec<Value> = paged
        .rows
        .iter()
        .map(|row| {
            let label = button_text(&format!("{} {}", state_icon(row.state), row.role), 22);
            key(&label, TeamOp::Open, Some(row.session_id.clone()), None)
        })
        .collect();
    let mut rows = in_rows(&members, 2);
    if paged.pages > 1 {
        rows.push(vec![
            key("‹", TeamOp::Prev, None, None),
            key(&format!("{} / {}", paged.page + 1, paged.pages), TeamOp::Position, None, None),
            key("›", TeamOp::Next, None, None),
        ]);
    }
    rows.extend(filter_rows(deck, &names, key));
    rows.push(vec![key("↻ Refresh", TeamOp::Refresh, None, None)]);
    (lines.join("\n"), rows)
}

fn row_line(row: &TeamRow, n: usize, detail: Detail, link: Option<&str>, hidden: &mut usize) -> String {
    // A visible branch mark: Telegram may trim or collapse plain leading spaces.
    let indent = if row.depth > 0 {
        format!("{}└ ", "\u{00a0}\u{00a0}".repeat(row.depth - 1))
    } else {
        String::new()
    };
    // Telegram refuses a whole message over a link it does not accept, so only a public https one is drawn.
    let name = format!("<b>{}</b>", clean_cell(&row.role, ROLE_MAX, hidden));
    let named = match link.filter(|u| is_public_https_url(u)) {
        Some(url) => format!("<a href=\"{}\">{name}</a>", escape_html(url)),
        None => name,
    };
    let mut parts = vec![format!("{} {named}", state_icon(row.state))];
    if detail == Detail::Full {
        if let Some(title) = row.chat_title.as_deref().filter(|t| !t.is_empty()) {
            parts.push(clean_cell(title, CHAT_TITLE_MAX, hidden));
        }
    }
    parts.push(state_word(row.state).to_owned());
    if row.child_chats > 0 {
        parts.push(format!("+{} chat{}", row.child_chats, if row.child_chats == 1 { "" } else { "s" }));
    }
    format!("{indent}{n}. {}", parts.join(" · "))
}

fn filter_rows(
    deck: &TeamDeckView,
    names: &[String],
    key: &dyn Fn(&str, TeamOp, Option<String>, Option<String>) -> Value,
) -> Vec<Vec<Value>> {
    let selected = deck.project_name.as_deref();
    // With a filter set the row stays, so "All" is always one tap away.
    if names.len() < 2 && selected.is_none() {
        return Vec::new();
    }
    let mark = |on: bool, text: &str| if on { format!("● {text}") } else { text.to_owned() };
    // The selected project's chip is always shown, even when it falls past the first chips.
    let mut shown: Vec<String> = names.iter().take(FILTER_PROJECTS_MAX).cloned().collect();
    if let Some(sel) = selected {
        if !shown.iter().any(|x| x == sel) {
            if shown.len() >= FILTER_PROJECTS_MAX {
                shown[FILTER_PROJECTS_MAX - 1] = sel.to_owned();
            } else {
                shown.push(sel.to_owned());
            }
        }
    }
    let mut buttons = Vec::with_capacity(shown.len() + 1);
    buttons.push(key(&mark(selected.is_none(), "All"), TeamOp::Filter, None, None));
    for n in shown {
        let label = mark(selected == Some(n.as_str()), &button_text(&n, 20));
        buttons.push(key(&label, TeamOp::Filter, None, Some(n)));
    }
    in_rows(&buttons, 4)
}

fn detail_card(
    row: &TeamRow,
    ctx: &TeamDrawContext<'_>,
    note: Option<&str>,
    key: &dyn Fn(&str, TeamOp, Option<String>, Option<String>) -> Value,
    hidden: &mut usize,
) -> (String, Vec<Vec<Value>>) {
    let full = (ctx.detail_of)(&row.project_name) == Detail::Full;
    let mut lines = vec![format!(
        "{} <b>{}</b> · {}",
        state_icon(row.state),
        clean_cell(&row.role, ROLE_MAX, hidden),
        state_word(row.state)
    )];
    if let Some(n) = note {
        lines.push(format!("<i>{}</i>", clean_cell(n, 120, hidden)));
    }
    if full {
        if let Some(title) = row.chat_title.as_deref().filter(|t| !t.is_empty()) {
            lines.push(clean_cell(title, CHAT_TITLE_MAX * 2, hidden));
        }
    }
    lines.push(String::new());
    lines.push(format!("Project: {}", clean_cell(&row.project_name, 40, hidden)));
    lines.push(format!("Reports to: {}", clean_cell(&row.reports_to, ROLE_MAX, hidden)));
    if let Some(dept) = row.department_name.as_deref().filter(|d| !d.is_empty()) {
        lines.push(format!("Department: {}", clean_cell(dept, 40, hidden)));
    }
    if full {
        let working = match &row.current_task {
            Some(t) => format!(
                "{} {}",
                clean_cell(&t.r#ref, 40, hidden),
                clean_cell(&t.title, 120, hidden)
            ),
            None => "nothing right now".to_owned(),
        };
        lines.push(format!("Working on: {working}"));
        lines.push(format!("Schedules: {}", row.schedules));
    }
    let rules = (ctx.rule_lines_of)(&row.session_id);
    lines.push(format!("Rules: {rules} line{}", if rules == 1 { "" } else { "s" }));
    if row.child_chats > 0 {
        lines.push(format!("Chats it started: {}", row.child_chats));
    }
    if let Some(inline) = ctx.link.and_then(|l| l.inline.as_deref()) {
        lines.push(String::new());
        lines.push(inline.to_owned());
    }

    let mut rows = Vec::new();
    if let Some((text, url)) = ctx.link.and_then(|l| l.button.as_ref()) {
        rows.push(vec![json!({"text": text, "url": url})]);
    }
    rows.push(vec![
        key("‹ Back", TeamOp::Back, None, None),
        key("↻ Refresh", TeamOp::Refresh, None, None),
    ]);
    (lines.join("\n"), rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::followup_format::{place_link, OPEN_IN_PPM};
    use serde_json::json;

    fn mk_key(text: &str, op: TeamOp, sid: Option<String>, proj: Option<String>) -> Value {
        json!({"text": text, "op": format!("{op:?}"), "sid": sid, "proj": proj})
    }

    #[test]
    fn redacts_before_truncating_and_respects_title_vs_full_detail_and_public_links() {
        let secret = "sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyzABCD";
        let view = json!({
            "enabled": true,
            "projects": [{
                "name": "alpha",
                "path": "/p/alpha",
                "departments": [{"id": "d1", "name": "Ops"}],
                "manager": {"sessionId": "m1", "providerId": "claude", "chatTitle": format!("Lead key {secret} tail"), "state": "working", "schedules": 3, "currentTask": {"id": "t1", "ref": "alpha/1", "title": format!("Rotate {secret}")}},
                "members": [{
                    "sessionId": "a1", "providerId": "codex", "title": "Ops Agent",
                    "chatTitle": "Secret chat title", "state": "needs", "schedules": 2,
                    "departmentId": "d1", "archivedAt": null,
                    "reportsTo": {"kind": "manager", "sessionId": "m1"},
                    "currentTask": {"id": "t2", "ref": "alpha/2", "title": "Fix prod"}
                }],
                "childCounts": {"m1": 1}
            }]
        });

        let mut row_links = HashMap::new();
        row_links.insert("m1".into(), "https://ppm.example.com/?project=alpha&openChat=claude%2Fm1".into());
        row_links.insert("a1".into(), "http://localhost:8080/?project=alpha&openChat=codex%2Fa1".into());

        // Full detail list: public HTTPS linked, localhost unlinked, secret redacted BEFORE 50-char cut.
        let drawn_full = draw_team(
            &TeamDeckView { project_name: None, page: 0, detail: None },
            &TeamDrawContext {
                view: &view,
                detail_of: &|_| Detail::Full,
                rule_lines_of: &|_| 4,
                link: None,
                row_links: Some(&row_links),
                note: None,
            },
            &mk_key,
        );
        assert!(drawn_full.html.contains("<a href=\"https://ppm.example.com/?project=alpha&amp;openChat=claude%2Fm1\"><b>Manager</b></a>"));
        assert!(!drawn_full.html.contains("localhost:8080"));
        assert!(!drawn_full.html.contains("sk-ant"), "must redact before truncating: {}", drawn_full.html);
        assert!(drawn_full.html.contains("[REDACTED]"));
        assert!(drawn_full.html.contains("\n└ 2. 🔴 <b>Ops Agent</b> · Secret chat title · needs you"));

        // Title-only detail card hides chatTitle, Working on, Schedules, keeps Rules + Open in PPM button.
        let placed = place_link("https://ppm.example.com/?project=alpha&openChat=codex%2Fa1", OPEN_IN_PPM);
        let drawn_title = draw_team(
            &TeamDeckView { project_name: None, page: 0, detail: Some("a1".into()) },
            &TeamDrawContext {
                view: &view,
                detail_of: &|_| Detail::Title,
                rule_lines_of: &|_| 1,
                link: Some(&placed),
                row_links: None,
                note: None,
            },
            &mk_key,
        );
        assert!(!drawn_title.html.contains("Secret chat title"));
        assert!(!drawn_title.html.contains("Working on:"));
        assert!(!drawn_title.html.contains("Schedules:"));
        assert!(drawn_title.html.contains("Department: Ops"));
        assert!(drawn_title.html.contains("Rules: 1 line"));
        assert_eq!(drawn_title.rows[0][0]["text"], OPEN_IN_PPM);

        // Missing member falls back to list with note.
        let missing = draw_team(
            &TeamDeckView { project_name: None, page: 0, detail: Some("gone".into()) },
            &TeamDrawContext {
                view: &view,
                detail_of: &|_| Detail::Full,
                rule_lines_of: &|_| 0,
                link: None,
                row_links: None,
                note: None,
            },
            &mk_key,
        );
        assert!(missing.view.detail.is_none());
        assert!(missing.html.contains("<i>That agent is no longer on the team.</i>"));
    }

    #[test]
    fn filter_chips_cap_at_eleven_and_keep_selected_project_visible() {
        let projects: Vec<Value> = (1..=13)
            .map(|i| {
                json!({
                    "name": format!("proj-{i:02}"),
                    "path": format!("/p/{i}"),
                    "departments": [],
                    "manager": {"sessionId": format!("m{i}"), "providerId": "claude", "chatTitle": null, "state": "idle", "schedules": 0, "currentTask": null},
                    "members": [],
                    "childCounts": {}
                })
            })
            .collect();
        let view = json!({"enabled": true, "projects": projects});
        let drawn = draw_team(
            &TeamDeckView { project_name: Some("proj-13".into()), page: 0, detail: None },
            &TeamDrawContext {
                view: &view,
                detail_of: &|_| Detail::Title,
                rule_lines_of: &|_| 0,
                link: None,
                row_links: None,
                note: None,
            },
            &mk_key,
        );
        let filter_labels: Vec<&str> = drawn
            .rows
            .iter()
            .flatten()
            .filter(|b| b["op"] == "Filter")
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(filter_labels.len(), 12, "All + 11 project chips");
        assert_eq!(filter_labels[0], "All");
        assert_eq!(*filter_labels.last().unwrap(), "● proj-13");
    }
}
