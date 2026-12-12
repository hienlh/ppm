//! `project_add`, `project_update` and `project_remove` on the Assistant's MCP endpoint (`assistant-project-{tools,write-tools,
//! add-tool}.ts` + `assistant-approval-summary-project.ts`, pin `b22b8718`).
//!
//! Each reads PPM's project list, checks the request, builds the card from what PPM lists (never from the agent's wording),
//! asks, reads the list again (the answer can come much later) and only then changes anything. A folder a project is added
//! or moved to is held to the folder rules in `private_paths.rs`, since the Assistant then reads it unasked. The changes
//! go through the project switcher's own routes (`PROJECT_ROUTES`), so every open PPM hears `projects:changed`.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::{exact_fact, fact};
use super::private_paths::{folder_refusal, resolve, Places};
use super::project_scope::{resolve_in, Listed};
use super::route_call::{allow, caller, Rule};
use super::settings_route::CallRoute;
use super::settings_write::{not_approved, Answer, Refusal};
use crate::{api, Server};
use axum::{extract::State, Json};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) const ADD: &str = "project_add";
pub(crate) const UPDATE: &str = "project_update";
pub(crate) const REMOVE: &str = "project_remove";

/// This family's whole reach into PPM's routes. The routes announce `projects:changed` themselves.
pub(crate) const PROJECT_ROUTES: &[Rule] = &[
    allow("GET", "/api/projects"),
    allow("PATCH", "/api/projects/:name"),
    allow("PATCH", "/api/projects/:name/color"),
    allow("DELETE", "/api/projects/:name"),
];

const MOVE_WARNING: &str = "Chats, terminals and the Assistant work in the new folder from now on; the old folder is left as it is.";
/// What deleting a project's row takes with it (`ON DELETE CASCADE` from `projects`).
const REMOVE_CASCADE: [&str; 3] = ["its Jira connection settings", "its Jira watchers", "the issues those watchers found"];

fn text<T>(msg: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Text(msg.into()))
}

/// `encodeURIComponent`.
pub(crate) fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn same_path(a: &str, b: &str) -> bool {
    resolve(Path::new(a)) == resolve(Path::new(b))
}
fn is_dir(p: &Path) -> bool {
    p.is_dir()
}
fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

struct Ctx<'a> {
    s: &'a Server,
    session: &'a str,
    route: CallRoute,
    places: Places,
}
impl Ctx<'_> {
    async fn ask(&self, ask: Ask) -> Verdict {
        broker::request(self.s, super::ASSISTANT_PROJECT, self.session, ask).await
    }
    async fn list(&self) -> Result<Vec<Listed>, String> {
        let r = (self.route)("GET", "/api/projects".into(), None).await;
        match r.data.as_ref().and_then(Value::as_array).filter(|_| r.ok) {
            Some(items) => Ok(items.iter().filter_map(Listed::from_json).collect()),
            None => Err(format!("Could not read the project list: {}", r.error.clone().unwrap_or_else(|| format!("PPM answered {}", r.status)))),
        }
    }
    /// The session of the project's manager chat, or None.
    async fn manager_session(&self, path: &str) -> Option<String> {
        let path = path.to_owned();
        api::db(self.s.clone(), move |db| {
            Ok(db.query_row("SELECT session_id FROM manager_chats WHERE project_key=?1", [crate::chat::remembered_approvals::project_key(&path)], |r| r.get::<_, String>(0)).ok())
        })
        .await
        .ok()
        .flatten()
    }
    /// Why the project's manager chat makes this change wait, or None.
    async fn manager_busy(&self, project: &Listed) -> Option<String> {
        let session = self.manager_session(&project.path).await?;
        self.s.chats.live(&project.name, &session).is_some_and(|l| l.running).then(|| {
            format!("The manager chat of \"{}\" is running a turn; wait until it finishes, then try again.", project.name)
        })
    }
}

fn name_problem(name: &str, current: &str, projects: &[Listed]) -> Option<String> {
    if name.is_empty() || units(name) > 100 || name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        return Some("`name` must be 1-100 characters with no / or \\.".into());
    }
    if name == super::ASSISTANT_PROJECT || name == "reorder" {
        return Some(format!("\"{name}\" is a name PPM keeps for itself; choose another."));
    }
    projects.iter().any(|p| p.name == name && p.name != current).then(|| format!("A project is already named \"{name}\"."))
}

fn folder_problem(abs: &Path, current: &Listed, projects: &[Listed], places: &Places) -> Option<String> {
    let shown = abs.display();
    if !abs.exists() {
        return Some(format!("There is no folder at {shown}."));
    }
    if !is_dir(abs) {
        return Some(format!("{shown} is a file, not a folder."));
    }
    if let Some(refusal) = folder_refusal(abs, places) {
        return Some(format!("{refusal} The Assistant does not move a project there; the user can do it themselves in PPM."));
    }
    projects.iter().find(|p| p.name != current.name && same_path(&p.path, &abs.to_string_lossy())).map(|other| format!("{shown} is already the project \"{}\".", other.name))
}

pub(crate) fn update_summary(project: &Listed, new_name: Option<&str>, new_path: Option<&str>, color: Option<&Option<String>>) -> Value {
    let headline = match (new_name, new_path) {
        (Some(n), Some(p)) => format!("Rename project \"{}\" to \"{n}\" and move it to {p}", project.name),
        (Some(n), None) => format!("Rename project \"{}\" to \"{n}\"", project.name),
        (None, Some(p)) => format!("Move project \"{}\" to {p}", project.name),
        (None, None) => format!("Change the colour of project \"{}\"", project.name),
    };
    let mut facts = vec![exact_fact("Project", &project.name, None), exact_fact("Folder now", &project.path, None)];
    if let Some(n) = new_name {
        facts.push(exact_fact("New name", n, None));
    }
    if let Some(p) = new_path {
        facts.push(exact_fact("New folder", p, Some("warning")));
    }
    if let Some(c) = color {
        facts.push(fact("Colour", c.as_deref().unwrap_or("None (cleared)"), None));
    }
    let mut out = json!({"headline":headline,"facts":facts});
    if new_path.is_some() {
        out["warning"] = json!(MOVE_WARNING);
    }
    out
}

pub(crate) fn remove_summary(project: &Listed, git: bool, manager_chat: bool) -> Value {
    let mut facts = vec![exact_fact("Folder", &project.path, None), fact("Git repository", if git { "Yes" } else { "No" }, None)];
    if manager_chat {
        facts.push(fact("Manager chat", "Yes", None));
    }
    json!({
        "headline": format!("Remove project \"{}\" from PPM", project.name),
        "facts": facts,
        "warning": format!("Files on disk and chat transcripts stay. PPM forgets the project, and deletes its Jira settings and watchers: {}.", REMOVE_CASCADE.join(", ")),
    })
}

pub(crate) fn add_summary(name: &str, path: &str, git: bool) -> Value {
    json!({
        "headline": format!("Add {name} as a PPM project"),
        "facts": [exact_fact("Folder", path, None), exact_fact("Name", name, None), fact("Git repository", if git { "Yes" } else { "No" }, None)],
        "warning": "Chats, terminals and the Assistant can then work in this folder, and the Assistant reads files inside it without asking first.",
    })
}

/// A project tool's answer for the Assistant session `session`.
pub(crate) async fn call(s: &Server, session: &str, tool: &str, args: Value) -> Answer {
    let ctx = Ctx { s, session, route: caller(s.clone(), PROJECT_ROUTES), places: Places::live(&s.home) };
    match tool {
        ADD => add(&ctx, &args).await,
        UPDATE => update(&ctx, &args).await,
        _ => remove(&ctx, &args).await,
    }
}

async fn update(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let before = ctx.list().await.map_err(Refusal::Text)?;
    let project = resolve_in(&args["project"], &before).map_err(Refusal::Text)?.clone();

    if args.get("name").is_some_and(|n| !n.is_string()) {
        return text("`name`, when given, must be text.");
    }
    let new_name = args["name"].as_str().map(str::trim).filter(|n| !n.is_empty() && *n != project.name).map(str::to_owned);
    if let Some(n) = &new_name {
        if let Some(problem) = name_problem(n, &project.name, &before) {
            return text(format!("Not changed: {problem}"));
        }
    }
    let mut new_path: Option<String> = None;
    if let Some(p) = args.get("path") {
        let raw = p.as_str().map(str::trim).filter(|r| Path::new(r).is_absolute());
        let Some(raw) = raw else { return text("`path`, when given, must be a full path.") };
        let abs = resolve(Path::new(raw));
        if !same_path(&abs.to_string_lossy(), &project.path) {
            if let Some(problem) = folder_problem(&abs, &project, &before, &ctx.places) {
                return text(format!("Not moved: {problem}"));
            }
            new_path = Some(abs.to_string_lossy().into_owned());
        }
    }
    let mut color: Option<Option<String>> = None;
    if let Some(c) = args.get("color") {
        color = Some(match c {
            Value::Null => None,
            Value::String(s) if s == "none" => None,
            Value::String(s) if is_hex_color(s) => Some(s.to_lowercase()),
            _ => return text("`color` must be #rrggbb, or null (or \"none\") to clear it."),
        });
    }
    if new_name.is_none() && new_path.is_none() && color.is_none() {
        return text("Nothing to change: give a new `name`, `path` or `color`.");
    }
    if new_name.is_some() || new_path.is_some() {
        if let Some(busy) = ctx.manager_busy(&project).await {
            return text(format!("Not changed: {busy}"));
        }
    }

    let mut input = json!({"project":project.name});
    if let Some(n) = &new_name {
        input["name"] = json!(n);
    }
    if let Some(p) = &new_path {
        input["path"] = json!(p);
    }
    if let Some(c) = &color {
        input["color"] = json!(c);
    }
    let summary = update_summary(&project, new_name.as_deref(), new_path.as_deref(), color.as_ref());
    let verdict = ctx.ask(Ask { tool: UPDATE, input, summary, connection_id: None, touches_private: false, always_ask: None }).await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(&format!("change project {}", project.name), &verdict));
    }

    // The answer can come much later: the project may have been renamed, moved or removed since.
    let after = match ctx.list().await {
        Ok(l) => l,
        Err(e) => return text(format!("Not changed: {e}")),
    };
    if !after.iter().find(|p| p.name == project.name).is_some_and(|now| same_path(&now.path, &project.path)) {
        return text(format!("Not changed: \"{}\" was renamed, moved or removed while the card waited. Read projects_list and ask again.", project.name));
    }
    let stale = new_name
        .as_deref()
        .and_then(|n| name_problem(n, &project.name, &after))
        .or_else(|| new_path.as_deref().and_then(|p| folder_problem(Path::new(p), &project, &after, &ctx.places)));
    let stale = match stale {
        Some(s) => Some(s),
        None if new_name.is_some() || new_path.is_some() => ctx.manager_busy(&project).await,
        None => None,
    };
    if let Some(stale) = stale {
        return text(format!("Not changed: {stale}"));
    }

    let mut name = project.name.clone();
    if new_name.is_some() || new_path.is_some() {
        let mut body = json!({});
        if let Some(n) = &new_name {
            body["name"] = json!(n);
        }
        if let Some(p) = &new_path {
            body["path"] = json!(p);
        }
        let r = (ctx.route)("PATCH", format!("/api/projects/{}", encode_component(&project.name)), Some(body)).await;
        if !r.ok {
            return text(format!("Not changed: {}", r.error_text()));
        }
        name = r.data.as_ref().and_then(|d| d["name"].as_str()).map(str::to_owned).or_else(|| new_name.clone()).unwrap_or_else(|| project.name.clone());
    }
    if let Some(c) = &color {
        let r = (ctx.route)("PATCH", format!("/api/projects/{}/color", encode_component(&name)), Some(json!({"color":c}))).await;
        if !r.ok {
            let lead = if name != project.name || new_path.is_some() { "The project was renamed or moved, but its" } else { "The" };
            return text(format!("{lead} colour was not set: {}", r.error_text()));
        }
    }
    let mut out = json!({"outcome":"updated","name":name,"path":new_path.unwrap_or_else(|| project.path.clone())});
    if let Some(c) = &color {
        out["color"] = json!(c);
    }
    Ok(out)
}

async fn remove(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let before = ctx.list().await.map_err(Refusal::Text)?;
    let project = resolve_in(&args["project"], &before).map_err(Refusal::Text)?.clone();
    // The route also matches a project by its folder: a name that reads as another project's folder would take that one too.
    if let Some(also) = before.iter().find(|p| p.name != project.name && same_path(&p.path, &project.name)) {
        return text(format!("Not removed: the name \"{}\" is also the folder of \"{}\". Remove it in PPM instead.", project.name, also.name));
    }
    if let Some(busy) = ctx.manager_busy(&project).await {
        return text(format!("Not removed: {busy}"));
    }
    let manager_chat = ctx.manager_session(&project.path).await.is_some();
    let git = Path::new(&project.path).join(".git").exists();
    let verdict = ctx.ask(Ask { tool: REMOVE, input: json!({"project":project.name}), summary: remove_summary(&project, git, manager_chat), connection_id: None, touches_private: false, always_ask: None }).await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(&format!("remove project {}", project.name), &verdict));
    }

    let after = match ctx.list().await {
        Ok(l) => l,
        Err(e) => return text(format!("Not removed: {e}")),
    };
    if !after.iter().find(|p| p.name == project.name).is_some_and(|now| same_path(&now.path, &project.path)) {
        return text(format!("Not removed: \"{}\" was renamed, moved or removed while the card waited. Read projects_list and ask again.", project.name));
    }
    if let Some(busy) = ctx.manager_busy(&project).await {
        return text(format!("Not removed: {busy}"));
    }
    let r = (ctx.route)("DELETE", format!("/api/projects/{}", encode_component(&project.name)), None).await;
    if !r.ok {
        return text(format!("Not removed: {}", r.error_text()));
    }
    Ok(json!({"outcome":"removed","name":project.name,"path":project.path,"note":"The folder and the chat transcripts stay on disk."}))
}

async fn add(ctx: &Ctx<'_>, args: &Value) -> Answer {
    let Some(raw) = args["path"].as_str().map(str::trim).filter(|p| !p.is_empty()) else {
        return text("`path` is required: the folder's full path.");
    };
    if !Path::new(raw).is_absolute() {
        return text(format!("`path` must be a full path, such as D:\\Projects\\app or /home/me/app; got \"{}\".", raw.chars().take(200).collect::<String>()));
    }
    if args.get("name").is_some_and(|n| n.as_str().map(str::trim).is_none_or(str::is_empty)) {
        return text("`name`, when given, must be a non-empty name; leave it out to use the folder's name.");
    }
    let abs = resolve(Path::new(raw));
    let shown = abs.to_string_lossy().into_owned();
    let name = match args["name"].as_str() {
        Some(n) => n.trim().to_owned(),
        None => abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    if !abs.exists() {
        return text(format!("There is no folder at {shown}. Nothing was added."));
    }
    if !is_dir(&abs) {
        return text(format!("{shown} is a file, not a folder. Nothing was added."));
    }
    if let Some(refusal) = folder_refusal(&abs, &ctx.places) {
        return text(format!("Not added: {refusal} The Assistant does not register such a folder; the user can add it themselves from PPM's project switcher (Add project)."));
    }
    let clash = |list: &[Listed]| -> Option<String> {
        if let Some(same) = list.iter().find(|p| same_path(&p.path, &shown)) {
            return Some(format!("{shown} is already the project \"{}\".", same.name));
        }
        list.iter().any(|p| p.name == name).then(|| format!("A project is already named \"{name}\"; pass another `name`."))
    };
    let registered = |ctx: &Ctx<'_>| {
        let s = ctx.s.clone();
        async move {
            api::db(s, |db| {
                let mut st = db.prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid")?;
                let list = st.query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(list)
            })
            .await
            .unwrap_or_default()
        }
    };
    if let Some(problem) = clash(&registered(ctx).await) {
        return text(format!("Not added: {problem}"));
    }
    let git = abs.join(".git").exists();
    let verdict = ctx.ask(Ask { tool: ADD, input: json!({"path":shown,"name":name}), summary: add_summary(&name, &shown, git), connection_id: None, touches_private: false, always_ask: None }).await;
    let Verdict::Approved { .. } = verdict else {
        return text(format!("Not added: the user's approval was not given — {}", verdict.reason()));
    };

    // The answer can come much later: someone may have added it, or the folder may be gone.
    if let Some(problem) = clash(&registered(ctx).await) {
        return text(format!("Not added: {problem}"));
    }
    if !is_dir(&abs) {
        return text(format!("Not added: {shown} is no longer a folder."));
    }
    match api::add(State(ctx.s.clone()), crate::body::Body(json!({"path":shown,"name":name}), std::marker::PhantomData)).await {
        Ok((_, Json(reply))) => Ok(json!({"added":true,"name":reply["data"]["name"],"path":reply["data"]["path"]})),
        Err(failure) => text(format!("Not added: {}", failure.1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(name: &str, path: &str) -> Listed {
        Listed { name: name.into(), path: path.into() }
    }

    #[test]
    fn a_name_is_one_to_a_hundred_characters_and_unclaimed() {
        let projects = [l("app", "/w/app"), l("lib", "/w/lib")];
        for bad in ["", "a/b", "a\\b", "a\nb", &"x".repeat(101)] {
            assert_eq!(name_problem(bad, "app", &projects).as_deref(), Some("`name` must be 1-100 characters with no / or \\."), "{bad:?}");
        }
        assert_eq!(name_problem("__assistant__", "app", &projects).as_deref(), Some("\"__assistant__\" is a name PPM keeps for itself; choose another."));
        assert_eq!(name_problem("reorder", "app", &projects).as_deref(), Some("\"reorder\" is a name PPM keeps for itself; choose another."));
        assert_eq!(name_problem("lib", "app", &projects).as_deref(), Some("A project is already named \"lib\"."));
        assert_eq!(name_problem("app", "app", &projects), None);
        assert_eq!(name_problem(&"x".repeat(100), "app", &projects), None);
    }

    #[test]
    fn a_card_is_built_from_what_ppm_lists() {
        let p = l("app", "/w/app");
        let s = update_summary(&p, Some("web"), Some("/w/web"), Some(&Some("#aabbcc".into())));
        assert_eq!(s["headline"], "Rename project \"app\" to \"web\" and move it to /w/web");
        assert_eq!(s["warning"], MOVE_WARNING);
        assert_eq!(s["facts"][3], json!({"label":"New folder","value":"/w/web","tone":"warning"}));
        assert_eq!(s["facts"][4], json!({"label":"Colour","value":"#aabbcc"}));
        let s = update_summary(&p, None, None, Some(&None));
        assert_eq!(s["headline"], "Change the colour of project \"app\"");
        assert_eq!(s["facts"][2], json!({"label":"Colour","value":"None (cleared)"}));
        assert!(s.get("warning").is_none());
        // A long folder is shown whole, never cut.
        let long = format!("/w/{}", "d".repeat(400));
        assert_eq!(update_summary(&p, None, Some(&long), None)["facts"][2]["value"], long);
        let r = remove_summary(&p, true, true);
        assert_eq!(r["facts"], json!([{"label":"Folder","value":"/w/app"},{"label":"Git repository","value":"Yes"},{"label":"Manager chat","value":"Yes"}]));
        assert!(r["warning"].as_str().unwrap().ends_with("its Jira connection settings, its Jira watchers, the issues those watchers found."));
        assert_eq!(add_summary("web", "/w/web", false)["facts"][2], json!({"label":"Git repository","value":"No"}));
    }

    #[test]
    fn a_name_in_a_route_is_one_encoded_segment() {
        assert_eq!(encode_component("my app/x"), "my%20app%2Fx");
        assert_eq!(encode_component("a.b-c_d!~*'()"), "a.b-c_d!~*'()");
        assert_eq!(encode_component("é"), "%C3%A9");
        assert!(is_hex_color("#AaBb09") && !is_hex_color("#abc") && !is_hex_color("abcdefg") && !is_hex_color("#gggggg"));
    }

    #[test]
    fn a_folder_is_checked_before_anyone_is_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join("work/app")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join("file"), "x").unwrap();
        let places = Places { home: home.clone(), ppm_dir: home.join(".ppm-test"), backups: vec![], env: Default::default() };
        let current = l("app", &home.join("work/app").to_string_lossy());
        let other = l("other", &home.join("work/other").to_string_lossy());
        let list = [current.clone(), other.clone()];
        assert_eq!(folder_problem(&home.join("work/new"), &current, &list, &places).unwrap(), format!("There is no folder at {}.", home.join("work/new").display()));
        assert!(folder_problem(&home.join("file"), &current, &list, &places).unwrap().ends_with("is a file, not a folder."));
        assert!(folder_problem(&home.join(".ssh"), &current, &list, &places).unwrap().ends_with("The Assistant does not move a project there; the user can do it themselves in PPM."));
        std::fs::create_dir_all(&other.path).unwrap();
        assert!(folder_problem(Path::new(&other.path), &current, &list, &places).unwrap().ends_with("is already the project \"other\"."));
        assert_eq!(folder_problem(&home.join("work"), &current, &list, &places), None);
    }
}
