use super::*;

// A role adds a permanent reporting relationship. Keep the approved plan and
// validate its department and superior again inside the creation transaction.
#[derive(Clone)]
pub(crate) struct Role {
    pub title: String,
    pub icon: String,
    pub department: Option<String>,
    pub reports_to: String,
    pub rules: Option<String>,
    /// Who made it, as a rules history row names an AI: `manager`, `agent` or `assistant`.
    pub actor: &'static str,
    /// The creating chat in words, for the note the user gets; empty for a manager chat, whose
    /// chat title the caller fills in.
    pub by_chat: String,
    department_id: Option<String>,
    key: String,
    superior: Option<String>,
    created_by_kind: &'static str,
    created_by_id: String,
}

const OFF: &str = "The agent org chart is turned off in PPM, so this did nothing. The user turns it on in the tour's new-features step.";

/// `rules.trim() ? rules.trim() : null` with JS `trim` (a BOM or a no-break space is white space).
fn starting_rules(text: &str) -> Option<String> {
    let trimmed = super::rules::propose::es_trim(text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

impl Role {
    pub fn parse(db: &Connection, name: &str, parent: &str, is_assistant: bool, raw: &Value) -> Result<Self, Failure> {
        if !enabled(db)? {
            return Err(api::bad(OFF));
        }
        let obj = raw.as_object().ok_or_else(|| {
            api::bad("`role` must be an object: { title, icon?, department?, rules? }.")
        })?;
        let extra: Vec<_> = obj
            .keys()
            .filter(|k| !matches!(k.as_str(), "title" | "icon" | "department" | "rules"))
            .take(3)
            .map(|k| format!("\"{}\"", k.chars().take(40).collect::<String>()))
            .collect();
        if !extra.is_empty() {
            return Err(api::bad(format!(
                "`role` has no field {}; it takes title, icon, department and rules.",
                extra.join(", ")
            )));
        }
        let title=label(&raw["title"],60,"`role.title` is required: the agent's job in a few words, one line of at most 60 characters (\"Mail manager\").")?;
        let icon = match raw.get("icon") {
            None => "bot",
            Some(v) => v
                .as_str()
                .filter(|s| members::ICONS.contains(s))
                .ok_or_else(|| {
                    api::bad(format!(
                        "`role.icon` must be one of: {}.",
                        members::ICONS.join(", ")
                    ))
                })?,
        }
        .to_owned();
        let key = project(db, name)?;
        let mut department = None;
        let mut department_id = None;
        if let Some(v) = raw.get("department") {
            let wanted = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    api::bad(
                        "`role.department` must be the name of one of the project's departments.",
                    )
                })?;
            let mut stmt=db.prepare("SELECT id,name FROM org_departments WHERE project_key=? AND archived_at IS NULL ORDER BY name COLLATE NOCASE")?;
            let rows = stmt
                .query_map([&key], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some((id, n)) = rows
                .iter()
                .find(|(_, n)| n.to_lowercase() == wanted.to_lowercase())
            {
                department_id = Some(id.clone());
                department = Some(n.clone());
            } else if rows.is_empty() {
                return Err(api::bad(format!("{name} has no departments yet (the user makes them), so leave `role.department` out.")));
            } else {
                return Err(api::bad(format!("{name} has no department \"{}\". Its departments: {}. Departments are made by the user: leave `department` out, or pick one of these.",wanted.chars().take(60).collect::<String>(),rows.into_iter().map(|(_,n)|n).collect::<Vec<_>>().join(", "))));
            }
        }
        let mut rules = None;
        if let Some(v) = raw.get("rules") {
            let text = v.as_str().ok_or_else(|| {
                api::bad(
                    "`role.rules` must be text: the rules the new agent starts with, one per line.",
                )
            })?;
            if text.len() > 4096 {
                return Err(api::bad(
                    "`role.rules` may be at most 4 KB: a layer of rules holds no more.",
                ));
            }
            rules = starting_rules(text);
        }
        let mut role = Self {
            title,
            icon,
            department,
            reports_to: String::new(),
            rules,
            actor: "assistant",
            by_chat: String::new(),
            department_id,
            key,
            superior: if is_assistant { None } else { Some(parent.into()) },
            created_by_kind: if is_assistant { "assistant" } else { "session" },
            created_by_id: parent.into(),
        };
        role.check(db, name, "An agent cannot be created")?;
        role.reports_to = if is_assistant {
            let has_manager = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
                [&role.key],
                |r| r.get::<_, bool>(0),
            )?;
            if has_manager {
                "The project's manager chat".into()
            } else {
                "PPM Assistant".into()
            }
        } else {
            let manager = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=? AND session_id=?)",
                params![role.key, parent],
                |r| r.get::<_, bool>(0),
            )?;
            if manager {
                role.actor = "manager";
                // The chart's title, never the chat's: the note reaches Telegram, where a "title" project hides chat titles.
                role.by_chat = members::row_optional(db, parent)?
                    .and_then(|m| m["title"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "The project's manager chat".into());
                "The project's manager chat".into()
            } else {
                role.actor = "agent";
                let title: String = members::row(db, parent)?["title"]
                    .as_str()
                    .unwrap_or("")
                    .into();
                role.by_chat = title.clone();
                title
            }
        };
        if is_assistant {
            role.by_chat = "PPM Assistant".into();
        }
        Ok(role)
    }
    fn check(&self, db: &Connection, name: &str, prefix: &str) -> Result<(), Failure> {
        if !enabled(db)? {
            return Err(api::bad(OFF));
        }
        members::capacity(db, &self.key, name)
            .and_then(|_| members::superior(db, &self.key, "", self.superior.clone()))
            .and_then(|_| members::department(db, &self.key, self.department_id.clone()))
            .map(|_| ())
            .map_err(|e| api::bad(format!("{prefix}: {}.", e.1)))
    }
    pub fn insert(
        &self,
        db: &Connection,
        project: &str,
        child: &str,
        provider: &str,
    ) -> Result<(), Failure> {
        self.check(db, project, "The agent was not created")?;
        let now = jiff::Timestamp::now().as_millisecond();
        db.execute(
            "INSERT INTO org_members VALUES(?,?,?,?,?,?,?,?,?,?,?,NULL)",
            params![
                child,
                provider,
                self.key,
                self.title,
                self.icon,
                self.superior,
                self.department_id,
                self.created_by_kind,
                self.created_by_id,
                now,
                now
            ],
        )?;
        Ok(())
    }
    /// The project's key, for the note about the new agent.
    pub fn project_key(&self) -> &str {
        &self.key
    }
    /// Whether the role would still be accepted, checked again right before the agent is made
    /// (`roleStillFits`): the chart may have changed since it was parsed. A message when not.
    pub fn still_fits(&self, db: &Connection, project: &str) -> Result<Option<String>, Failure> {
        match self.check(db, project, "The agent was not created") {
            Ok(()) => Ok(None),
            Err(Failure(status, message)) if status.is_client_error() => Ok(Some(message)),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::starting_rules;

    #[test]
    fn starting_rules_are_trimmed_like_js_and_nothing_but_white_space_is_no_rules() {
        assert_eq!(starting_rules("\u{FEFF}"), None);
        assert_eq!(starting_rules("\u{A0}\n \u{FEFF}"), None);
        assert_eq!(starting_rules("\u{FEFF}- Be brief.\n\u{A0}"), Some("- Be brief.".into()));
    }
}
