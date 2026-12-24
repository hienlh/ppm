//! Settings → Overnight, per project, for the PPM Assistant: every field is readable; a write sends the project's whole
//! settings with one field changed to `PUT /api/overnight/projects/<name>/settings`, the pane's own route.
//!
//! Protection follows `overnight::settings::loosenings`, the route's own rule. A change that lets the nights do more
//! (switching Overnight on, a higher level, more items or chats, a bigger budget, a smaller morning reserve, a longer
//! night, an entry taken off the dangerous list) asks with a card, and then the route itself does not apply it: it raises
//! Overnight's own card (`overnight::raise`), applied only when a person presses Allow there, so `settings_set` answers
//! `pending` and records nothing yet. A change that makes them do less is direct. No limits and switching a dangerous
//! category off need the project's name typed in Settings, so they are refused here with the link.
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::{put, Base};
use crate::overnight::settings::{loosenings, Settings};
use rusqlite::Connection;
use serde_json::{json, Value};

const PANE: &str = "overnight";
const TYPED: &str = "needs the project's name typed in Settings → Overnight: hand the user the link, never send it yourself";

fn settings_path(project: &str) -> String {
    format!("/api/overnight/projects/{project}/settings")
}
fn current(db: &Connection, project: &str) -> Value {
    let s = crate::overnight::store::load_settings(db, project).unwrap_or_default();
    let mut v = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
    if let Some(o) = v.as_object_mut() {
        o.remove("levelSet");
    }
    v
}
/// `dangerous.extraCommands` → `dangerous.extra_commands`: the catalog key's spelling of a settings field.
fn snake(field: &str) -> String {
    field.chars().flat_map(|c| if c.is_ascii_uppercase() { vec!['_', c.to_ascii_lowercase()] } else { vec![c] }).collect()
}
fn pointer(field: &str) -> String {
    format!("/{}", field.replace('.', "/"))
}
/// Whether moving this one field from `before` to `after` lets a night do more, judged on otherwise default settings.
/// A value that does not make valid settings asks (fails closed).
fn loosens(field: &str, before: &Value, after: &Value) -> bool {
    let with = |v: &Value| {
        let mut s = serde_json::to_value(Settings::default()).unwrap_or_else(|_| json!({}));
        if let Some(slot) = s.pointer_mut(&pointer(field)) {
            *slot = v.clone();
        }
        serde_json::from_value::<Settings>(s).ok()
    };
    match (with(before), with(after)) {
        (Some(old), Some(new)) => !loosenings(&old, &new).is_empty(),
        _ => true,
    }
}

fn row(project: &str, field: &'static str, label: &str, spec: Spec) -> Entry {
    let key = format!("overnight.projects.{project}.{}", snake(field));
    let (read_p, write_p) = (project.to_owned(), project.to_owned());
    Base::direct(key, PANE, format!("Overnight → {project} → {label}"), spec)
        .with(
            move |db| current(db, &read_p).pointer(&pointer(field)).cloned().unwrap_or(Value::Null),
            move |db, v| {
                let mut body = current(db, &write_p);
                if let Some(slot) = body.pointer_mut(&pointer(field)) {
                    *slot = v.clone();
                }
                put(&settings_path(&write_p), body)
            },
        )
        .when(move |before, after| loosens(field, before, after), "when it lets the nights do more")
        .reason("It lets the nights do more; Overnight then asks again on its own card, which only a person's Allow applies")
}

pub(super) fn overnight_rows(db: &Connection) -> Vec<Entry> {
    let projects: Vec<String> = db
        .prepare("SELECT name FROM projects ORDER BY sort_order, name")
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default();
    let mut out = vec![];
    for p in projects {
        let pct = |unset| Spec::Decimal { min: 0.0, max: 100.0, unit: Some("%"), unset };
        out.push(row(&p, "enabled", "On for this project", Spec::Boolean));
        out.push(
            row(&p, "autonomy", "Autonomy level", Spec::Enum {
                values: vec!["off".into(), "manager_decides".into(), "no_limits".into()],
                labels: &[("off", "Off"), ("manager_decides", "Manager decides"), ("no_limits", "No limits")],
            })
            .validates(|_, after, before| (after == &json!("no_limits") && before != after).then(|| format!("No limits {TYPED}"))),
        );
        out.push(row(&p, "maxItems", "Items a night", Spec::Int { min: 1, max: 10, unit: None }));
        out.push(row(&p, "maxChildren", "Chats per item", Spec::Int { min: 1, max: 3, unit: None }));
        out.push(row(&p, "weeklyCap", "Budget: share of the week", pct(None)));
        out.push(row(&p, "fiveHourStop", "Stop at this share of the 5-hour window", pct(None)));
        out.push(row(&p, "morningReserve", "Morning reserve", pct(None)));
        for (field, label) in [("planAt", "Ask the manager for the list at"), ("cardAt", "Evening card at"), ("answerBy", "Answer by"), ("startAt", "Start at"), ("wakeAt", "Wake at")] {
            out.push(row(&p, field, label, Spec::Time));
        }
        out.push(row(&p, "providers", "Providers", Spec::StringList { max_items: 3, max_length: 32 }));
        out.push(row(&p, "dangerous.extraCommands", "Dangerous list: your commands", Spec::StringList { max_items: 100, max_length: 200 }));
        out.push(row(&p, "dangerous.extraPaths", "Dangerous list: your paths", Spec::StringList { max_items: 100, max_length: 200 }));
        out.push(
            row(&p, "dangerous.off", "Dangerous categories switched off", Spec::StringList { max_items: 20, max_length: 32 }).validates(|_, after, before| {
                let had = before.as_array().cloned().unwrap_or_default();
                after.as_array().is_some_and(|a| a.iter().any(|c| !had.contains(c))).then(|| format!("Switching a dangerous category off {TYPED}"))
            }),
        );
    }
    out
}

/// `PUT /api/overnight/projects/<one project>/settings`: the only Overnight route these rows call.
pub(crate) fn route_allowed(method: &str, path: &str) -> bool {
    method == "PUT"
        && path
            .strip_prefix("/api/overnight/projects/")
            .and_then(|r| r.strip_suffix("/settings"))
            .is_some_and(|p| !p.is_empty() && !p.contains(['/', '\\', '?', '#', '%']) && p != "..")
}

/// The project's name typed to confirm is the user's to type in Settings: a tool never sends it.
pub(crate) fn body_refusal(path: &str, body: &Value) -> Option<&'static str> {
    (route_allowed("PUT", path) && body.get("confirm").is_some()).then_some("The project's name is typed by the user in Settings → Overnight, never sent by a tool")
}

#[cfg(test)]
#[path = "settings_overnight_tests.rs"]
mod tests;
