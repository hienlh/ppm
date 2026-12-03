//! Settings that shape one person's PPM: the device name, the active theme, imported themes and keybinding overrides.
use super::{json_body, settings_store as store, theme_import};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, patch, put},
    Router,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/device-name", put(device_name))
        .route("/api/settings/theme", get(theme).put(set_theme))
        .route("/api/settings/keybindings", get(keybindings).put(set_keybindings))
        .route("/api/settings/themes", get(themes).post(import))
        .route("/api/settings/themes/{id}", patch(rename).delete(remove))
        .method_not_allowed_fallback(crate::static_files::unmatched_req)
        .layer(axum::extract::DefaultBodyLimit::max(128 * 1024 * 1024))
}

/// JavaScript's `String.prototype.trim`: its whitespace set is not Rust's (it has U+FEFF, and no U+0085).
pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(|c| {
        matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

// ---- device name

async fn device_name(State(s): State<Server>, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("Cannot destructure property 'device_name' from null or undefined value"));
    }
    let Some(name) = body.get("device_name").and_then(Value::as_str) else { return Err(bad("device_name must be a string")) };
    let name = js_trim(name).to_string();
    if utf16_len(&name) > 100 {
        return Err(bad("device_name must be 100 characters or less"));
    }
    let saved = name.clone();
    db(s.clone(), move |c| {
        store::put(c, "device_name", &json!(saved))?;
        Ok(())
    })
    .await?;

    let mut cloud_synced = false;
    let mut cloud_error: Option<String> = None;
    if !name.is_empty() && crate::network::cloud::get_cloud_device(&s.home).is_some() {
        match crate::network::cloud::rename_cloud_device(&s.home, &name).await {
            Ok(Some(_)) => cloud_synced = true,
            Ok(None) => {}
            Err(e) => cloud_error = Some(e),
        }
    }
    let mut out = Map::new();
    out.insert("device_name".into(), json!(name));
    out.insert("cloud_synced".into(), json!(cloud_synced));
    if let Some(err) = cloud_error {
        out.insert("cloud_error".into(), json!(err));
    }
    Ok(ok(Value::Object(out)))
}

// ---- the active theme

async fn theme(State(s): State<Server>) -> Reply {
    db(s, |c| Ok(ok(json!({ "theme": store::get(c, "theme")?.unwrap_or_else(|| json!({"style":"aurora","mode":"system"})) })))).await
}

async fn set_theme(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("null is not an object (evaluating 'body.style')"));
    }
    let style = body.get("style").and_then(Value::as_str).filter(|t| !js_trim(t).is_empty());
    let Some(style) = style else { return Err(bad("style must be a non-empty string")) };
    let mode = body.get("mode").and_then(Value::as_str).filter(|m| matches!(*m, "light" | "dark" | "system"));
    let Some(mode) = mode else { return Err(bad("mode must be light, dark, or system")) };
    let mut theme = json!({ "style": style, "mode": mode });
    if let Some(id) = body.get("customThemeId").and_then(Value::as_str) {
        theme["customThemeId"] = json!(id);
    }
    let kept = theme.clone();
    let events = s.clone();
    let reply = db(s, move |c| {
        store::put(c, "theme", &kept)?;
        Ok(ok(json!({ "theme": kept })))
    })
    .await?;
    store::announce(&events, &headers, "theme");
    Ok(reply)
}

// ---- keybinding overrides

async fn keybindings(State(s): State<Server>) -> Reply {
    db(s, |c| Ok(ok(store::get(c, "keybindings")?.unwrap_or_else(|| json!({}))))).await
}

/// `Object.entries(body)`: an object's own members, an array's or a string's positions; anything else has none.
fn entries(body: &Value) -> Result<Vec<(String, Value)>, Failure> {
    Ok(match body {
        Value::Null => return Err(bad("Object.entries requires that input parameter not be null or undefined")),
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        Value::String(t) => t.encode_utf16().enumerate().map(|(i, u)| (i.to_string(), json!(String::from_utf16_lossy(&[u])))).collect(),
        _ => Vec::new(),
    })
}

async fn set_keybindings(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    let wanted = entries(&body)?;
    let events = s.clone();
    let reply = db(s, move |c| {
        let mut current = match store::get(c, "keybindings")? {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        for (action, combo) in wanted {
            if action == "__proto__" {
                continue;
            }
            if combo.is_null() {
                current.remove(&action);
            } else {
                current.insert(action, combo);
            }
        }
        let current = Value::Object(current);
        store::put(c, "keybindings", &current)?;
        Ok(ok(current))
    })
    .await?;
    store::announce(&events, &headers, "keybindings");
    Ok(reply)
}

// ---- imported themes

async fn themes(State(s): State<Server>) -> Reply {
    db(s, |c| {
        let mut st = c.prepare("SELECT data_json FROM themes ORDER BY created_at ASC, rowid ASC")?;
        let list = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
            .collect::<Vec<_>>();
        Ok(ok(Value::Array(list)))
    })
    .await
}

/// `sanitizeName`: ASCII letters, digits, space, `_`, `.`, `-`; at most 64 characters; a name that comes to nothing is "Imported Theme".
fn sanitize_name(name: &Value) -> String {
    let text = name.as_str().unwrap_or("");
    let kept: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '.' | '-')).collect();
    let trimmed: String = kept.trim_matches(' ').chars().take(64).collect();
    if trimmed.is_empty() { "Imported Theme".into() } else { trimmed }
}

const FORBIDDEN: [&str; 13] = [";", "{", "}", "<", ">", "url(", "expression", "javascript:", "/*", "*/", "\\", "@import", "@"];

/// `assertSafeColor`: a hex, `rgb(a)`, `hsl(a)` or short named colour, free of anything that could leave a CSS declaration.
fn safe_color(raw: &Value) -> Option<String> {
    let v = js_trim(raw.as_str()?);
    let len = utf16_len(v);
    if len == 0 || len > 128 {
        return None;
    }
    let lower = v.to_lowercase();
    if FORBIDDEN.iter().any(|f| lower.contains(f)) {
        return None;
    }
    let hex = v.strip_prefix('#').is_some_and(|h| (3..=8).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let functional = ["rgba(", "rgb(", "hsla(", "hsl("].iter().any(|p| {
        v.strip_prefix(p).and_then(|rest| rest.strip_suffix(')')).is_some_and(|inner| !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | '/') || js_ws(c)))
    });
    let named = (1..=20).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphabetic());
    (hex || functional || named).then(|| v.to_string())
}

fn js_ws(c: char) -> bool {
    js_trim(&c.to_string()).is_empty()
}

fn pick(colors: &Value, keys: &[&str], fallback: &str) -> String {
    keys.iter().find_map(|k| safe_color(&colors[*k])).unwrap_or_else(|| fallback.to_string())
}

/// Precision's tokens for the mode: what a theme that leaves a colour out gets.
fn defaults(light: bool) -> [(&'static str, &'static str); 24] {
    if light {
        [
            ("bg", "#fbfbfc"), ("bgSolid", "#fbfbfc"), ("rail", "#f4f5f7"), ("panel", "#ffffff"), ("panel2", "#ffffff"), ("border", "#e8eaed"),
            ("borderSoft", "#f0f1f4"), ("text", "#16171b"), ("text2", "#6a6f78"), ("text3", "#9aa0aa"), ("accent", "#3a70f0"), ("accentFg", "#ffffff"),
            ("accent2", "#17b3a8"), ("accentWash", "rgba(58,112,240,0.09)"), ("accentWashBorder", "rgba(58,112,240,0.22)"), ("success", "#12a866"),
            ("warning", "#d9930f"), ("error", "#dc2626"), ("info", "#0e7490"), ("shadowPanel", "0 18px 44px -26px rgba(20,30,60,0.20)"),
            ("shadowFloat", "0 6px 18px -12px rgba(20,30,60,0.14)"), ("rad", "10px"), ("radSm", "7px"), ("blur", "0px"),
        ]
    } else {
        [
            ("bg", "#0c0d11"), ("bgSolid", "#0c0d11"), ("rail", "#101116"), ("panel", "#131519"), ("panel2", "#191b21"), ("border", "#23252d"),
            ("borderSoft", "#1a1c22"), ("text", "#f3f4f6"), ("text2", "#969aa4"), ("text3", "#5f636e"), ("accent", "#6698ff"), ("accentFg", "#ffffff"),
            ("accent2", "#52d1c9"), ("accentWash", "rgba(102,152,255,0.12)"), ("accentWashBorder", "rgba(102,152,255,0.30)"), ("success", "#3ddc84"),
            ("warning", "#f5b23a"), ("error", "#f87171"), ("info", "#52a8d1"), ("shadowPanel", "0 18px 44px -24px rgba(0,0,0,0.72)"),
            ("shadowFloat", "0 6px 18px -10px rgba(0,0,0,0.6)"), ("rad", "10px"), ("radSm", "7px"), ("blur", "0px"),
        ]
    }
}

/// VS Code `tokenColors` as Monaco rules: at most 200 scopes of at most 80 characters an entry, 1000 rules in all.
fn monaco_rules(token_colors: &Value) -> Result<Vec<Value>, String> {
    let Some(list) = token_colors.as_array() else { return Ok(Vec::new()) };
    let mut rules = Vec::new();
    for tc in list {
        if tc.is_null() {
            return Err("null is not an object (evaluating 'tc.scope')".into());
        }
        let scopes: Vec<Value> = match &tc["scope"] {
            Value::Array(a) => a.clone(),
            Value::String(t) if !t.is_empty() => vec![json!(t)],
            Value::Null | Value::Bool(false) | Value::String(_) => Vec::new(),
            Value::Number(n) if n.as_f64() == Some(0.0) => Vec::new(),
            other => vec![other.clone()],
        };
        let settings = &tc["settings"];
        let foreground = safe_color(&settings["foreground"]).map(|c| c.strip_prefix('#').map(str::to_string).unwrap_or(c));
        let font_style = settings["fontStyle"].as_str().filter(|f| utf16_len(f) <= 24 && f.bytes().all(|b| b.is_ascii_lowercase() || b == b' '));
        if foreground.is_none() && font_style.is_none() {
            continue;
        }
        for scope in scopes.iter().take(200) {
            if let Some(token) = scope.as_str().filter(|t| utf16_len(t) <= 80) {
                let mut rule = json!({ "token": token });
                if let Some(f) = &foreground {
                    rule["foreground"] = json!(f);
                }
                if let Some(f) = font_style {
                    rule["fontStyle"] = json!(f);
                }
                rules.push(rule);
            }
        }
    }
    rules.truncate(1000);
    Ok(rules)
}

/// `convertVscodeTheme`: a VS Code colour theme as a PPM theme, every colour checked, the rest from Precision.
fn convert(input: &Value, name_hint: &Value) -> Result<Value, String> {
    if input.is_null() {
        return Err("null is not an object (evaluating 'input.type')".into());
    }
    let light = input["type"] == "light";
    let d: std::collections::HashMap<_, _> = defaults(light).into_iter().collect();
    let c = &input["colors"];
    let c = if c.is_object() { c } else { &Value::Null };
    let bg_solid = pick(c, &["editor.background"], d["bgSolid"]);
    let accent = pick(c, &["focusBorder", "button.background"], d["accent"]);
    let accent2 = pick(c, &["terminalCursor.foreground", "charts.purple"], d["accent2"]);
    let tokens = json!({
        "bg": bg_solid, "bgSolid": bg_solid,
        "rail": pick(c, &["sideBar.background", "activityBar.background"], d["rail"]),
        "panel": pick(c, &["sideBar.background"], d["panel"]),
        "panel2": pick(c, &["editorWidget.background", "panel.background", "dropdown.background"], d["panel2"]),
        "border": pick(c, &["panel.border", "contrastBorder", "editorGroup.border"], d["border"]),
        "borderSoft": pick(c, &["sideBar.border", "editorGroup.border"], d["borderSoft"]),
        "text": pick(c, &["foreground", "editor.foreground"], d["text"]),
        "text2": pick(c, &["descriptionForeground"], d["text2"]),
        "text3": pick(c, &["disabledForeground"], d["text3"]),
        "accent": accent, "accentFg": pick(c, &["button.foreground"], d["accentFg"]), "accent2": accent2,
        "accentWash": pick(c, &["list.activeSelectionBackground", "list.inactiveSelectionBackground"], d["accentWash"]),
        "accentWashBorder": pick(c, &["list.focusOutline", "focusBorder"], d["accentWashBorder"]),
        "success": pick(c, &["charts.green", "gitDecoration.addedResourceForeground"], d["success"]),
        "warning": pick(c, &["charts.yellow", "editorWarning.foreground"], d["warning"]),
        "error": pick(c, &["charts.red", "editorError.foreground"], d["error"]),
        "info": pick(c, &["charts.blue"], d["info"]),
        "shadowPanel": d["shadowPanel"], "shadowFloat": d["shadowFloat"], "rad": d["rad"], "radSm": d["radSm"], "blur": "0px",
    });
    let hint = if name_hint.is_null() { &input["name"] } else { name_hint };
    Ok(json!({
        "id": format!("custom-{}", uuid::Uuid::new_v4()),
        "name": sanitize_name(hint),
        "style": "custom",
        "mode": if light { "light" } else { "dark" },
        "swatch": [tokens["bgSolid"], tokens["accent"], tokens["accent2"]],
        "tokens": tokens,
        "editor": { "base": if light { "vs" } else { "vs-dark" }, "rules": monaco_rules(&input["tokenColors"])?, "colors": {} },
        "syntax": { "shikiTheme": if light { "github-light" } else { "github-dark-dimmed" } },
    }))
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn import_from_json_str(value: &str, name_hint: &Value) -> Result<Vec<Value>, String> {
    if utf16_len(value) > theme_import::MAX_JSON_BYTES {
        return Err("JSON exceeds 5 MB limit".into());
    }
    let parsed: Value = serde_json::from_str(value).map_err(|_| "Invalid JSON".to_string())?;
    Ok(vec![convert(&parsed, name_hint)?])
}

fn import_from_vsix_bytes(bytes: &[u8], name_hint: &Value) -> Result<Vec<Value>, String> {
    let extracted = theme_import::extract_vsix_themes(bytes)?;
    let mut converted = Vec::with_capacity(extracted.len());
    for item in extracted {
        let hint = if js_truthy(name_hint) {
            Value::String(format!("{} {}", sanitize_name(name_hint), item.label))
        } else {
            Value::String(item.label)
        };
        converted.push(convert(&item.json, &hint)?);
    }
    if converted.is_empty() {
        return Err("No valid themes to import".into());
    }
    Ok(converted)
}

async fn import(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("null is not an object (evaluating 'body.source')"));
    }
    let source = body["source"].as_str().filter(|v| matches!(*v, "json" | "url" | "vsix" | "upload"));
    let Some(source) = source else { return Err(bad("source must be one of: json, url, vsix, upload")) };
    let Some(value) = body["value"].as_str().filter(|v| !v.is_empty()) else { return Err(bad("value is required")) };
    let imported = match source {
        "json" | "upload" => import_from_json_str(value, &body["name"]).map_err(bad)?,
        "vsix" => {
            let fetched = theme_import::safe_fetch(value, theme_import::MAX_VSIX_BYTES)
                .await
                .map_err(bad)?;
            let name_hint = body["name"].clone();
            tokio::task::spawn_blocking(move || import_from_vsix_bytes(&fetched.bytes, &name_hint))
                .await
                .map_err(|e| bad(format!("Theme extraction task failed: {e}")))?
                .map_err(bad)?
        }
        "url" => {
            let fetched = theme_import::safe_fetch(value, theme_import::MAX_VSIX_BYTES)
                .await
                .map_err(bad)?;
            if theme_import::looks_like_vsix(&fetched.final_url, &fetched.content_type) {
                let name_hint = body["name"].clone();
                tokio::task::spawn_blocking(move || import_from_vsix_bytes(&fetched.bytes, &name_hint))
                    .await
                    .map_err(|e| bad(format!("Theme extraction task failed: {e}")))?
                    .map_err(bad)?
            } else {
                let without_bom = fetched.bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&fetched.bytes);
                let text = String::from_utf8_lossy(without_bom);
                import_from_json_str(&text, &body["name"]).map_err(bad)?
            }
        }
        _ => unreachable!(),
    };
    let (kept, source) = (imported, source.to_string());
    let events = s.clone();
    let reply = db(s, move |c| {
        let tx = c.transaction()?;
        let now = chrono::Utc::now().timestamp_millis();
        for theme in &kept {
            tx.execute(
                "INSERT INTO themes(id, name, mode, source, data_json, created_at, updated_at) VALUES(?1,?2,?3,?4,?5,?6,?6)",
                params![theme["id"].as_str(), theme["name"].as_str(), theme["mode"].as_str(), source, theme.to_string(), now],
            )?;
        }
        tx.commit()?;
        Ok(ok(json!({ "themes": kept })))
    })
    .await?;
    store::announce(&events, &headers, "themes");
    Ok(reply)
}

async fn remove(State(s): State<Server>, headers: HeaderMap, Path(id): Path<String>) -> Reply {
    if !id.starts_with("custom-") {
        return Err(bad("Cannot delete a built-in theme"));
    }
    let events = s.clone();
    let reply = db(s, move |c| {
        if c.execute("DELETE FROM themes WHERE id=?1", [&id])? == 0 {
            return Err(Failure(StatusCode::NOT_FOUND, "Theme not found".into()));
        }
        Ok(ok(json!({ "deleted": id })))
    })
    .await?;
    store::announce(&events, &headers, "themes");
    Ok(reply)
}

async fn rename(State(s): State<Server>, headers: HeaderMap, Path(id): Path<String>, body: Bytes) -> Reply {
    if !id.starts_with("custom-") {
        return Err(bad("Cannot rename a built-in theme"));
    }
    let body = json_body(&body)?;
    if body.is_null() {
        return Err(bad("null is not an object (evaluating 'body.name')"));
    }
    let name = sanitize_name(&body["name"]);
    let events = s.clone();
    let reply = db(s, move |c| {
        let stored: Option<String> = c.query_row("SELECT data_json FROM themes WHERE id=?1", [&id], |r| r.get(0)).optional()?;
        let Some(mut theme) = stored.and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return Err(Failure(StatusCode::NOT_FOUND, "Theme not found".into()));
        };
        theme["name"] = json!(name);
        c.execute("UPDATE themes SET name=?1, data_json=?2, updated_at=?3 WHERE id=?4", params![name, theme.to_string(), chrono::Utc::now().timestamp_millis(), id])?;
        Ok(ok(theme))
    })
    .await?;
    store::announce(&events, &headers, "themes");
    Ok(reply)
}
