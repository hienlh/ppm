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
    department_id: Option<String>,
    key: String,
    superior: Option<String>,
    created_by_kind: &'static str,
    created_by_id: String,
}

const OFF: &str = "The agent org chart is turned off in PPM, so this did nothing. The user turns it on in the tour's new-features step.";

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
            if !text.trim().is_empty() {
                rules = Some(text.trim().to_owned());
            }
        }
        let mut role = Self {
            title,
            icon,
            department,
            reports_to: String::new(),
            rules,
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
                "The project's manager chat".into()
            } else {
                members::row(db, parent)?["title"]
                    .as_str()
                    .unwrap_or("")
                    .into()
            }
        };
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
        if let Some(rules) = &self.rules {
            db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,approved_at,updated_at) VALUES('self',?1,?2,?2,?3,?3)",params![child,rules,now])?;
            db.execute("INSERT INTO org_rules_history(scope_kind,scope_id,text,change,actor,at) VALUES('self',?,?,'approved','user',?)",params![child,rules,now])?;
        }
        Ok(())
    }
}
impl Role {
    pub fn card(
        &self,
        project: &str,
        asked_by: &str,
        provider: &str,
        mode: &str,
        task: &str,
    ) -> Value {
        let mut facts = vec![
            json!({"label":"Project","value":project}),
            json!({"label":"Title","value":self.title}),
            json!({"label":"Icon","value":self.icon}),
        ];
        if let Some(n) = &self.department {
            facts.push(json!({"label":"Department","value":n}));
        }
        let provider = match provider {
            "claude" => "Claude",
            "codex" => "Codex",
            other => other,
        };
        let label = match mode {
            "plan" => "Plan",
            "default" => "Ask",
            "acceptEdits" => "Accept edits",
            "bypassPermissions" => "Bypass permissions",
            other => other,
        };
        facts.extend([
            json!({"label":"Reports to","value":self.reports_to}),
            json!({"label":"Asked by","value":asked_by}),
            json!({"label":"Runs on","value":format!("{provider} · {label}")}),
        ]);
        let body = match &self.rules {
            Some(rules) => {
                json!({"label":"Task, then the rules it starts with","text":format!("{task}\n\n--- Rules for this agent ---\n{rules}"),"format":"text"})
            }
            None => json!({"label":"Task","text":task,"format":"text"}),
        };
        let mut summary = json!({"headline":format!("Create the agent \"{}\" in {project}: a chat with a lasting role in the team",self.title),"body":body});
        if mode == "bypassPermissions" {
            let warning="This agent runs every tool without asking: once it exists it will not ask you before acting.";
            facts.push(json!({"label":"Warning","value":warning,"tone":"warning"}));
            summary["warning"] = json!(warning);
        }
        summary["facts"] = json!(facts);
        json!({"kind":"org","action":"create_agent","summary":summary})
    }
}
