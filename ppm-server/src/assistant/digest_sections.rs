//! The four PPM-owned sections of the morning digest card (TS `digest-waiting-tasks.ts`,
//! `digest-resurfaced-tasks.ts`, `digest-voice-learned.ts`, `journal-digest.ts`).
//! PPM reads them directly from SQLite and settings when assembling the digest card;
//! none of these come from a model's words.
use super::digest;
use crate::voice_settings;
use rusqlite::{named_params, params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const DIGEST_WAITING_MAX: usize = 8;
pub const DIGEST_VOICE_LEARNED_MAX: usize = 30;
pub const DIGEST_SUGGESTION_PREVIEW_CHARS: usize = 140;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
const WEEK_MS: i64 = 7 * DAY_MS;

fn saved_zone(db: &Connection) -> String {
    let tz: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["timezone"].as_str().filter(|z| !z.is_empty()).map(str::to_owned));
    digest::digest_zone(tz.as_deref())
}

fn project_name_for_key(db: &Connection, project_key: &str) -> String {
    db.query_row(&crate::chat::remembered_approvals::key_join("SELECT name FROM projects WHERE path=?"), [project_key], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            project_key
                .rsplit('/')
                .find(|p| !p.is_empty())
                .unwrap_or(project_key)
                .to_owned()
        })
}

fn format_task_ref(number: i64, project: &str) -> String {
    if project.is_empty() {
        format!("#{number}")
    } else {
        format!("{project}/{number}")
    }
}

fn days_between(from: &str, to: &str) -> Option<i64> {
    let a: jiff::civil::Date = from.parse().ok()?;
    let b: jiff::civil::Date = to.parse().ok()?;
    Some((b - a).get_days() as i64)
}

fn due_text(due_date: &str, today: &str) -> String {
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

fn waited_for(since: i64, now: i64) -> String {
    let delta = now.saturating_sub(since);
    let days = delta / DAY_MS;
    if days >= 1 {
        return format!("{days} day{}", if days == 1 { "" } else { "s" });
    }
    let hours = (delta / HOUR_MS).max(1);
    format!("{hours} hour{}", if hours == 1 { "" } else { "s" })
}

fn waiting_started_at(db: &Connection, task_id: &str) -> Option<i64> {
    db.query_row(
        "SELECT h.at FROM task_history h, json_each(h.changes_json) c
           JOIN task_statuses st ON st.id = json_extract(c.value, '$.after')
           LEFT JOIN task_statuses old ON old.id = json_extract(c.value, '$.before')
          WHERE h.task_id = ?1
            AND json_extract(c.value, '$.field') = 'statusId'
            AND st.base_group = 'waiting'
            AND coalesce(old.base_group, '') <> 'waiting'
          ORDER BY h.at DESC, h.id DESC LIMIT 1",
        [task_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
}

/// Waiting tasks of one project for its digest section (`digest-waiting-tasks.ts` + `ppm-tasks-waiting.ts`).
pub(crate) fn waiting_tasks(db: &Connection, project_key: &str, now: i64) -> Result<Value, String> {
    let enabled: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM task_projects WHERE project_key=?1 AND enabled=1)",
            [project_key],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !enabled {
        return Ok(json!({}));
    }
    let project_name = project_name_for_key(db, project_key);
    let zone = saved_zone(db);
    let today = digest::local_date(now, &zone);

    let mut members = HashMap::<String, String>::new();
    if let Ok(mut stmt) = db.prepare("SELECT id, name FROM task_members WHERE project_key=?1") {
        if let Ok(rows) = stmt.query_map([project_key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (id, name) in rows.flatten() {
                members.insert(id, name);
            }
        }
    }
    let mut statuses = HashMap::<String, String>::new();
    if let Ok(mut stmt) = db.prepare("SELECT id, name FROM task_statuses WHERE project_key=?1") {
        if let Ok(rows) = stmt.query_map([project_key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (id, name) in rows.flatten() {
                statuses.insert(id, name);
            }
        }
    }

    let mut stmt = db.prepare(include_str!("../tasks/list.sql")).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            named_params! {
                ":today": &today,
                ":deleted": false,
                ":parent": Option::<String>::None,
                ":id": Option::<String>::None,
                ":project": &project_name,
                ":closed": false,
                ":groups": "[]",
                ":types": "[]",
                ":person": "",
                ":tag": "",
                ":session": "",
                ":text": "",
                ":snoozed": false,
            },
            |r| r.get::<_, String>(0),
        )
        .map_err(|e| e.to_string())?;

    let mut mine_rows = Vec::new();
    let mut other_rows = Vec::new();
    for raw in rows {
        let raw = raw.map_err(|e| e.to_string())?;
        let t: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if t["projectKey"].as_str() != Some(project_key) || !t["deletedAt"].is_null() {
            continue;
        }
        let base_group = t["baseGroup"].as_str().unwrap_or("");
        if base_group == "closed" {
            continue;
        }
        let waiting_on_id = t["waitingOnMemberId"].as_str().filter(|s| !s.is_empty());
        if base_group != "waiting" && waiting_on_id.is_none() {
            continue;
        }
        let mine = waiting_on_id == Some("me");
        let name: Option<String> = match waiting_on_id {
            None => None,
            Some("me") => Some("you".into()),
            Some(id) => Some(
                members
                    .get(id)
                    .map(|n| n.trim())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(id)
                    .to_owned(),
            ),
        };
        let status_name = t["statusId"]
            .as_str()
            .and_then(|sid| statuses.get(sid))
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty());
        let word = match status_name.as_deref() {
            Some(own) if base_group == "waiting" && !own.eq_ignore_ascii_case("waiting") => own,
            _ => "Waiting",
        };
        let label = match name.as_deref() {
            Some(who) => format!("{word} on {who}"),
            None => word.to_owned(),
        };
        let started_at = if base_group == "waiting" {
            t["id"].as_str().and_then(|id| waiting_started_at(db, id))
        } else {
            None
        };
        let waiting_since = t["waitingSince"].as_i64();
        let since = if base_group == "waiting" && started_at.is_some() {
            started_at
        } else {
            waiting_since.or(started_at)
        };
        let until: Option<String> = if let Some(due) = t["dueDate"].as_str().filter(|s| !s.is_empty()) {
            Some(due_text(due, &today))
        } else {
            since.map(|s| format!("for {}", waited_for(s, now)))
        };
        let number = t["number"].as_i64().unwrap_or(0);
        let item = json!({
            "ref": format_task_ref(number, &project_name),
            "title": t["title"].as_str().unwrap_or(""),
            "label": label,
            "mine": mine,
            "until": until,
        });
        if mine {
            mine_rows.push(item);
        } else {
            other_rows.push(item);
        }
    }

    let mine_count = mine_rows.len();
    let mut ordered = mine_rows;
    ordered.extend(other_rows);
    if ordered.is_empty() {
        return Ok(json!({}));
    }
    let total = ordered.len();
    let listed: Vec<Value> = ordered.into_iter().take(DIGEST_WAITING_MAX).collect();
    let mut out = json!({
        "waiting": listed,
        "waitingMine": mine_count,
    });
    if total > DIGEST_WAITING_MAX {
        out["waitingMore"] = json!(total - DIGEST_WAITING_MAX);
    }
    Ok(out)
}

/// Sweeps snoozed tasks whose date came or watched link changed (`resurfaceDueTasks`), then returns tasks
/// resurfaced on `date` (`digest-resurfaced-tasks.ts` + `listResurfacedOn`).
pub(crate) fn resurfaced(db: &mut Connection, date: &str, now: i64) -> Result<Vec<Value>, String> {
    let zone = saved_zone(db);
    let today = digest::local_date(now, &zone);
    // Sweep due snoozed tasks first so a task whose date arrived at midnight is recorded.
    let due: Vec<(String, String, Option<String>, bool, Option<i64>, Option<i64>)> = {
        let mut stmt = db
            .prepare(
                "SELECT t.id, t.project_key, t.snoozed_until, t.snooze_until_change, t.resurfaced_at,
                        (SELECT max(s.snooze_changed_at) FROM task_links l
                           JOIN task_link_state s ON s.kind=l.kind AND s.ref=l.ref
                          WHERE l.task_id=t.id AND l.kind IN ('pr','jira')
                            AND s.project_key=t.project_key
                            AND s.snooze_changed_at > coalesce(t.snoozed_at, 0))
                   FROM tasks t
                   JOIN task_projects p ON p.project_key = t.project_key AND p.enabled = 1
                   LEFT JOIN task_statuses st ON st.id = t.status_id
                  WHERE t.deleted_at IS NULL
                    AND coalesce(st.base_group, '') <> 'closed'
                    AND (t.snoozed_until IS NOT NULL OR t.snooze_until_change = 1)",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.flatten().collect()
    };
    for (id, project_key, until, until_change, prev_resurfaced, link_changed) in due {
        let reason = if until.as_deref().is_some_and(|d| d <= today.as_str()) {
            Some("Snooze ended: its day came")
        } else if until_change && link_changed.is_some() {
            Some("Snooze ended: a link changed")
        } else {
            None
        };
        let Some(reason) = reason else { continue };
        let mut changes = Vec::new();
        if let Some(u) = until {
            changes.push(json!({"field": "snoozedUntil", "before": u, "after": null}));
        }
        if until_change {
            changes.push(json!({"field": "snoozeUntilChange", "before": true, "after": false}));
        }
        changes.push(json!({"field": "resurfacedAt", "before": prev_resurfaced, "after": now}));
        let tx = db.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE tasks
                SET snoozed_until = NULL, snooze_until_change = 0, resurfaced_at = ?1,
                    revision = revision + 1, updated_at = ?1
              WHERE id = ?2 AND deleted_at IS NULL",
            params![now, id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_session_id,actor_label,via,unattended,kind,changes_json,reason)
             VALUES(?1,?2,?3,'ppm',NULL,'PPM','ppm',0,'resurfaced',?4,?5)",
            params![id, project_key, now, Value::Array(changes).to_string(), reason],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    let mut stmt = db.prepare(include_str!("../tasks/list.sql")).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            named_params! {
                ":today": date,
                ":deleted": false,
                ":parent": Option::<String>::None,
                ":id": Option::<String>::None,
                ":project": "all",
                ":closed": false,
                ":groups": "[]",
                ":types": "[]",
                ":person": "",
                ":tag": "",
                ":session": "",
                ":text": "",
                ":snoozed": false,
            },
            |r| r.get::<_, String>(0),
        )
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for raw in rows {
        let raw = raw.map_err(|e| e.to_string())?;
        let t: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if t["baseGroup"] == "closed" || t["snoozed"] == true {
            continue;
        }
        let Some(at) = t["resurfacedAt"].as_i64() else { continue };
        if digest::local_date(at, &zone) != date {
            continue;
        }
        let project = t["project"].as_str().unwrap_or("");
        let number = t["number"].as_i64().unwrap_or(0);
        out.push(json!({
            "project": project,
            "ref": format_task_ref(number, project),
            "title": t["title"].as_str().unwrap_or(""),
        }));
    }
    Ok(out)
}

fn is_monday(date: &str) -> bool {
    date.parse::<jiff::civil::Date>()
        .is_ok_and(|d| d.weekday() == jiff::civil::Weekday::Monday)
}

/// Mondays only: words voice self-learning added in the last 7 days (`digest-voice-learned.ts`).
pub(crate) fn voice_learned(db: &Connection, date: &str, now: i64) -> Result<Vec<Value>, String> {
    if !is_monday(date) {
        return Ok(vec![]);
    }
    let config = voice_settings::read_config(db);
    if config["enabled"] != true || config["self_learning"] != true || config["weekly_summary"] != true {
        return Ok(vec![]);
    }
    let since = now - WEEK_MS;
    let mut rows: Vec<(String, String, String, String)> = Vec::new();
    if let Some(projects) = config["projects"].as_object() {
        for (project, words) in projects {
            let display_project = if project == super::ASSISTANT_PROJECT {
                "PPM Assistant".to_owned()
            } else {
                project.clone()
            };
            for item in words["learned"].as_array().into_iter().flatten() {
                let (Some(word), Some(from), Some(at)) = (
                    item["word"].as_str(),
                    item["from"].as_str(),
                    item["at"].as_str(),
                ) else {
                    continue;
                };
                let Some(ms) = voice_settings::date_ms(at) else { continue };
                if ms >= since && ms <= now {
                    rows.push((at.to_owned(), word.to_owned(), from.to_owned(), display_project.clone()));
                }
            }
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(rows
        .into_iter()
        .take(DIGEST_VOICE_LEARNED_MAX)
        .map(|(_, word, from, project)| json!({"word": word, "from": from, "project": project}))
        .collect())
}

fn first_line(text: &str) -> Option<String> {
    for raw in text.split('\n') {
        let trimmed = raw.trim_start();
        let stripped = strip_bullet(trimmed).trim_start_matches('#').trim_start();
        let cleaned: String = stripped
            .chars()
            .filter(|c| !matches!(c, '*' | '_' | '`'))
            .collect();
        let line = cleaned.trim();
        if !line.is_empty() {
            if line.encode_utf16().count() > DIGEST_SUGGESTION_PREVIEW_CHARS {
                let mut out = String::new();
                let mut units = 0;
                for c in line.chars() {
                    let u = c.len_utf16();
                    if units + u > DIGEST_SUGGESTION_PREVIEW_CHARS - 1 {
                        break;
                    }
                    out.push(c);
                    units += u;
                }
                out.push('…');
                return Some(out);
            }
            return Some(line.to_owned());
        }
    }
    None
}

fn strip_bullet(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).or_else(|| line.strip_prefix("+ ")) {
        return rest;
    }
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let after = &line[digits..];
        if let Some(rest) = after.strip_prefix(". ").or_else(|| after.strip_prefix(") ")) {
            return rest;
        }
    }
    line
}

fn is_bullet_line(line: &str) -> bool {
    let t = line.trim_start();
    let rest = if let Some(r) = t.strip_prefix('-').or_else(|| t.strip_prefix('*')).or_else(|| t.strip_prefix('+')) {
        r
    } else {
        let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        let after = &t[digits..];
        if let Some(r) = after.strip_prefix('.').or_else(|| after.strip_prefix(')')) {
            r
        } else {
            return false;
        }
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else { return false };
    first.is_whitespace() && rest.trim_start().chars().next().is_some()
}

/// Yesterday's `## Suggestions` section per registered project (`journal-digest.ts`).
pub(crate) fn journal_suggestions(
    db: &Connection,
    date: &str,
    title_only: &dyn Fn(&str) -> bool,
) -> Result<Vec<Value>, String> {
    let day = digest::add_days(date, -1);
    let mut stmt = db
        .prepare(
            "SELECT p.path, p.name, j.body
               FROM projects p
               JOIN journal_pages j ON j.project = p.path
              WHERE j.day = ?1 AND j.body <> ''",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([&day], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(|e| e.to_string())?;
    let mut out: Vec<(String, Value)> = Vec::new();
    for row in rows {
        let (path, name, body) = row.map_err(|e| e.to_string())?;
        let Some(text) = crate::journal::sections::section_content(&body, "## Suggestions") else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let count = text.split('\n').filter(|l| is_bullet_line(l)).count();
        let preview = if title_only(&path) { None } else { first_line(text) };
        out.push((
            name.clone(),
            json!({
                "project": name,
                "day": day,
                "preview": preview,
                "count": count,
            }),
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE);
             CREATE TABLE journal_pages(project TEXT NOT NULL, day TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1, updated INTEGER NOT NULL DEFAULT 0, actor TEXT NOT NULL DEFAULT '{}', PRIMARY KEY(project, day));",
        )
        .unwrap();
        db.execute_batch(include_str!("../tasks/schema.sql")).unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('assistant', '{\"timezone\":\"UTC\"}')", []).unwrap();
        db
    }

    #[test]
    fn waiting_tasks_orders_mine_first_and_computes_until() {
        let db = test_db();
        db.execute("INSERT INTO projects(name,path) VALUES('alpha','/p/alpha')", []).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/p/alpha','/p/alpha',1)", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES('st-w','/p/alpha','Blocked','waiting',0),('st-a','/p/alpha','Doing','active',1)", []).unwrap();
        db.execute("INSERT INTO task_members(id,project_key,name) VALUES('m-viet','/p/alpha','Viet')", []).unwrap();
        // 2026-12-01T08:00:00Z
        let now = 1796112000000i64;
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,waiting_on_member_id,waiting_since,created_at,updated_at)
             VALUES('t1','/p/alpha',1,'Wait Viet','st-w','now','must','m-viet',?1,?1,?1)",
            [now - 2 * DAY_MS],
        )
        .unwrap();
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,waiting_on_member_id,due_date,created_at,updated_at)
             VALUES('t2','/p/alpha',2,'Wait You','st-a','today','should','me','2026-12-01',?1,?1)",
            [now - DAY_MS],
        )
        .unwrap();
        let w = waiting_tasks(&db, "/p/alpha", now).unwrap();
        assert_eq!(w["waitingMine"], 1);
        let list = w["waiting"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["ref"], "alpha/2");
        assert_eq!(list[0]["label"], "Waiting on you");
        assert_eq!(list[0]["mine"], true);
        assert_eq!(list[0]["until"], "Due today");
        assert_eq!(list[1]["ref"], "alpha/1");
        assert_eq!(list[1]["label"], "Blocked on Viet");
        assert_eq!(list[1]["mine"], false);
        assert_eq!(list[1]["until"], "for 2 days");
    }

    #[test]
    fn resurfaced_sweeps_due_snoozes_and_returns_today() {
        let mut db = test_db();
        db.execute("INSERT INTO projects(name,path) VALUES('alpha','/p/alpha')", []).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/p/alpha','/p/alpha',1)", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,position) VALUES('st-a','/p/alpha','Todo','not_started',0)", []).unwrap();
        let now = 1796112000000i64; // 2026-12-01T08:00:00Z
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,snoozed_until,snoozed_at,created_at,updated_at)
             VALUES('t1','/p/alpha',4,'Back today','st-a','today','must','2026-12-01',?1,?1,?1)",
            [now - DAY_MS],
        )
        .unwrap();
        let got = resurfaced(&mut db, "2026-12-01", now).unwrap();
        assert_eq!(got, vec![json!({"project": "alpha", "ref": "alpha/4", "title": "Back today"})]);
    }

    #[test]
    fn voice_learned_only_on_monday_when_enabled() {
        let db = test_db();
        let monday = "2026-11-30"; // Monday
        let tuesday = "2026-12-01"; // Tuesday
        let now = 1796025600000i64; // 2026-11-30T08:00:00Z
        db.execute(
            "INSERT INTO settings(key,value) VALUES('voice_message', ?1)",
            [json!({
                "enabled": true,
                "self_learning": true,
                "weekly_summary": true,
                "projects": {
                    "__assistant__": {
                        "words": [],
                        "learned": [{"word": "PPM", "from": "pee pee em", "at": "2026-11-29T10:00:00.000Z", "hits": 1}]
                    }
                }
            })
            .to_string()],
        )
        .unwrap();
        assert!(voice_learned(&db, tuesday, now + DAY_MS).unwrap().is_empty());
        assert_eq!(
            voice_learned(&db, monday, now).unwrap(),
            vec![json!({"word": "PPM", "from": "pee pee em", "project": "PPM Assistant"})]
        );
    }

    #[test]
    fn journal_suggestions_reads_yesterday_and_respects_title_only() {
        let db = test_db();
        db.execute("INSERT INTO projects(name,path) VALUES('alpha','/p/alpha'),('beta','/p/beta')", []).unwrap();
        db.execute(
            "INSERT INTO journal_pages(project,day,body) VALUES('/p/alpha','2026-11-30','Notes\n\n## Suggestions\n\n- **Check** `ci` early\n- Keep PRs small\n')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO journal_pages(project,day,body) VALUES('/p/beta','2026-11-30','## Suggestions\n\n- Secret detail\n')",
            [],
        )
        .unwrap();
        let got = journal_suggestions(&db, "2026-12-01", &|key| key == "/p/beta").unwrap();
        assert_eq!(
            got,
            vec![
                json!({"project": "alpha", "day": "2026-11-30", "preview": "Check ci early", "count": 2}),
                json!({"project": "beta", "day": "2026-11-30", "preview": null, "count": 1}),
            ]
        );
    }
}
