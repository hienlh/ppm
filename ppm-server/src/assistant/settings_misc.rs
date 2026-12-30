//! The last Settings rows the PPM Assistant reaches: the PPM memory switch and where its search by meaning runs, the
//! one Web Browser switch that lets chats in without a card, and the interface preferences kept on the server
//! (Appearance's tab and editor options, Keep Screen Awake, opening designs in a window). Every write is a route of the pane.
//!
//! Protection: everything here is direct, except moving memory search to an API, which sends the memory's text off
//! the machine, and switching on "Chats may use PPM's browser without asking", which removes the card every chat's
//! first browser call shows: those ask with a card. Switching that one off is direct. The embedding endpoint, model and key stay refused (`settings_refused.rs`).
//! Interface preferences go through `PUT /api/settings/ui-prefs` with only the keys listed in `UI_PREF_WRITES`.
use super::settings_catalog::{Entry, Spec};
use crate::web_browser::settings::parse_settings;
use super::settings_entries::{ai, put, Base};
use rusqlite::Connection;
use serde_json::{json, Value};

/// The route that stores the one Web Browser switch the Assistant reaches (`web_browser::save_ai_without_asking`).
pub(crate) const WEB_BROWSER_NO_ASK_ROUTE: &str = "/api/web-browser/ai-without-asking";

fn web_browser_no_ask(db: &Connection) -> bool {
    crate::bootstrap::choices::read(db, "web_browser").map(|v| parse_settings(&v).ai_without_asking).unwrap_or(false)
}

/// The interface preferences a settings write may send, as `(catalog key, category, label, ui-pref key, spec)`.
pub(crate) const UI_PREF_WRITES: [&str; 11] = [
    "tabWrap",
    "wordWrap",
    "gutterChanges",
    "editorTabStyle",
    "explorerSkin",
    "keepScreenAwake",
    "designWindows",
    "railClassic",
    "railPlacements",
    "shellCommandStyle",
    "accountsView",
];

fn ui_pref(db: &Connection, key: &str) -> Value {
    db.query_row("SELECT value FROM settings WHERE key='ui_prefs'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| v[key].clone())
        .unwrap_or(Value::Null)
}

pub(super) fn misc_rows(_db: &Connection) -> Vec<Entry> {
    let mut out = vec![
        Base::direct("memory.enabled", "memory", "Memory → PPM memory (one store for every provider)", Spec::Boolean)
            .with(|db| json!(ai(db)["memory"]["enabled"] == true), |_, v| put("/api/memory/settings", json!({"enabled": v}))),
        Base::direct("memory.embedding.source", "memory", "Memory → Search by meaning", Spec::Enum {
            values: vec!["off".into(), "local".into(), "api".into()],
            labels: &[("off", "Off"), ("local", "On this machine"), ("api", "Through an API")],
        })
        .with(
            |db| ai(db)["memory"]["embedding"]["source"].as_str().map(|s| json!(s)).unwrap_or(json!("off")),
            |_, v| put("/api/memory/settings", json!({"embedding": {"source": v}})),
        )
        .when(|_, after| after == &json!("api"), "when it moves search to an API")
        .reason("It sends the memory's text to another service"),
        // The proxy's one switch the Assistant reaches; its on/off and key stay the user's (`settings_refused.rs`).
        Base::direct(
            "proxy.oauth_tool_passthrough",
            "proxy",
            "API Proxy → Pass tool requests through on subscription accounts (raw use of a subscription account for whoever holds the proxy key)",
            Spec::Boolean,
        )
        .with(
            |db| json!(crate::proxy::oauth_passthrough::tool_passthrough_on(db)),
            |_, v| put(crate::proxy::oauth_passthrough::TOOL_PASSTHROUGH_ROUTE, json!({"enabled": v})),
        )
        .when(|_, after| after == &json!(true), "when it switches it on")
        .reason("It lets whoever holds the proxy key use a subscription account's raw API"),
        // The user's own preference, off unless they switch it on. Settings → Web Browser still decides whether the browser
        // runs and whether chats may drive it at all; a turn nobody is in stays refused.
        Base::direct(
            "web_browser.ai_without_asking",
            "web-browser",
            "Web Browser → Chats may use PPM's browser without asking",
            Spec::Boolean,
        )
        .with(|db| json!(web_browser_no_ask(db)), |_, v| put(WEB_BROWSER_NO_ASK_ROUTE, json!({"enabled": v})))
        .when(|_, after| after == &json!(true), "when it switches it on")
        .reason("It removes the card every chat's first browser call shows, for every project")
        .noted("On: any chat of any project opens, reads, clicks and types in PPM's browser with no card, in PPM and on Telegram, including on sites the browser is signed in to; all chats share the one AI tab. Off: each chat asks once for 4 hours, and a chat that already holds that permission keeps it until it ends. A turn PPM started by itself still asks or is refused, and Web Browser off or WEB_BROWSER_ENABLED=0 on the host still block everything."),
    ];
    let bool_spec = || Spec::Boolean;
    for (key, category, label, pref) in [
        ("appearance.tab_wrap", "appearance", "Appearance → Wrap tabs onto more rows", "tabWrap"),
        ("appearance.word_wrap", "appearance", "Appearance → Word wrap in the editor (desktop)", "wordWrap"),
        ("appearance.gutter_changes", "appearance", "Appearance → Changed lines in the gutter", "gutterChanges"),
        ("general.keep_screen_awake", "general", "General → Keep the screen awake", "keepScreenAwake"),
        ("design.open_in_window", "design", "Design → Open designs in a window", "designWindows"),
        ("appearance.rail_classic", "appearance", "Appearance → Classic rail (every item on the left rail)", "railClassic"),
    ] {
        out.push(Base::direct(key, category, label, bool_spec()).with(move |db| ui_pref(db, pref), move |_, v| put("/api/settings/ui-prefs", json!({ pref: v }))));
    }
    out.push(
        Base::direct("appearance.editor_tab_style", "appearance", "Appearance → Tab style", Spec::Enum {
            values: vec!["default".into(), "boxed".into(), "pill".into()],
            labels: &[("default", "Default"), ("boxed", "Boxed"), ("pill", "Pill")],
        })
        .with(|db| ui_pref(db, "editorTabStyle"), |_, v| put("/api/settings/ui-prefs", json!({"editorTabStyle": v}))),
    );
    out.push(
        Base::direct("appearance.explorer_skin", "appearance", "Appearance → Explorer skin", Spec::Enum {
            values: vec!["auto".into(), "windows".into(), "macos".into()],
            labels: &[("auto", "Follow the system"), ("windows", "Windows"), ("macos", "macOS")],
        })
        .with(|db| ui_pref(db, "explorerSkin"), |_, v| put("/api/settings/ui-prefs", json!({"explorerSkin": v}))),
    );
    // Where the user moved left-rail items (`src/web/lib/rail/rail-model.ts`); the whole map is written at once.
    out.push(
        Base::direct("appearance.rail_placements", "appearance", "Appearance → Where each left-rail item sits", Spec::PlaceMap { max_items: 200, places: &["rail", "more", "hidden"] })
            .with(|db| ui_pref(db, "railPlacements"), |_, v| put("/api/settings/ui-prefs", json!({"railPlacements": v}))),
    );
    out.push(
        Base::direct("general.tool_calls_in_chat", "general", "General → Tool calls in chat", Spec::Enum {
            values: vec!["card".into(), "terminal".into()],
            labels: &[("card", "Blocks"), ("terminal", "Claude Code")],
        })
        .with(|db| ui_pref(db, "shellCommandStyle"), |_, v| put("/api/settings/ui-prefs", json!({"shellCommandStyle": v}))),
    );
    // How Settings → Accounts lists the accounts: only a way of looking at them, so direct both ways. The table
    // unless "cards" was saved, as the pane reads it.
    out.push(
        Base::direct("accounts.view", "accounts", "Accounts → Show accounts as a table or as cards", Spec::Enum {
            values: vec!["table".into(), "cards".into()],
            labels: &[("table", "Table"), ("cards", "Cards")],
        })
        .with(
            |db| if ui_pref(db, "accountsView") == json!("cards") { json!("cards") } else { json!("table") },
            |_, v| put("/api/settings/ui-prefs", json!({"accountsView": v})),
        ),
    );
    // File Filters → Project scope: a project's own filters, over the global ones ("Not set" = the global list).
    let projects: Vec<String> = _db
        .prepare("SELECT name FROM projects ORDER BY sort_order, name")
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default();
    for project in projects {
        for (suffix, field, label, spec) in [
            ("exclude", "filesExclude", "Hidden from the file tree", Spec::StringList { max_items: 200, max_length: 200 }),
            ("search_exclude", "searchExclude", "Left out of search", Spec::StringList { max_items: 200, max_length: 200 }),
            ("use_ignore_files", "useIgnoreFiles", "Follow .gitignore", Spec::Boolean),
        ] {
            let (read_p, write_p) = (project.clone(), project.clone());
            out.push(
                Base::direct(format!("files.projects.{project}.{suffix}"), "files", format!("File Filters → {project} → {label}"), spec).with(
                    move |db| project_filter(db, &read_p, field),
                    move |_, v| super::settings_catalog::WriteCall { method: "PATCH", path: format!("/api/projects/{write_p}/settings"), body: json!({"files": { field: v }}) },
                ),
            );
        }
    }
    out
}

/// A project's own file filter, or null when it follows the global one.
fn project_filter(db: &Connection, project: &str, field: &str) -> Value {
    db.query_row("SELECT filters FROM projects WHERE name=?1", [project], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| v[field].clone())
        .unwrap_or(Value::Null)
}

/// The file filter keys a project's settings route may be sent by these tools; nothing else that route stores.
pub(crate) const PROJECT_FILTER_KEYS: [&str; 3] = ["filesExclude", "searchExclude", "useIgnoreFiles"];

/// One project's settings route, which the tools may send only that project's file filters.
fn project_filters_path(path: &str) -> bool {
    path.strip_prefix("/api/projects/")
        .and_then(|r| r.strip_suffix("/settings"))
        .is_some_and(|p| !p.is_empty() && !p.contains(['/', '\\', '?', '#', '%']) && p != "..")
}

/// The routes these rows write that are not a fixed path: a project's settings.
pub(crate) fn route_allowed(method: &str, path: &str) -> bool {
    method == "PATCH" && project_filters_path(path)
}

/// Why a body for one of these routes is refused even though the route is allowed: a project's settings take its file
/// filters only (never the smart-approval lists the same route stores), UI preferences only `UI_PREF_WRITES`.
pub(crate) fn body_refusal(path: &str, body: &Value) -> Option<&'static str> {
    if project_filters_path(path)
        && !(body.as_object().is_some_and(|o| o.len() == 1)
            && body["files"].as_object().is_some_and(|f| !f.is_empty() && f.keys().all(|k| PROJECT_FILTER_KEYS.contains(&k.as_str()))))
    {
        return Some("Only a project's file filters may be changed here");
    }
    if path == "/api/settings/ui-prefs" && !body.as_object().is_some_and(|o| !o.is_empty() && o.keys().all(|k| UI_PREF_WRITES.contains(&k.as_str()))) {
        return Some("Those are not interface preferences the settings tools change");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
               INSERT INTO settings VALUES('ui_prefs','{"tabWrap":true,"explorerSkin":"macos"}');
               INSERT INTO settings VALUES('ai','{"memory":{"enabled":true,"embedding":{"source":"local"}}}');
               CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);"#,
        )
        .unwrap();
        db
    }
    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn the_rows_read_the_stored_preferences_and_write_one_key_each() {
        let db = scratch();
        assert_eq!((entry(&db, "appearance.tab_wrap").read)(&db), json!(true));
        assert_eq!((entry(&db, "appearance.word_wrap").read)(&db), Value::Null, "never set");
        assert_eq!((entry(&db, "appearance.explorer_skin").read)(&db), json!("macos"));
        assert_eq!((entry(&db, "general.keep_screen_awake").write)(&db, &json!(true)).body, json!({"keepScreenAwake": true}));
        assert_eq!((entry(&db, "memory.enabled").read)(&db), json!(true));
        assert_eq!((entry(&db, "memory.embedding.source").read)(&db), json!("local"));
        assert_eq!((entry(&db, "memory.embedding.source").write)(&db, &json!("off")).body, json!({"embedding":{"source":"off"}}));
        db.execute_batch("CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER, filters TEXT); INSERT INTO projects VALUES('web','/w',0,'{\"filesExclude\":[\"dist\"]}');").unwrap();
        let ex = entry(&db, "files.projects.web.exclude");
        assert_eq!((ex.read)(&db), json!(["dist"]));
        assert_eq!((ex.write)(&db, &json!(["dist", "tmp"])).body, json!({"files":{"filesExclude":["dist","tmp"]}}));
        assert_eq!((entry(&db, "files.projects.web.use_ignore_files").read)(&db), Value::Null, "follows the global setting");
        for key in ["memory.embedding.url", "memory.embedding.model"] {
            assert!(matches!(lookup(&db, key), Lookup::Refused(_)), "{key}");
        }
    }

    #[test]
    fn only_moving_memory_search_to_an_api_asks() {
        let db = scratch();
        let source = entry(&db, "memory.embedding.source");
        assert_eq!(change_tier(&source, &json!("local"), &json!("api")), Tier::Card);
        assert_eq!(change_tier(&source, &json!("api"), &json!("off")), Tier::Direct);
        assert_eq!(change_tier(&entry(&db, "appearance.tab_wrap"), &json!(true), &json!(false)), Tier::Direct);
    }

    /// The rail and "Tool calls in chat" are the user's own look: direct both ways, and only their own key is sent.
    #[test]
    fn the_rail_and_tool_call_look_are_direct_and_write_their_own_key() {
        let db = scratch();
        let classic = entry(&db, "appearance.rail_classic");
        assert_eq!(change_tier(&classic, &json!(false), &json!(true)), Tier::Direct);
        assert_eq!((classic.write)(&db, &json!(true)).body, json!({"railClassic": true}));
        let look = entry(&db, "general.tool_calls_in_chat");
        assert_eq!(change_tier(&look, &json!("card"), &json!("terminal")), Tier::Direct);
        assert_eq!(change_tier(&look, &json!("terminal"), &json!("card")), Tier::Direct);
        assert!(crate::assistant::settings_catalog::check_value(&look, &json!("rows")).is_err());
        let places = entry(&db, "appearance.rail_placements");
        assert_eq!(change_tier(&places, &json!({}), &json!({"journal": "hidden"})), Tier::Direct);
        let map = json!({"journal": "rail", "w:logs": "hidden"});
        assert_eq!(crate::assistant::settings_catalog::check_value(&places, &map), Ok(map.clone()));
        assert!(crate::assistant::settings_catalog::check_value(&places, &json!({"journal": "pinned"})).is_err());
        assert!(crate::assistant::settings_catalog::check_value(&places, &json!({"": "rail"})).is_err());
        let write = (places.write)(&db, &map);
        assert_eq!((write.path.as_str(), &write.body), ("/api/settings/ui-prefs", &json!({"railPlacements": map})));
        for body in [json!({"railClassic": true}), json!({"railPlacements": {}}), json!({"shellCommandStyle": "card"})] {
            assert_eq!(body_refusal("/api/settings/ui-prefs", &body), None, "{body}");
        }
        assert!(body_refusal("/api/settings/ui-prefs", &json!({"sidebarWidth": 300})).is_some());
    }

    /// ppm/541: the Assistant reads the switch directly and turns it off directly; turning it on is a card.
    #[test]
    fn the_browser_without_asking_switch_reads_direct_and_asks_only_to_switch_on() {
        let db = scratch();
        let row = entry(&db, "web_browser.ai_without_asking");
        assert_eq!(row.category, "web-browser");
        assert_eq!((row.read)(&db), json!(false), "off unless the user turned it on");
        db.execute("INSERT INTO settings VALUES('web_browser','{\"enabled\":true,\"aiWithoutAsking\":true}')", []).unwrap();
        assert_eq!((row.read)(&db), json!(true));
        assert_eq!(change_tier(&row, &json!(false), &json!(true)), Tier::Card, "on asks");
        assert_eq!(change_tier(&row, &json!(true), &json!(false)), Tier::Direct, "off does not");
        assert!(row.card_reason.is_some_and(|r| r.contains("card")));
        let write = (row.write)(&db, &json!(true));
        assert_eq!((write.method, write.path.as_str(), write.body), ("PUT", "/api/web-browser/ai-without-asking", json!({"enabled": true})));
        assert_eq!(super::super::settings_catalog::settings_field_link(row.category, &row.key), "/?openSettings=web-browser&settingsField=web_browser.ai_without_asking");
    }

    /// The Accounts view is only a way of looking: the Assistant reads it (the table when nothing is saved), changes it
    /// directly both ways, sends only its own key, and takes only table or cards.
    #[test]
    fn the_accounts_view_is_direct_reads_the_table_by_default_and_writes_its_own_key() {
        let db = scratch();
        let view = entry(&db, "accounts.view");
        assert_eq!((view.read)(&db), json!("table"), "the table when nothing is saved");
        assert_eq!(change_tier(&view, &json!("table"), &json!("cards")), Tier::Direct);
        assert_eq!(change_tier(&view, &json!("cards"), &json!("table")), Tier::Direct);
        let write = (view.write)(&db, &json!("cards"));
        assert_eq!((write.path.as_str(), &write.body), ("/api/settings/ui-prefs", &json!({"accountsView": "cards"})));
        assert!(crate::assistant::settings_catalog::check_value(&view, &json!("tiles")).is_err());
        assert_eq!(body_refusal("/api/settings/ui-prefs", &json!({"accountsView": "cards"})), None);
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ui_prefs',?)", [r#"{"accountsView":"cards"}"#]).unwrap();
        assert_eq!((view.read)(&db), json!("cards"));
    }

    /// Switching tool pass-through on hands raw subscription use to the proxy key's holder: a card. Off is direct.
    #[test]
    fn the_proxy_tool_passthrough_asks_to_switch_on_and_reads_its_config_row() {
        let db = scratch();
        let row = entry(&db, "proxy.oauth_tool_passthrough");
        assert_eq!(row.category, "proxy");
        assert_eq!((row.read)(&db), json!(false), "off unless switched on");
        db.execute("INSERT INTO config VALUES('proxy_oauth_tool_passthrough','true')", []).unwrap();
        assert_eq!((row.read)(&db), json!(true));
        assert_eq!(change_tier(&row, &json!(false), &json!(true)), Tier::Card, "on asks");
        assert_eq!(change_tier(&row, &json!(true), &json!(false)), Tier::Direct, "off does not");
        let write = (row.write)(&db, &json!(true));
        assert_eq!((write.method, write.path.as_str(), write.body), ("PUT", "/api/settings/proxy/oauth-tool-passthrough", json!({"enabled": true})));
        for key in ["proxy.enabled", "proxy.auth_key"] {
            assert!(matches!(lookup(&db, key), Lookup::Refused(_)), "{key} stays the user's");
        }
    }
}
