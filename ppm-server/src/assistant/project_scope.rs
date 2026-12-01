//! What the Assistant's tools may point at: a registered project by its name. The Assistant's own virtual project is never a
//! target, and a name that is merely a path inside a project is not a name (`assistant-project-scope.ts`).
use rusqlite::Connection;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Listed {
    pub name: String,
    pub path: String,
}
impl Listed {
    pub(crate) fn from_json(v: &Value) -> Option<Self> {
        Some(Self { name: v["name"].as_str()?.to_owned(), path: v["path"].as_str()?.to_owned() })
    }
}

/// The registered project named `name`; anything else is refused with a reason the agent can act on.
pub(crate) fn resolve_in<'a>(name: &Value, list: &'a [Listed]) -> Result<&'a Listed, String> {
    let Some(name) = name.as_str().filter(|n| !n.trim().is_empty()) else {
        return Err("`project` is required: the name of a registered project (see projects_list).".into());
    };
    if name == super::ASSISTANT_PROJECT {
        return Err("The Assistant's own chats are not a project. Name one of the user's projects (see projects_list).".into());
    }
    list.iter().find(|p| p.name == name).ok_or_else(|| format!("No registered project is named \"{}\". Call projects_list for the names.", name.chars().take(100).collect::<String>()))
}

/// Why `name` is not a registered project the tools may route to, or None.
pub(crate) fn registered_problem(db: &Connection, name: &str) -> Option<String> {
    let list: Vec<Listed> = db
        .prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid")
        .and_then(|mut st| st.query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?.collect())
        .ok()?;
    resolve_in(&Value::String(name.to_owned()), &list).err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list() -> Vec<Listed> {
        vec![Listed { name: "app".into(), path: "/w/app".into() }, Listed { name: "__assistant__".into(), path: "/x".into() }]
    }

    #[test]
    fn only_a_registered_project_by_its_exact_name() {
        let l = list();
        assert_eq!(resolve_in(&json!("app"), &l).unwrap().path, "/w/app");
        assert!(resolve_in(&json!(""), &l).unwrap_err().starts_with("`project` is required"));
        assert!(resolve_in(&json!("  "), &l).is_err());
        assert!(resolve_in(&json!(5), &l).is_err());
        assert!(resolve_in(&json!("__assistant__"), &l).unwrap_err().starts_with("The Assistant's own chats"));
        assert_eq!(resolve_in(&json!("/w/app"), &l).unwrap_err(), "No registered project is named \"/w/app\". Call projects_list for the names.");
        assert!(resolve_in(&json!("App"), &l).is_err());
        let long = "x".repeat(300);
        assert_eq!(resolve_in(&json!(long), &l).unwrap_err().len(), "No registered project is named \"\". Call projects_list for the names.".len() + 100);
    }
}
