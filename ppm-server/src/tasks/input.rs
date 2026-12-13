use super::*;
use rusqlite::params;
use std::collections::HashSet;
type R<T> = Result<T, api::Failure>;
fn text(name: &str, v: &Value, max: usize, required: bool) -> R<Value> {
    let s = if v.is_null() {
        ""
    } else {
        v.as_str()
            .ok_or_else(|| api::bad(format!("{name} must be text")))?
            .trim()
    };
    if s.is_empty() {
        return if required {
            Err(api::bad(format!("{name} is required")))
        } else {
            Ok(Value::Null)
        };
    }
    if s.encode_utf16().count() > max {
        return Err(api::bad(format!("{name} is longer than {max} characters")));
    }
    Ok(json!(s))
}
fn choice(name: &str, v: &Value, choices: &[&str]) -> R<Value> {
    if !choices.contains(&v.as_str().unwrap_or("")) {
        return Err(api::bad(format!(
            "{name} must be one of {}",
            choices.join(", ")
        )));
    }
    Ok(v.clone())
}

pub(super) fn normalize(
    db: &Connection,
    key: &str,
    b: &Value,
    current: &Value,
    now: i64,
) -> R<Vec<(String, Value)>> {
    normalize_with_actor(db, key, b, current, now, "You")
}

pub(super) fn normalize_with_actor(
    db: &Connection,
    key: &str,
    b: &Value,
    current: &Value,
    now: i64,
    actor_label: &str,
) -> R<Vec<(String, Value)>> {
    let mut out = Vec::new();
    for (k, max) in [
        ("title", 200),
        ("why", 2000),
        ("nextStep", 2000),
        ("notes", 16000),
    ] {
        if let Some(v) = b.get(k) {
            out.push((k.into(), text(k, v, max, k == "title")?));
        }
    }
    for (k, choices) in [
        ("type", &["task", "decision", "reply"][..]),
        ("urgency", &["now", "today", "week", "later"]),
        ("importance", &["must", "should", "nice"]),
    ] {
        if let Some(v) = b.get(k) {
            out.push((k.into(), choice(k, v, choices)?));
        }
    }
    for k in ["dueDate", "snoozedUntil"] {
        if let Some(v) = b.get(k) {
            if !v.is_null() {
                let day = v
                    .as_str()
                    .and_then(|s| s.parse::<jiff::civil::Date>().ok())
                    .filter(|d| Some(d.to_string().as_str()) == v.as_str())
                    .ok_or_else(|| {
                        api::bad(if k == "dueDate" {
                            "dueDate must be a date as YYYY-MM-DD"
                        } else {
                            "snoozedUntil must be a date as YYYY-MM-DD, or null"
                        })
                    })?;
                if k == "snoozedUntil" {
                    let today = jiff::Zoned::now().date();
                    if day <= today {
                        return Err(api::bad(format!("snoozedUntil must be after today ({today}): it is the day the task shows again")));
                    }
                    if day
                        > today
                            .checked_add(jiff::Span::new().days(732))
                            .map_err(|e| api::bad(e.to_string()))?
                    {
                        return Err(api::bad("snoozedUntil may be at most two years away"));
                    }
                }
            }
            out.push((k.into(), v.clone()));
        }
    }
    if let Some(v) = b.get("dueAt") {
        let due = super::milestones::normalize_due(v).map_err(api::bad)?;
        // A due time is also the task's due date (which raises its urgency), unless the body names another.
        if b.get("dueDate").is_none() {
            if let Some(day) = super::milestones::due_date_of(&due) {
                out.retain(|(k, _)| k != "dueDate");
                out.push(("dueDate".into(), json!(day)));
            }
        }
        out.push(("dueAt".into(), due));
    }
    if let Some(v) = b.get("milestones") {
        out.push(("milestones".into(), super::milestones::normalize_milestones(v).map_err(api::bad)?));
    }
    if let Some(v) = b.get("snoozeUntilChange") {
        if !v.is_boolean() {
            return Err(api::bad("snoozeUntilChange must be true or false"));
        }
        out.push(("snoozeUntilChange".into(), v.clone()));
    }
    if let Some(v) = b.get("statusId") {
        let id = v.as_str().unwrap_or("");
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_statuses WHERE project_key=? AND id=?)",
            params![key, id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(api::bad(format!(
                "No status {} in this project",
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            )));
        }
        out.push(("statusId".into(), v.clone()));
    }
    if let Some(v) = b.get("tags") {
        let mut tags = Vec::new();
        for item in v
            .as_array()
            .filter(|a| a.len() <= 20)
            .ok_or_else(|| api::bad("tags must be a list of at most 20"))?
        {
            let tag = text("tag", item, 64, true)?;
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        out.push(("tags".into(), json!(tags)));
    }
    for (k, label) in [
        ("assigneeMemberId", "assignee"),
        ("waitingOnMemberId", "waitingOn"),
    ] {
        if let Some(v) = b.get(k) {
            if !v.is_null() && v != "me" {
                let id = v
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| api::bad(format!("{label} must be a member id")))?;
                if !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_members WHERE project_key=? AND id=?)",
                    params![key, id],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Err(api::bad(format!("{label}: no member {id} in this project")));
                }
            }
            out.push((k.into(), v.clone()));
        }
    }
    if let Some(v) = b.get("parentId") {
        if !v.is_null() {
            let id = v.as_str().unwrap_or("");
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE project_key=? AND id=? AND deleted_at IS NULL)",params![key,id],|r|r.get::<_,bool>(0))?{return Err(api::bad("The parent task must be a task of the same project"));}
            if let Some(me) = current["id"].as_str() {
                if db.query_row("WITH RECURSIVE ancestors(id) AS (SELECT ?1 UNION SELECT t.parent_id FROM ancestors a JOIN tasks t ON a.id=t.id WHERE t.parent_id IS NOT NULL) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?2)",params![id,me],|r|r.get::<_,bool>(0))?{return Err(api::bad("A task cannot be its own ancestor"));}
            }
        }
        out.push(("parentId".into(), v.clone()));
    }
    if let Some(v) = b.get("workingSessionId") {
        let mut id = text("workingSessionId", v, 200, !v.is_null())?;
        if let Some(raw_id) = id.as_str() {
            let Some(info) = resolve_chat_session(db, raw_id)? else {
                return Err(api::bad(format!(
                    "No PPM chat {raw_id}: start the chat in PPM first"
                )));
            };
            if info.project.is_none() || info.project.as_deref() == Some("__assistant__") {
                return Err(api::bad(
                    "A PPM Assistant session cannot be a task's working session",
                ));
            }
            if info.project_path.as_deref() != Some(key) {
                return Err(api::bad(
                    "The working session must be a chat of the task's own project",
                ));
            }
            if info.is_design {
                return Err(api::bad("A design chat cannot be a task's working session"));
            }
            id = json!(info.live_id);
        }
        out.push(("workingSessionId".into(), id));
    }
    if let Some(v) = b.get("links") {
        let mut links = Vec::new();
        let mut seen = HashSet::new();
        for l in v
            .as_array()
            .filter(|a| a.len() <= 50)
            .ok_or_else(|| api::bad("links must be a list of at most 50"))?
        {
            let kind = choice("link kind", &l["kind"], &["jira", "pr", "session", "url"])?;
            let raw = text("link ref", &l["ref"], 500, true)?;
            let raw = raw.as_str().unwrap();
            let (reference, site) =
                canonical_link(kind.as_str().unwrap(), raw).ok_or_else(|| {
                    api::bad(format!(
                        "Not a valid {} link: {raw}",
                        kind.as_str().unwrap()
                    ))
                })?;
            if let Some(site) = site {
                db.execute("INSERT INTO project_settings(name,extra) SELECT name,json_object('taskJiraSite',?2) FROM projects WHERE path=?1 ON CONFLICT(name) DO UPDATE SET extra=json_set(extra,'$.taskJiraSite',?2)",params![key,site])?;
            }
            let label = text("link label", &l["label"], 200, false)?;
            if seen.insert((kind.to_string(), reference.clone())) {
                links.push(json!({"kind":kind,"ref":reference,"label":label}));
            }
        }
        out.push(("links".into(), json!(links)));
    }
    if let Some(v) = b.get("result") {
        let result = if v.is_null() {
            Value::Null
        } else {
            json!({"text":text("result",&v["text"],4000,true)?,"at":now,"by":actor_label})
        };
        out.push(("result".into(), result));
    }
    if let Some(v) = b.get("fields") {
        let fields = v
            .as_object()
            .ok_or_else(|| api::bad("fields must be an object"))?;
        let mut keys: HashSet<_> = current["fields"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .collect();
        for (k, v) in fields {
            if k.is_empty()
                || k.len() > 64
                || matches!(k.as_str(), "__proto__" | "constructor" | "prototype")
                || !k
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            {
                return Err(api::bad(format!(
                    "Field name \"{k}\" may use letters, digits, _ . - and at most 64 characters"
                )));
            }
            if !(v.is_null() || v.is_number() || v.is_string()) {
                return Err(api::bad(format!(
                    "Field {k} must be text, a number or null"
                )));
            }
            if v.as_str().is_some_and(|s| s.encode_utf16().count() > 2000) {
                return Err(api::bad(format!(
                    "Field {k} is longer than 2000 characters"
                )));
            }
            if v.is_null() {
                keys.remove(k);
            } else {
                keys.insert(k);
            }
            out.push((format!("fields.{k}"), v.clone()));
        }
        if keys.len() > 50 {
            return Err(api::bad("A task holds at most 50 fields"));
        }
    }
    Ok(out)
}

fn canonical_link(kind: &str, raw: &str) -> Option<(String, Option<String>)> {
    use regex::Regex;
    use std::sync::LazyLock;
    static ISSUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9]{0,19}-[0-9]{1,9}$").unwrap());
    static PR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9][A-Za-z0-9-]{0,38})/([A-Za-z0-9_.-]{1,100})#([0-9]{1,9})$")
            .unwrap()
    });
    static PR_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^https?://(?:www\.)?github\.com/([a-z0-9][a-z0-9-]{0,38})/([a-z0-9_.-]{1,100})/pull/([0-9]{1,9})(?:[/?#].*)?$").unwrap()
    });
    match kind {
        "jira" if ISSUE.is_match(raw) => Some((raw.to_ascii_uppercase(), None)),
        "jira" => {
            let uri = raw
                .split(['?', '#'])
                .next()?
                .parse::<axum::http::Uri>()
                .ok()?;
            if !matches!(uri.scheme_str(), Some("http" | "https"))
                || uri.authority()?.as_str().contains('@')
            {
                return None;
            }
            let (prefix, k) = uri.path().trim_end_matches('/').rsplit_once("/browse/")?;
            ISSUE.is_match(k).then(|| {
                (
                    k.to_ascii_uppercase(),
                    Some(format!(
                        "{}://{}{}",
                        uri.scheme_str().unwrap(),
                        uri.authority().unwrap(),
                        prefix
                    )),
                )
            })
        }
        "pr" => {
            let c = PR.captures(raw).or_else(|| PR_URL.captures(raw))?;
            let n = c[3].parse::<u32>().ok()?;
            (n > 0).then(|| (format!("{}/{}#{n}", &c[1], &c[2]), None))
        }
        "session" => Some((raw.to_owned(), None)),
        "url" => {
            let (scheme, host) = raw.split_once("://")?;
            (["http", "https"].contains(&scheme.to_ascii_lowercase().as_str())
                && !host.is_empty()
                && !raw.chars().any(char::is_whitespace))
            .then(|| (raw.to_owned(), None))
        }
        _ => None,
    }
}
