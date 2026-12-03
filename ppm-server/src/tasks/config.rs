use super::*;
use axum::body::Bytes;
use rusqlite::params;

type Answer = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, api::Failure>;

fn invalid(message: impl Into<String>) -> api::Failure {
    api::Failure(StatusCode::BAD_REQUEST, message.into())
}

fn history_with(
    db: &Connection,
    key: &str,
    field: &str,
    before: Value,
    after: Value,
    actor: &write::WriteActor<'_>,
) -> Result<()> {
    let changes = json!([{"field":field,"before":before,"after":after}]);
    db.execute(
        "INSERT INTO task_history(project_key,at,actor_kind,actor_session_id,actor_label,via,unattended,kind,changes_json,reason)
        VALUES(?,?,?,?,?,?,?,'project',?,?)",
        params![
            key,
            jiff::Timestamp::now().as_millisecond(),
            actor.kind,
            actor.session_id,
            actor.label,
            actor.via,
            actor.unattended as i64,
            changes.to_string(),
            actor.reason
        ],
    )?;
    Ok(())
}

fn history(db: &Connection, key: &str, field: &str, before: Value, after: Value) -> Result<()> {
    history_with(db, key, field, before, after, &write::WriteActor::ppm_user())
}

pub(super) fn set_check_interval_with(
    db: &Connection,
    key: &str,
    value: &Value,
    actor: &write::WriteActor<'_>,
) -> Result<()> {
    let next = value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (5.0..=240.0).contains(n))
        .ok_or_else(|| {
            invalid("The check interval must be a whole number of minutes from 5 to 240")
        })? as i64;
    let old: i64 = db.query_row(
        "SELECT check_interval_min FROM task_projects WHERE project_key=?",
        [key],
        |r| r.get(0),
    )?;
    if old != next {
        db.execute(
            "UPDATE task_projects SET check_interval_min=? WHERE project_key=?",
            params![next, key],
        )?;
        history_with(db, key, "checkIntervalMin", json!(old), json!(next), actor)?;
    }
    Ok(())
}

pub(super) fn seed(db: &Connection, key: &str) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_statuses WHERE project_key=?)",
        [key],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    for (index, (name, group, closed)) in [
        ("To do", "not_started", None),
        ("In progress", "active", None),
        ("Waiting", "waiting", None),
        ("Done", "closed", Some("done")),
        ("Dropped", "closed", Some("dropped")),
    ]
    .into_iter()
    .enumerate()
    {
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES(?,?,?,?,?,?)",params![uuid::Uuid::new_v4().to_string(),key,name,group,closed,index as i64])?;
    }
    Ok(())
}

fn change(db: &Connection, key: &str, body: &Value, enabled: bool) -> Result<()> {
    if let Some(value) = body.get("enabled") {
        let next = value
            .as_bool()
            .ok_or_else(|| invalid("enabled must be true or false"))?;
        db.execute(
            "INSERT OR IGNORE INTO task_projects(project_key,project_path) VALUES(?1,?1)",
            [key],
        )?;
        if next {
            seed(db, key)?;
        }
        if next != enabled {
            db.execute("UPDATE task_projects SET enabled=?,enabled_by='user',enabled_changed_at=? WHERE project_key=?",params![next,jiff::Timestamp::now().as_millisecond(),key])?;
            history(db, key, "enabled", json!(enabled), json!(next))?;
        }
    }
    if let Some(value) = body.get("checkIntervalMin") {
        set_check_interval_with(db, key, value, &write::WriteActor::ppm_user())?;
    }
    configure_definitions(db, key, body)
}

pub(super) fn fail(status: StatusCode, code: &str, message: impl Into<String>) -> Answer {
    (
        status,
        Json(json!({"ok":false,"code":code,"error":message.into()})),
    )
}

pub(super) async fn save(
    State(s): State<Server>,
    Path(name): Path<String>,
    bytes: Bytes,
) -> Result<Answer> {
    let events = s.events.clone();
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(key) = tx
            .query_row("SELECT path FROM projects WHERE name=?", [&name], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(fail(
                StatusCode::NOT_FOUND,
                "project_not_found",
                format!("No PPM project named {name}"),
            ));
        };
        let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(fail(
                StatusCode::BAD_REQUEST,
                "invalid",
                "Send the settings as a JSON object",
            ));
        };
        let Some(fields) = body.as_object() else {
            return Ok(fail(
                StatusCode::BAD_REQUEST,
                "invalid",
                "Send the settings as a JSON object",
            ));
        };
        let enabled = tx
            .query_row(
                "SELECT enabled FROM task_projects WHERE project_key=?",
                [&key],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        if !enabled && body["enabled"] != true && fields.keys().any(|k| k != "enabled") {
            return Ok(fail(
                StatusCode::NOT_FOUND,
                "tasks_off",
                format!("Tasks are switched off for {name}: switch them on first"),
            ));
        }
        let before = tx.total_changes();
        if let Err(err) = change(&tx, &key, &body, enabled) {
            return match err.0 {
                StatusCode::BAD_REQUEST => Ok(fail(err.0, "invalid", err.1)),
                StatusCode::NOT_FOUND => Ok(fail(err.0, "not_found", err.1)),
                _ => Err(err),
            };
        }
        let changed = tx.total_changes() != before;
        let settings = settings_of(&tx, &name, &key)?;
        tx.commit()?;
        if changed {
            let _ = events.send(json!({"type":"tasks:project_changed","project":name}).to_string());
        }
        Ok((StatusCode::OK, api::ok(settings)))
    })
    .await
}

fn checked_name(value: &Value, max: usize) -> Result<&str> {
    let name = value
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| invalid("A name is required"))?;
    if name.encode_utf16().count() > max {
        return Err(invalid(format!("The name is longer than {max} characters")));
    }
    Ok(name)
}

fn entries<'a>(body: &'a Value, group: &str, operation: &str) -> &'a [Value] {
    body[group][operation]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn configure_definitions(db: &Connection, key: &str, body: &Value) -> Result<()> {
    for action in ["add", "update", "delete"] {
        for item in entries(body, "statuses", action) {
            status(db, key, action, item)?;
        }
    }
    for action in ["add", "update"] {
        for item in entries(body, "members", action) {
            member(db, key, action, item)?;
        }
    }
    for action in ["upsert", "delete"] {
        for item in entries(body, "fields", action) {
            field(db, key, action, item)?;
        }
    }
    Ok(())
}
fn status(db: &Connection, key: &str, action: &str, input: &Value) -> Result<()> {
    status_with(db, key, action, input, &write::WriteActor::ppm_user())
}

pub(super) fn status_with(
    db: &Connection,
    key: &str,
    action: &str,
    input: &Value,
    actor: &write::WriteActor<'_>,
) -> Result<()> {
    seed(db, key)?;
    let rows = config_rows(db, STATUSES, key)?;
    let adding = action == "add";
    let id = if adding {
        uuid::Uuid::new_v4().to_string()
    } else {
        input["id"].as_str().unwrap_or("").to_owned()
    };
    let before = rows.iter().find(|row| row["id"] == id);
    if !adding && before.is_none() {
        return Err(api::Failure(
            StatusCode::NOT_FOUND,
            "No such status in this project".into(),
        ));
    }
    let before = before.cloned().unwrap_or(Value::Null);
    if action == "delete" {
        let replacement = input["replacementId"].as_str();
        let used: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE status_id=?)",
            [&id],
            |r| r.get(0),
        )?;
        if used {
            let Some(to) = rows
                .iter()
                .find(|r| r["id"].as_str() == replacement && r["id"] != id)
            else {
                return Err(invalid(
                    "Tasks use this status: name another status of the project to move them to",
                ));
            };
            let was = before["baseGroup"] == "closed";
            let closed = to["baseGroup"] == "closed";
            let kind = match (was, closed) {
                (false, true) => "closed",
                (true, false) => "reopened",
                _ => "status",
            };
            let now = jiff::Timestamp::now().as_millisecond();
            let changes = json!([{"field":"statusId","before":id,"after":replacement}]).to_string();
            db.execute("INSERT INTO task_history(task_id,project_key,at,actor_kind,actor_label,via,kind,changes_json)
                SELECT id,project_key,?,'user','You','ppm',?,? FROM tasks WHERE status_id=?",params![now,kind,changes,id])?;
            db.execute("UPDATE tasks SET status_id=?,closed_at=CASE WHEN ? THEN coalesce(closed_at,?) END,updated_at=?,revision=revision+1 WHERE status_id=?",params![replacement,closed,now,now,id])?;
        }
        db.execute("DELETE FROM task_statuses WHERE id=?", [&id])?;
        history_with(db, key, "status.delete", before, json!(replacement), actor)?;
    } else {
        let name = checked_name(input.get("name").unwrap_or(&before["name"]), 60)?;
        if rows.iter().any(|r| {
            r["id"] != id
                && r["name"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase() == name.to_lowercase())
        }) {
            return Err(invalid(format!("A status named {name} already exists")));
        }
        let group = input["baseGroup"]
            .as_str()
            .or(before["baseGroup"].as_str())
            .unwrap_or("");
        if !["not_started", "active", "waiting", "closed"].contains(&group) {
            return Err(invalid(
                "baseGroup must be one of not_started, active, waiting, closed",
            ));
        }
        let closed = if group == "closed" {
            let v = input["closedAs"]
                .as_str()
                .or(before["closedAs"].as_str())
                .unwrap_or("done");
            if !["done", "dropped"].contains(&v) {
                return Err(invalid("closedAs must be done or dropped"));
            }
            Some(v)
        } else {
            None
        };
        if !adding
            && before["baseGroup"] != group
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE status_id=? AND deleted_at IS NULL)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(invalid(
                "Tasks use this status: move them to another status before changing its group",
            ));
        }
        let pos = if adding {
            rows.len() as i64
        } else {
            input["position"]
                .as_f64()
                .map(|n| (n as i64).max(0))
                .unwrap_or(before["position"].as_i64().unwrap_or(0))
        };
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group,closed_as,position) VALUES(?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET name=excluded.name,base_group=excluded.base_group,closed_as=excluded.closed_as,position=excluded.position",params![id,key,name,group,closed,pos])?;
        let mut after = json!({"id":id,"name":name,"baseGroup":group,"closedAs":closed});
        if !adding {
            after["position"] = json!(pos);
            after["projectKey"] = json!(key);
        }
        history_with(
            db,
            key,
            if adding {
                "status.add"
            } else {
                "status.update"
            },
            before,
            after,
            actor,
        )?;
    }
    for (group, message) in [
        (
            "not_started",
            "A project needs at least one not-started status",
        ),
        ("closed", "A project needs at least one closed status"),
    ] {
        if !adding
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_statuses WHERE project_key=? AND base_group=?)",
                params![key, group],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(invalid(message));
        }
    }
    Ok(())
}

fn member(db: &Connection, key: &str, action: &str, input: &Value) -> Result<()> {
    member_with(db, key, action, input, &write::WriteActor::ppm_user())
}

pub(super) fn member_with(
    db: &Connection,
    key: &str,
    action: &str,
    input: &Value,
    actor: &write::WriteActor<'_>,
) -> Result<()> {
    let rows = config_rows(db, MEMBERS, key)?;
    let adding = action == "add";
    let id = if adding {
        uuid::Uuid::new_v4().to_string()
    } else {
        input["id"].as_str().unwrap_or("").into()
    };
    let before = rows
        .iter()
        .find(|r| r["id"] == id)
        .cloned()
        .unwrap_or(Value::Null);
    if !adding && before.is_null() {
        return Err(api::Failure(
            StatusCode::NOT_FOUND,
            "No such member in this project".into(),
        ));
    }
    let name = checked_name(input.get("name").unwrap_or(&before["name"]), 100)?;
    let opt = |field: &str| {
        input
            .get(field)
            .unwrap_or(&before[field])
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect::<String>())
    };
    let pos = if adding {
        rows.len() as i64
    } else {
        input["position"]
            .as_f64()
            .map(|n| (n as i64).max(0))
            .unwrap_or(before["position"].as_i64().unwrap_or(0))
    };
    let archived = match input["archived"].as_bool() {
        Some(true) if !adding => Some(
            before["archivedAt"]
                .as_i64()
                .unwrap_or_else(|| jiff::Timestamp::now().as_millisecond()),
        ),
        Some(false) => None,
        _ => before["archivedAt"].as_i64(),
    };
    let jira = opt("jiraAccountId");
    let github = opt("githubLogin");
    let slack = opt("slackUserId");
    db.execute("INSERT INTO task_members(id,project_key,name,jira_account_id,github_login,slack_user_id,position,archived_at) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,jira_account_id=excluded.jira_account_id,github_login=excluded.github_login,slack_user_id=excluded.slack_user_id,position=excluded.position,archived_at=excluded.archived_at",params![id,key,name,jira,github,slack,pos,archived])?;
    let after = json!({"id":id,"projectKey":key,"name":name,"jiraAccountId":jira,"githubLogin":github,"slackUserId":slack,"position":pos,"archivedAt":archived});
    history_with(
        db,
        key,
        if adding {
            "member.add"
        } else {
            "member.update"
        },
        before,
        after,
        actor,
    )
}

fn field(db: &Connection, key: &str, action: &str, input: &Value) -> Result<()> {
    field_with(db, key, action, input, &write::WriteActor::ppm_user())
}

pub(super) fn field_with(
    db: &Connection,
    key: &str,
    action: &str,
    input: &Value,
    actor: &write::WriteActor<'_>,
) -> Result<()> {
    let rows = config_rows(db, FIELDS, key)?;
    let id = if action == "delete" {
        input
    } else {
        &input["key"]
    }
    .as_str()
    .unwrap_or("");
    let before = rows
        .iter()
        .find(|r| r["key"] == id)
        .cloned()
        .unwrap_or(Value::Null);
    if action == "delete" {
        if before.is_null() {
            return Err(api::Failure(
                StatusCode::NOT_FOUND,
                "Field not found".into(),
            ));
        }
        db.execute(
            "DELETE FROM task_field_defs WHERE project_key=? AND key=?",
            params![key, id],
        )?;
        return history_with(db, key, "field.delete", before, Value::Null, actor);
    }
    if matches!(id, "constructor" | "prototype" | "__proto__")
        || id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err(invalid(
            "A field key may use letters, digits, _ . - and at most 64 characters",
        ));
    }
    let kind = input["type"].as_str().unwrap_or("");
    if !["text", "number", "select", "date", "link"].contains(&kind) {
        return Err(invalid(
            "type must be one of text, number, select, date, link",
        ));
    }
    let label = checked_name(&input["label"], 60)?;
    let options = if kind == "select" {
        let values = input["options"]
            .as_array()
            .filter(|v| (1..=50).contains(&v.len()))
            .ok_or_else(|| invalid("A select field needs 1 to 50 options"))?;
        let mut options = Vec::new();
        for val in values {
            let n = checked_name(val, 60)?;
            if !options.contains(&n) {
                options.push(n);
            }
        }
        Some(options)
    } else {
        None
    };
    let pos = input["position"]
        .as_i64()
        .or(before["position"].as_i64())
        .unwrap_or(rows.len() as i64);
    db.execute("INSERT INTO task_field_defs(project_key,key,label,type,options_json,position) VALUES(?,?,?,?,?,?) ON CONFLICT(project_key,key) DO UPDATE SET label=excluded.label,type=excluded.type,options_json=excluded.options_json,position=excluded.position",params![key,id,label,kind,options.as_ref().map(|o|json!(o).to_string()),pos])?;
    history_with(
        db,
        key,
        "field.upsert",
        before,
        json!({"projectKey":key,"key":id,"label":label,"type":kind,"options":options,"position":pos}),
        actor,
    )
}
