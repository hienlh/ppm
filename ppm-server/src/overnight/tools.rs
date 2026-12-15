//! `overnight_propose` on `/api/sessions-mcp`: the manager chat's answer to PPM's planning message (design §5.1).
//! Only the project's own manager chat sees it, and only while tonight's night is being planned does it change anything.

use super::night;
use super::store::{self, NewItem};
use super::worktree;
use crate::{api, mcp_http::text_result, Server};
use serde_json::Value;

pub(crate) const PROPOSE_TOOL: &str = "overnight_propose";

pub(crate) fn is_tool(name: &str) -> bool {
    name == PROPOSE_TOOL
}

const MAX_TITLE: usize = 120;
const MAX_WHY: usize = 600;
const MAX_BRIEF: usize = 8000;

/// The items of a call, or why they are refused. Slugs are made from the titles and kept unique.
pub(crate) fn parse_items(args: &Value, max_items: u32) -> Result<Vec<NewItem>, String> {
    let Some(list) = args["items"].as_array() else {
        return Err("`items` must be a list (empty when nothing is worth doing tonight).".into());
    };
    if list.len() > max_items as usize {
        return Err(format!("At most {max_items} items tonight (Settings → Overnight); pick the most useful ones."));
    }
    let mut out: Vec<NewItem> = Vec::new();
    for (i, it) in list.iter().enumerate() {
        let text = |k: &str, max: usize, required: bool| -> Result<String, String> {
            let v = it[k].as_str().map(str::trim).unwrap_or("");
            if required && v.is_empty() {
                return Err(format!("Item {}: `{k}` is required.", i + 1));
            }
            if v.chars().count() > max {
                return Err(format!("Item {}: `{k}` is longer than {max} characters.", i + 1));
            }
            Ok(v.to_owned())
        };
        let title = text("title", MAX_TITLE, true)?;
        let why = text("why", MAX_WHY, true)?;
        let brief = text("brief", MAX_BRIEF, true)?;
        let task_id = it["taskId"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(|t| t.chars().take(64).collect());
        let mut slug = worktree::safe(&title);
        let base = slug.clone();
        let mut n = 2;
        while out.iter().any(|o| o.slug == slug) {
            slug = format!("{base}-{n}");
            n += 1;
        }
        out.push(NewItem { slug, kind: if task_id.is_some() { "task".into() } else { "work".into() }, title, why, brief, task_id });
    }
    Ok(out)
}

pub(crate) async fn call(s: Server, project: String, session: String, args: Value) -> Result<Value, api::Failure> {
    let canonical = s.chats.canonical_of(&session);
    let answer = api::db(s.clone(), move |db| {
        let manager: Option<String> = rusqlite::OptionalExtension::optional(db.query_row(
            "SELECT m.session_id FROM manager_chats m JOIN projects p ON p.path=m.project_key WHERE p.name=?1",
            [&project],
            |r| r.get(0),
        ))?;
        if manager.as_deref().is_none_or(|m| m != session && m != canonical) {
            return Ok(Err("Only this project's manager chat plans its nights.".to_owned()));
        }
        let settings = store::load_settings(db, &project)?;
        if !settings.enabled {
            return Ok(Err("Overnight is off for this project; the user turns it on in Settings → Overnight.".to_owned()));
        }
        let items = match parse_items(&args, settings.max_items) {
            Ok(i) => i,
            Err(e) => return Ok(Err(e)),
        };
        // The night being planned, whatever the clock says: a manager may answer after midnight.
        let planning = store::open_nights(db)?.into_iter().find(|n| n.project == project && matches!(n.state.as_str(), "planning" | "proposed"));
        let Some(key) = planning.map(|n| n.night) else {
            return Ok(Err("No night is being planned for this project now. PPM asks the manager when it is time.".to_owned()));
        };
        Ok(night::propose(db, &project, &key, &items).map(|n| (project, n, items.len())))
    })
    .await?;
    Ok(match answer {
        Ok((project, n, count)) => {
            super::announce(&s, &project);
            let next = match (n.state.as_str(), n.autonomy) {
                ("skipped", _) => "Nothing runs tonight.".to_owned(),
                (_, super::settings::Autonomy::Off) => "The user decides on a card this evening; you may call again to change the plan until then.".to_owned(),
                _ => format!("It starts by itself at the start time [{}]; you may call again to change the plan until then.", n.autonomy.badge()),
            };
            text_result(&format!("Tonight's plan has {count} item(s). {next}"), false)
        }
        Err(e) => text_result(&e, true),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn items_are_checked_and_slugs_unique() {
        let one = json!({"title": "Fix export", "why": "w", "brief": "b"});
        let items = parse_items(&json!({"items": [one.clone(), one.clone(), {"title": "Other", "why": "w", "brief": "b", "taskId": "12"}]}), 3).unwrap();
        assert_eq!(items.iter().map(|i| i.slug.as_str()).collect::<Vec<_>>(), vec!["fix-export", "fix-export-2", "other"]);
        assert_eq!(items[2].task_id.as_deref(), Some("12"));
        assert_eq!(items[2].kind, "task");
        assert!(parse_items(&json!({"items": [one.clone(), one.clone()]}), 1).unwrap_err().contains("At most 1"));
        assert!(parse_items(&json!({"items": [{"title": "x", "why": "w"}]}), 3).unwrap_err().contains("`brief` is required"));
        assert!(parse_items(&json!({}), 3).is_err());
        assert!(parse_items(&json!({"items": []}), 3).unwrap().is_empty());
    }
}
