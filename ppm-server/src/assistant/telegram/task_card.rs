//! Pure Telegram HTML formatting for PPM Tasks (`assistant-telegram-task-card.ts`,
//! `shared/ppm-tasks-waiting.ts`, `shared/ppm-task-link-href.ts`).
//!
//! Every user- or AI-written string passes through `card_format::clean` (hidden characters
//! revealed, secrets redacted and counted, HTML escaped) before any tag wraps it. A title-only
//! project (`Detail::Title`) shows only the ref, title, project, and urgency.
use super::{
    card_format::{clean as clean_raw, one_line, visible_length, Detail, TELEGRAM_CARD_ROOM},
    followup_format::is_public_https_url,
};
use crate::notifications::format::{escape_html, truncate_text};
use regex::Regex;
use std::sync::LazyLock;

const TITLE_MAX: usize = 200;
const LINE_MAX: usize = 300;
const LINKS_SHOWN: usize = 3;
const CHILDREN_SHOWN: usize = 10;
pub const STATUS_BUTTONS_MAX: usize = 6;
pub const ME_MEMBER_ID: &str = "me";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;

pub fn urgency_label(urgency: &str) -> &'static str {
    match urgency {
        "now" => "Now",
        "today" => "Today",
        "week" => "This week",
        _ => "Later",
    }
}

pub fn importance_label(importance: &str) -> &'static str {
    match importance {
        "must" => "Must",
        "should" => "Should",
        _ => "Nice to have",
    }
}

pub fn type_label(kind: &str) -> String {
    match kind {
        "task" => "Task".into(),
        "decision" => "Decision".into(),
        "reply" => "Reply".into(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitingUntil {
    Due { due_date: String },
    For { since: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingDetail {
    pub label: String,
    pub name: Option<String>,
    pub mine: bool,
    pub until: Option<WaitingUntil>,
}

/// Computes `WaitingDetail` from task fields (TS `shared/ppm-tasks-waiting.ts`).
pub fn waiting_detail(
    base_group: &str,
    waiting_on_member_id: Option<&str>,
    waiting_since: Option<i64>,
    waiting_started_at: Option<i64>,
    due_date: Option<&str>,
    status_name: Option<&str>,
    name_of: impl Fn(&str) -> Option<String>,
) -> Option<WaitingDetail> {
    if base_group == "closed" {
        return None;
    }
    let waiting_on = waiting_on_member_id.filter(|s| !s.is_empty());
    if base_group != "waiting" && waiting_on.is_none() {
        return None;
    }
    let mine = waiting_on == Some(ME_MEMBER_ID);
    let name: Option<String> = match waiting_on {
        None => None,
        Some(ME_MEMBER_ID) => Some("you".into()),
        Some(id) => Some(
            name_of(id)
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned(),
        ),
    };
    let since = if base_group == "waiting" {
        waiting_started_at.filter(|&v| v != 0).or(waiting_since.filter(|&v| v != 0))
    } else {
        waiting_since.filter(|&v| v != 0).or(waiting_started_at.filter(|&v| v != 0))
    };
    let until = match due_date.filter(|s| !s.is_empty()) {
        Some(d) => Some(WaitingUntil::Due { due_date: d.to_owned() }),
        None => since.map(|s| WaitingUntil::For { since: s }),
    };
    let own = status_name.map(one_line).filter(|s| !s.is_empty());
    let word = match own.as_deref() {
        Some(o) if base_group == "waiting" && !o.eq_ignore_ascii_case("waiting") => o.to_owned(),
        _ => "Waiting".to_owned(),
    };
    let label = match name.as_deref() {
        Some(who) => format!("{word} on {who}"),
        None => word,
    };
    Some(WaitingDetail { label, name, mine, until })
}

fn days_between(from: &str, to: &str) -> Option<i64> {
    let a: jiff::civil::Date = from.parse().ok()?;
    let b: jiff::civil::Date = to.parse().ok()?;
    Some((b - a).get_days() as i64)
}

/// "Overdue (2026-11-14)", "Due today", "Due tomorrow", "Due in 3 days", "Due 2026-12-01".
pub fn due_text(due_date: &str, today: &str) -> String {
    let Some(days) = days_between(today, due_date) else {
        return format!("Due {due_date}");
    };
    if days < 0 {
        format!("Overdue ({due_date})")
    } else if days == 0 {
        "Due today".into()
    } else if days == 1 {
        "Due tomorrow".into()
    } else if days < 7 {
        format!("Due in {days} days")
    } else {
        format!("Due {due_date}")
    }
}

/// "2 days", "1 day", "5 hours", "1 hour" (at least one hour).
pub fn waited_for(since: i64, now: i64) -> String {
    let delta = now - since;
    let days = delta.div_euclid(DAY_MS);
    if days >= 1 {
        return format!("{days} day{}", if days == 1 { "" } else { "s" });
    }
    let hours = delta.div_euclid(HOUR_MS).max(1);
    format!("{hours} hour{}", if hours == 1 { "" } else { "s" })
}

pub fn waiting_until_text(until: Option<&WaitingUntil>, today: &str, now: i64) -> Option<String> {
    match until? {
        WaitingUntil::Due { due_date } => Some(due_text(due_date, today)),
        WaitingUntil::For { since } => Some(format!("for {}", waited_for(*since, now))),
    }
}

static JIRA_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9]{0,19}-\d{1,9}$").unwrap());
static PR_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)#(\d{1,9})$").unwrap());

fn safe_web_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.as_str().to_owned())
}

fn jira_site_url(base_url: Option<&str>) -> Option<String> {
    let href = safe_web_url(base_url?)?;
    let parsed = url::Url::parse(&href).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some_and(|p| !p.is_empty()) {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return None;
    }
    Some(format!("{origin}{}", parsed.path().trim_end_matches('/')))
}

/// Web href for a task link (`shared/ppm-task-link-href.ts`).
pub fn task_link_web_href(kind: &str, reference: &str, jira_site: Option<&str>) -> Option<String> {
    match kind {
        "url" => safe_web_url(reference),
        "pr" => {
            let caps = PR_REF_RE.captures(reference.trim())?;
            Some(format!("https://github.com/{}/{}/pull/{}", &caps[1], &caps[2], &caps[3]))
        }
        "jira" => {
            let trimmed = reference.trim();
            if !JIRA_KEY_RE.is_match(trimmed) {
                return None;
            }
            let site = jira_site_url(jira_site)?;
            Some(format!("{site}/browse/{}", trimmed.to_ascii_uppercase()))
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCardLinkLine {
    pub text: String,
    pub href: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCardFacts {
    pub reference: String,
    pub project_name: String,
    pub title: String,
    pub task_type: String,
    pub status_name: String,
    pub closed: bool,
    pub urgency: String,
    pub urgency_raised: bool,
    pub importance: String,
    pub due_date: Option<String>,
    pub assignee: Option<String>,
    pub waiting: Option<WaitingDetail>,
    pub next_step: Option<String>,
    pub link_lines: Vec<TaskCardLinkLine>,
}

#[derive(Clone, Copy, Debug)]
pub struct CardContext<'a> {
    pub detail: Detail,
    pub today: &'a str,
    pub now: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct DeckPos {
    pub index: usize,
    pub total: usize,
}

fn clean(text: &str, hidden: &mut usize, max: usize) -> String {
    clean_raw(&truncate_text(&one_line(text), max), hidden)
}

pub fn waiting_line_html(w: &WaitingDetail, today: &str, now: i64, hidden: &mut usize) -> String {
    let words = clean(&w.label, hidden, 120);
    let head = if w.mine { format!("✋ <b>{words}</b>") } else { format!("⏳ {words}") };
    match waiting_until_text(w.until.as_ref(), today, now) {
        Some(until) => format!("{head} · {until}"),
        None => head,
    }
}

fn hidden_line(hidden: usize) -> Option<String> {
    (hidden > 0).then(|| {
        format!(
            "<i>🔒 {hidden} secret-looking value{} hidden.</i>",
            if hidden == 1 { "" } else { "s" }
        )
    })
}

fn fit(mut lines: Vec<String>) -> String {
    while lines.len() > 2 && visible_length(&lines.join("\n")) > TELEGRAM_CARD_ROOM {
        lines.pop();
    }
    lines.join("\n")
}

fn link_line_html(link: &TaskCardLinkLine, hidden: &mut usize) -> String {
    let shown = clean(&link.text, hidden, LINE_MAX);
    if let Some(href) = link.href.as_deref().filter(|h| is_public_https_url(h)) {
        if let Ok(parsed) = url::Url::parse(href) {
            return format!("<a href=\"{}\">{shown}</a>", escape_html(parsed.as_str()));
        }
    }
    shown
}

fn code_title_html(reference: &str, title_html: &str, hidden: &mut usize) -> String {
    format!("<code>{}</code> {title_html}", clean(reference, hidden, 60))
}

fn fact_lines(f: &TaskCardFacts, ctx: CardContext<'_>, hidden: &mut usize, with_status: bool) -> Vec<String> {
    let project = clean(&f.project_name, hidden, 100);
    let urgency = format!(
        "<b>{}</b>{}",
        urgency_label(&f.urgency),
        if f.urgency_raised { " (due date)" } else { "" }
    );
    let title_html = format!("<b>{}</b>", clean(&f.title, hidden, TITLE_MAX));
    let mut lines = vec![code_title_html(&f.reference, &title_html, hidden)];
    if ctx.detail == Detail::Title {
        lines.push(format!("{project} · {urgency}"));
        return lines;
    }
    let mut head = Vec::new();
    if f.task_type != "task" {
        head.push(type_label(&f.task_type));
    }
    head.push(project);
    head.push(urgency);
    head.push(importance_label(&f.importance).to_owned());
    if with_status {
        head.push(clean(&f.status_name, hidden, 60));
    }
    lines.push(head.join(" · "));

    let due_shown = matches!(f.waiting.as_ref().and_then(|w| w.until.as_ref()), Some(WaitingUntil::Due { .. }));
    let mut when = Vec::new();
    if let Some(due) = f.due_date.as_deref().filter(|_| !due_shown) {
        when.push(due_text(due, ctx.today));
    }
    if let Some(assignee) = f.assignee.as_deref() {
        when.push(clean(assignee, hidden, 80));
    }
    if !when.is_empty() {
        lines.push(when.join(" · "));
    }
    if let Some(w) = &f.waiting {
        lines.push(waiting_line_html(w, ctx.today, ctx.now, hidden));
    }
    for link in f.link_lines.iter().take(LINKS_SHOWN) {
        lines.push(link_line_html(link, hidden));
    }
    if let Some(next_step) = f.next_step.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("<i>Next: {}</i>", clean(next_step, hidden, LINE_MAX)));
    }
    lines
}

pub fn snoozed_line(snoozed: usize) -> Option<String> {
    (snoozed > 0).then(|| {
        format!("💤 <i>{snoozed} snoozed — hidden until their day or a link change; see them in PPM.</i>")
    })
}

pub fn deck_card_html(
    f: &TaskCardFacts,
    pos: DeckPos,
    ctx: CardContext<'_>,
    note: Option<&str>,
    snoozed: usize,
) -> String {
    let mut hidden = 0usize;
    let mut lines = Vec::new();
    if let Some(note) = note {
        lines.push(format!("⚠️ <i>{}</i>", clean(note, &mut hidden, LINE_MAX)));
    }
    lines.push(format!("<i>{} of {} · What to do first</i>", pos.index + 1, pos.total));
    lines.extend(fact_lines(f, ctx, &mut hidden, true));
    if let Some(h) = hidden_line(hidden) {
        lines.push(h);
    }
    if let Some(s) = snoozed_line(snoozed) {
        lines.push(s);
    }
    fit(lines)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChange {
    pub from: String,
    pub to: String,
    pub at: String,
    pub open_children: usize,
    pub manager_line: Option<String>,
}

pub fn status_result_html(f: &TaskCardFacts, pos: DeckPos, change: &StatusChange) -> String {
    let mut hidden = 0usize;
    let title = clean(&f.title, &mut hidden, TITLE_MAX);
    let title_html = if f.closed {
        format!("<b><s>{title}</s></b>")
    } else {
        format!("<b>{title}</b>")
    };
    let children = if change.open_children > 0 {
        format!(
            " {} child task{} still open.",
            change.open_children,
            if change.open_children == 1 { " is" } else { "s are" }
        )
    } else {
        String::new()
    };
    let mut lines = vec![
        format!("<i>{} of {} · What to do first</i>", pos.index + 1, pos.total),
        code_title_html(&f.reference, &title_html, &mut hidden),
        format!(
            "Status: {} → <b>{}</b>",
            clean(&change.from, &mut hidden, 60),
            clean(&change.to, &mut hidden, 60)
        ),
        format!("<i>By you from Telegram, {}.{children}</i>", change.at),
    ];
    if let Some(mgr) = change.manager_line.as_deref() {
        lines.push(format!("<i>{}</i>", clean(mgr, &mut hidden, LINE_MAX)));
    }
    if let Some(h) = hidden_line(hidden) {
        lines.push(h);
    }
    fit(lines)
}

pub fn deck_empty_html(project_name: Option<&str>, finished: bool, snoozed: usize) -> String {
    let mut hidden = 0usize;
    let where_str = match project_name {
        Some(name) => format!(" in {}", clean_raw(name, &mut hidden)),
        None => String::new(),
    };
    let text = if finished {
        format!(
            "✅ <b>That was the last one.</b>\nNo more open tasks{where_str} in this list. Send /tasks for a fresh one."
        )
    } else {
        format!("No open tasks{where_str}.")
    };
    match snoozed_line(snoozed) {
        Some(s) => format!("{text}\n{s}"),
        None => text,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildLine {
    pub reference: String,
    pub title: String,
    pub status_name: String,
}

pub fn children_html(parent_ref: Option<&str>, parent_title: &str, children: &[ChildLine]) -> String {
    let mut hidden = 0usize;
    let of = clean(parent_title, &mut hidden, TITLE_MAX);
    let head_title = format!("<b>{of}</b>");
    let head = match parent_ref {
        Some(r) => format!("<b>Open child tasks of</b> {}", code_title_html(r, &head_title, &mut hidden)),
        None => format!("<b>Open child tasks of</b> {head_title}"),
    };
    let mut lines = vec![head];
    for c in children.iter().take(CHILDREN_SHOWN) {
        let title_clean = clean(&c.title, &mut hidden, 120);
        let status_clean = clean(&c.status_name, &mut hidden, 60);
        lines.push(format!("• {} — {status_clean}", code_title_html(&c.reference, &title_clean, &mut hidden)));
    }
    if children.len() > CHILDREN_SHOWN {
        lines.push(format!("<i>…and {} more in PPM.</i>", children.len() - CHILDREN_SHOWN));
    }
    if children.is_empty() {
        lines.push("<i>None are open any more.</i>".into());
    }
    if let Some(h) = hidden_line(hidden) {
        lines.push(h);
    }
    fit(lines)
}

pub fn created_card_html(
    f: &TaskCardFacts,
    ctx: CardContext<'_>,
    manager_line: Option<&str>,
    note: Option<&str>,
    undone: bool,
) -> String {
    let mut hidden = 0usize;
    let project = clean(&f.project_name, &mut hidden, 100);
    if undone {
        let title_html = format!("<b><s>{}</s></b>", clean(&f.title, &mut hidden, TITLE_MAX));
        return fit(vec![
            format!("<i>Created in {project}</i>"),
            code_title_html(&f.reference, &title_html, &mut hidden),
            "<i>Undone: the task was removed.</i>".into(),
        ]);
    }
    let mut facts = fact_lines(f, ctx, &mut hidden, false);
    if ctx.detail == Detail::Full && facts.len() > 1 {
        facts[1] = format!(
            "{} · <b>{}</b> · {} · {}",
            type_label(&f.task_type),
            urgency_label(&f.urgency),
            importance_label(&f.importance),
            clean(&f.status_name, &mut hidden, 60)
        );
    }
    let mut lines = Vec::new();
    if let Some(n) = note {
        lines.push(format!("⚠️ <i>{}</i>", clean(n, &mut hidden, LINE_MAX)));
    }
    lines.push(format!("<i>Created in {project}</i>"));
    lines.extend(facts);
    if let Some(mgr) = manager_line {
        lines.push(format!("<i>{}</i>", clean(mgr, &mut hidden, LINE_MAX)));
    }
    if let Some(h) = hidden_line(hidden) {
        lines.push(h);
    }
    fit(lines)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChoice {
    pub id: String,
    pub name: String,
    pub base_group: String,
    pub closed_as: Option<String>,
}

/// The statuses a card offers as buttons: the project's own, in its order, without the current one,
/// at most six, with "closed as done" last.
pub fn status_choices<'a>(statuses: &'a [StatusChoice], current_id: &str) -> Vec<&'a StatusChoice> {
    let others: Vec<&StatusChoice> = statuses.iter().filter(|s| s.id != current_id).collect();
    let done: Vec<&StatusChoice> = others
        .iter()
        .copied()
        .filter(|s| s.base_group == "closed" && s.closed_as.as_deref() == Some("done"))
        .collect();
    let rest: Vec<&StatusChoice> = others
        .iter()
        .copied()
        .filter(|s| !(s.base_group == "closed" && s.closed_as.as_deref() == Some("done")))
        .collect();
    let room = STATUS_BUTTONS_MAX - done.len().min(1);
    let mut out = Vec::with_capacity(STATUS_BUTTONS_MAX);
    out.extend(rest.into_iter().take(room));
    out.extend(done.into_iter().take(1));
    out
}

pub fn in_rows<T: Clone>(items: &[T], per_row: usize) -> Vec<Vec<T>> {
    if per_row == 0 {
        return Vec::new();
    }
    items.chunks(per_row).map(|c| c.to_vec()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_794_812_400_000; // 2026-11-16T07:00:00Z
    const TODAY: &str = "2026-11-16";

    fn ctx(detail: Detail) -> CardContext<'static> {
        CardContext { detail, today: TODAY, now: NOW }
    }

    fn sample_facts() -> TaskCardFacts {
        TaskCardFacts {
            reference: "nxsys/12".into(),
            project_name: "nxsys".into(),
            title: "PSR Ireland bỏ sót payslip".into(),
            task_type: "task".into(),
            status_name: "In progress".into(),
            closed: false,
            urgency: "now".into(),
            urgency_raised: false,
            importance: "must".into(),
            due_date: Some("2026-11-17".into()),
            assignee: Some("Minh Anh".into()),
            waiting: None,
            next_step: Some("fix period-13 filter, get #2231 green.".into()),
            link_lines: vec![
                TaskCardLinkLine { text: "NX-6318 In Progress".into(), href: None },
                TaskCardLinkLine { text: "PR #2231 open · CI failing".into(), href: None },
            ],
        }
    }

    fn strip_tags(html: &str) -> String {
        let mut out = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(c),
                _ => {}
            }
        }
        out.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
    }

    #[test]
    fn deck_card_layout_escaping_redaction_and_detail() {
        let pos = DeckPos { index: 0, total: 14 };
        let html = deck_card_html(&sample_facts(), pos, ctx(Detail::Full), None, 0);
        assert!(html.contains("<code>nxsys/12</code> <b>PSR Ireland bỏ sót payslip</b>"));
        let lines: Vec<String> = strip_tags(&html).lines().map(str::to_owned).collect();
        assert_eq!(
            lines,
            vec![
                "1 of 14 · What to do first",
                "nxsys/12 PSR Ireland bỏ sót payslip",
                "nxsys · Now · Must · In progress",
                "Due tomorrow · Minh Anh",
                "NX-6318 In Progress",
                "PR #2231 open · CI failing",
                "Next: fix period-13 filter, get #2231 green.",
            ]
        );

        let mut esc = sample_facts();
        esc.reference = "a&b/3".into();
        esc.title = "a < b && <script>x</script>".into();
        esc.project_name = "p&q".into();
        esc.assignee = Some("<i>me</i>".into());
        esc.next_step = Some("use </b> here".into());
        let esc_html = deck_card_html(&esc, pos, ctx(Detail::Full), None, 0);
        assert!(esc_html.contains("<code>a&amp;b/3</code>"));
        let esc_text = strip_tags(&esc_html);
        assert!(esc_text.contains("a < b && <script>x</script>"));
        assert!(esc_text.contains("p&q"));
        assert!(esc_text.contains("<i>me</i>"));
        assert!(esc_text.contains("use </b> here"));

        let mut sec = sample_facts();
        sec.next_step = Some("rotate ghp_abcdefghijklmnopqrstuvwxyz0123456789 today".into());
        let sec_text = strip_tags(&deck_card_html(&sec, pos, ctx(Detail::Full), None, 0));
        assert!(!sec_text.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(sec_text.contains("secret-looking value hidden"));

        let title_only = strip_tags(&deck_card_html(&sample_facts(), pos, ctx(Detail::Title), None, 0));
        assert_eq!(
            title_only.lines().collect::<Vec<_>>(),
            vec![
                "1 of 14 · What to do first",
                "nxsys/12 PSR Ireland bỏ sót payslip",
                "nxsys · Now",
            ]
        );

        let long = "x".repeat(5000);
        let mut huge = sample_facts();
        huge.title = long.clone();
        huge.next_step = Some(long.clone());
        huge.assignee = Some(long.clone());
        huge.link_lines = vec![
            TaskCardLinkLine { text: long.clone(), href: None },
            TaskCardLinkLine { text: long.clone(), href: None },
            TaskCardLinkLine { text: long, href: None },
        ];
        let huge_html = deck_card_html(&huge, pos, ctx(Detail::Full), None, 0);
        assert!(visible_length(&huge_html) <= TELEGRAM_CARD_ROOM);

        let noted = strip_tags(&deck_card_html(
            &sample_facts(),
            pos,
            ctx(Detail::Full),
            Some("Changed elsewhere — here is the current state."),
            2,
        ));
        assert_eq!(noted.lines().next().unwrap(), "⚠️ Changed elsewhere — here is the current state.");
        assert!(noted.contains("2 snoozed"));
    }

    #[test]
    fn deck_card_links_allow_only_public_https_and_hide_in_title_only() {
        let pos = DeckPos { index: 0, total: 1 };
        let mut f = sample_facts();
        f.link_lines = vec![
            TaskCardLinkLine {
                text: "AL-6284 Dev Failed".into(),
                href: Some("https://alpha.atlassian.net/browse/AL-6284".into()),
            },
            TaskCardLinkLine {
                text: "PR #2424 open".into(),
                href: Some("https://github.com/alpha/beta-web/pull/2424?a=1&b=<2>".into()),
            },
            TaskCardLinkLine { text: "AL-7".into(), href: None },
        ];
        let html = deck_card_html(&f, pos, ctx(Detail::Full), None, 0);
        assert!(html.contains(r#"<a href="https://alpha.atlassian.net/browse/AL-6284">AL-6284 Dev Failed</a>"#));
        assert!(html.contains(r#"<a href="https://github.com/alpha/beta-web/pull/2424?a=1&amp;b=%3C2%3E">PR #2424 open</a>"#));
        assert!(strip_tags(&html).lines().any(|l| l == "AL-7"));

        let mut bad = sample_facts();
        bad.link_lines = vec![
            TaskCardLinkLine { text: "AL-1".into(), href: Some("javascript:alert(1)".into()) },
            TaskCardLinkLine { text: "AL-2".into(), href: Some("http://jira.alpha.example/browse/AL-2".into()) },
            TaskCardLinkLine { text: "AL-3".into(), href: Some("https://10.0.0.5/browse/AL-3".into()) },
        ];
        let bad_html = deck_card_html(&bad, pos, ctx(Detail::Full), None, 0);
        assert!(!bad_html.contains("<a "));
        assert!(strip_tags(&bad_html).contains("AL-1"));

        let title_html = deck_card_html(&f, pos, ctx(Detail::Title), None, 0);
        assert!(!title_html.contains("<a "));
        assert!(!title_html.contains("AL-6284"));
    }

    #[test]
    fn due_dates_status_result_children_created_and_choices() {
        assert_eq!(due_text("2026-11-14", TODAY), "Overdue (2026-11-14)");
        assert_eq!(due_text("2026-11-16", TODAY), "Due today");
        assert_eq!(due_text("2026-11-17", TODAY), "Due tomorrow");
        assert_eq!(due_text("2026-11-20", TODAY), "Due in 4 days");
        assert_eq!(due_text("2026-12-20", TODAY), "Due 2026-12-20");

        let pos = DeckPos { index: 0, total: 14 };
        let mut closed = sample_facts();
        closed.closed = true;
        let res_html = status_result_html(
            &closed,
            pos,
            &StatusChange {
                from: "In progress".into(),
                to: "Done".into(),
                at: "14:02".into(),
                open_children: 2,
                manager_line: Some("Sent to the <nxsys> manager.".into()),
            },
        );
        assert!(res_html.contains("<s>PSR Ireland bỏ sót payslip</s>"));
        let res_lines: Vec<String> = strip_tags(&res_html).lines().map(str::to_owned).collect();
        assert_eq!(
            res_lines,
            vec![
                "1 of 14 · What to do first",
                "nxsys/12 PSR Ireland bỏ sót payslip",
                "Status: In progress → Done",
                "By you from Telegram, 14:02. 2 child tasks are still open.",
                "Sent to the <nxsys> manager.",
            ]
        );

        let many: Vec<ChildLine> = (0..12)
            .map(|i| ChildLine {
                reference: format!("nxsys/{}", i + 20),
                title: format!("Child {i}"),
                status_name: "To do".into(),
            })
            .collect();
        let ch_html = children_html(Some("nxsys/19"), "Parent & co", &many);
        assert!(ch_html.contains("<code>nxsys/20</code> Child 0"));
        let ch_text = strip_tags(&ch_html);
        assert!(ch_text.contains("Open child tasks of nxsys/19 Parent & co"));
        assert!(ch_text.contains("• nxsys/20 Child 0 — To do"));
        assert!(ch_text.contains("…and 2 more in PPM."));

        let mut cf = sample_facts();
        cf.reference = "ppm/88".into();
        cf.project_name = "ppm".into();
        cf.title = "Viết lại hướng dẫn cài đặt".into();
        cf.urgency = "week".into();
        cf.importance = "should".into();
        cf.status_name = "Backlog".into();
        cf.due_date = None;
        cf.assignee = None;
        cf.link_lines.clear();
        cf.next_step = None;
        let c_lines: Vec<String> = strip_tags(&created_card_html(
            &cf,
            ctx(Detail::Full),
            Some("The ppm manager chat was told."),
            None,
            false,
        ))
        .lines()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            c_lines,
            vec![
                "Created in ppm",
                "ppm/88 Viết lại hướng dẫn cài đặt",
                "Task · This week · Should · Backlog",
                "The ppm manager chat was told.",
            ]
        );
        let c_title = strip_tags(&created_card_html(&sample_facts(), ctx(Detail::Title), None, None, false));
        assert_eq!(
            c_title.lines().collect::<Vec<_>>(),
            vec!["Created in nxsys", "nxsys/12 PSR Ireland bỏ sót payslip", "nxsys · Now"]
        );
        let c_undone = created_card_html(&sample_facts(), ctx(Detail::Full), None, None, true);
        assert!(c_undone.contains("<s>"));
        assert!(strip_tags(&c_undone).contains("Undone: the task was removed."));

        let s = |id: &str, grp: &str, ca: Option<&str>| StatusChoice {
            id: id.into(),
            name: id.into(),
            base_group: grp.into(),
            closed_as: ca.map(str::to_owned),
        };
        let proj = vec![
            s("todo", "not_started", None),
            s("doing", "active", None),
            s("review", "active", None),
            s("waiting", "waiting", None),
            s("staging", "waiting", None),
            s("done", "closed", Some("done")),
            s("dropped", "closed", Some("dropped")),
            s("later", "not_started", None),
        ];
        let ids: Vec<&str> = status_choices(&proj, "doing").into_iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["todo", "review", "waiting", "staging", "dropped", "done"]);
        assert!(!status_choices(&proj, "done").into_iter().any(|c| c.id == "done"));
    }

    #[test]
    fn waiting_line_marks_user_escapes_names_and_respects_detail() {
        let pos = DeckPos { index: 2, total: 9 };
        let base = || TaskCardFacts {
            reference: "nxsys/7".into(),
            project_name: "nxsys".into(),
            title: "Payslip wording".into(),
            task_type: "task".into(),
            status_name: "Waiting".into(),
            closed: false,
            urgency: "today".into(),
            urgency_raised: false,
            importance: "should".into(),
            due_date: None,
            assignee: None,
            waiting: None,
            next_step: None,
            link_lines: Vec::new(),
        };

        let mut on_you = base();
        on_you.due_date = Some("2026-11-17".into());
        on_you.waiting = Some(WaitingDetail {
            label: "Waiting on you".into(),
            name: Some("you".into()),
            mine: true,
            until: Some(WaitingUntil::Due { due_date: "2026-11-17".into() }),
        });
        let html = deck_card_html(&on_you, pos, ctx(Detail::Full), None, 0);
        assert!(html.contains("✋ <b>Waiting on you</b> · Due tomorrow"));
        assert_eq!(
            strip_tags(&html).lines().collect::<Vec<_>>(),
            vec![
                "3 of 9 · What to do first",
                "nxsys/7 Payslip wording",
                "nxsys · Today · Should · Waiting",
                "✋ Waiting on you · Due tomorrow",
            ]
        );

        let mut on_viet = base();
        on_viet.waiting = Some(WaitingDetail {
            label: "Waiting on Việt".into(),
            name: Some("Việt".into()),
            mine: false,
            until: Some(WaitingUntil::For { since: NOW - 2 * DAY_MS }),
        });
        let viet_html = deck_card_html(&on_viet, pos, ctx(Detail::Full), None, 0);
        assert!(strip_tags(&viet_html).contains("⏳ Waiting on Việt · for 2 days"));
        assert!(!viet_html.contains("<b>Waiting on"));

        let mut blocked = base();
        blocked.status_name = "Blocked".into();
        blocked.waiting = waiting_detail("waiting", Some("m1"), None, None, None, Some("Blocked"), |_| {
            Some("<Ops & co>".into())
        });
        let blocked_html = deck_card_html(&blocked, pos, ctx(Detail::Full), None, 0);
        assert!(strip_tags(&blocked_html).ends_with("⏳ Blocked on <Ops & co>"));

        let hidden = deck_card_html(&on_you, pos, ctx(Detail::Title), None, 0);
        assert!(!strip_tags(&hidden).contains("Waiting on"));
    }
}
