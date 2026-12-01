use super::connection::{call_ls_rpc, discover_language_server_connection};
use crate::{api, basic::settings_store, Server};
use regex::Regex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};

pub const DEFAULT_EFFORT: &str = "high";
const MODELS_KEY: &str = "antigravity_models";
const COMMANDS_KEY: &str = "antigravity_slash_commands";
const MAX_COMMAND_PROJECTS: usize = 100;
const EFFORT_ORDER: &[&str] = &["low", "medium", "high", "xhigh"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgyModelEntry {
    pub model_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgyModels {
    pub available: Vec<AgyModelEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
}

pub fn to_base_model_id(id: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)-(low|medium|high|xhigh)$").unwrap());
    RE.replace(id, "").into_owned()
}

pub fn to_base_model_label(label: &str) -> String {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*\((low|medium|high|xhigh)\)\s*$").unwrap());
    RE.replace(label, "").trim().to_owned()
}

fn extract_effort(id: &str, label: Option<&str>) -> Option<&'static str> {
    static ID_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)-(low|medium|high|xhigh)$").unwrap());
    static LABEL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\((low|medium|high|xhigh)\)\s*$").unwrap());
    let matched = ID_RE
        .captures(id)
        .and_then(|c| c.get(1))
        .or_else(|| label.and_then(|l| LABEL_RE.captures(l)).and_then(|c| c.get(1)))?;
    match matched.as_str().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        _ => None,
    }
}

fn sorted_efforts(set: &HashSet<&'static str>) -> Vec<&'static str> {
    EFFORT_ORDER
        .iter()
        .copied()
        .filter(|e| set.contains(e))
        .collect()
}

pub fn parse_agy_models(raw: &Value) -> Option<AgyModels> {
    let list = raw
        .get("availableModels")
        .or_else(|| raw.get("available"))
        .and_then(Value::as_array)?;
    let mut available = Vec::new();
    for m in list {
        let Some(model_id) = m.get("modelId").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(model_id);
        available.push(AgyModelEntry {
            model_id: model_id.to_owned(),
            name: name.to_owned(),
        });
    }
    if available.is_empty() {
        return None;
    }
    let current = raw
        .get("currentModelId")
        .or_else(|| raw.get("current"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(AgyModels { available, current })
}

pub fn remember_agy_models(db: &Connection, raw: &Value) {
    let Some(models) = parse_agy_models(raw) else {
        return;
    };
    let Ok(val) = serde_json::to_value(&models) else {
        return;
    };
    if settings_store::get(db, MODELS_KEY).ok().flatten().as_ref() != Some(&val) {
        let _ = settings_store::put(db, MODELS_KEY, &val);
    }
}

pub fn stored_agy_models(db: &Connection) -> Option<AgyModels> {
    let raw = settings_store::get(db, MODELS_KEY).ok().flatten()?;
    parse_agy_models(&raw)
}

pub fn agy_model_options(models: Option<&AgyModels>) -> Vec<Value> {
    let Some(models) = models else {
        return vec![];
    };
    let default_base = models.current.as_deref().map(to_base_model_id);
    let mut index_by_val: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<(Value, HashSet<&'static str>)> = Vec::new();

    for m in &models.available {
        let value = to_base_model_id(&m.model_id);
        let idx = if let Some(&i) = index_by_val.get(&value) {
            i
        } else {
            let mut opt = json!({
                "value": value,
                "label": to_base_model_label(&m.name),
            });
            if default_base.as_deref() == Some(value.as_str()) {
                opt["isDefault"] = json!(true);
            }
            let i = entries.len();
            index_by_val.insert(value, i);
            entries.push((opt, HashSet::new()));
            i
        };
        if let Some(effort) = extract_effort(&m.model_id, Some(&m.name)) {
            entries[idx].1.insert(effort);
        }
    }

    entries
        .into_iter()
        .map(|(mut opt, efforts)| {
            if !efforts.is_empty() {
                opt["supportedEfforts"] = json!(sorted_efforts(&efforts));
            }
            opt
        })
        .collect()
}

pub fn parse_ls_models(raw: &Value) -> Vec<Value> {
    let Some(configs) = raw.get("clientModelConfigs").and_then(Value::as_array) else {
        return vec![];
    };
    if configs.is_empty() {
        return vec![];
    }

    let mut by_base: HashMap<String, usize> = HashMap::new();
    let mut by_raw_label: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<(Value, HashSet<&'static str>)> = Vec::new();

    for cfg in configs {
        let Some(raw_label) = cfg.get("label").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let raw_value = cfg
            .get("modelId")
            .and_then(Value::as_str)
            .or_else(|| cfg.pointer("/modelOrAlias/model").and_then(Value::as_str))
            .or_else(|| cfg.pointer("/modelOrAlias/alias").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(raw_value) = raw_value else { continue };
        let value = to_base_model_id(raw_value);
        let label = to_base_model_label(raw_label);
        let idx = if let Some(&i) = by_base.get(&value) {
            i
        } else {
            let i = entries.len();
            by_base.insert(value.clone(), i);
            entries.push((json!({"value": value, "label": label}), HashSet::new()));
            i
        };
        if let Some(effort) = extract_effort(raw_value, Some(raw_label)) {
            entries[idx].1.insert(effort);
        }
        by_raw_label.insert(raw_label.to_owned(), idx);
    }

    let all: Vec<Value> = entries
        .into_iter()
        .map(|(mut opt, efforts)| {
            if !efforts.is_empty() {
                opt["supportedEfforts"] = json!(sorted_efforts(&efforts));
            }
            opt
        })
        .collect();

    if all.is_empty() {
        return vec![];
    }

    let ordered_labels: Vec<&str> = raw
        .pointer("/clientModelSorts/0/groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|g| {
            g.get("modelLabels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        })
        .collect();

    if ordered_labels.is_empty() {
        return all;
    }

    let mut seen = HashSet::new();
    let mut sorted = Vec::new();
    for raw_label in ordered_labels {
        if let Some(&idx) = by_raw_label.get(raw_label) {
            let val = all[idx]["value"].as_str().unwrap_or("").to_owned();
            if seen.insert(val) {
                sorted.push(all[idx].clone());
            }
        }
    }
    for opt in all {
        let val = opt["value"].as_str().unwrap_or("").to_owned();
        if seen.insert(val) {
            sorted.push(opt);
        }
    }
    sorted
}

pub async fn fetch_models_live(s: &Server, custom_home: Option<&Path>) -> Vec<Value> {
    let stored = api::db(s.clone(), |db| Ok(stored_agy_models(db)))
        .await
        .ok()
        .flatten();
    let from_agy = agy_model_options(stored.as_ref());
    let from_app = match discover_language_server_connection(custom_home) {
        Some(conn) => call_ls_rpc(&conn, "GetCascadeModelConfigData", 3_000)
            .await
            .ok()
            .flatten()
            .map(|raw| parse_ls_models(&raw))
            .unwrap_or_default(),
        None => vec![],
    };
    if from_app.is_empty() {
        return from_agy;
    }
    let agy_by_value: HashMap<&str, &Value> = from_agy
        .iter()
        .filter_map(|m| m["value"].as_str().map(|v| (v, m)))
        .collect();
    let default_base = stored
        .as_ref()
        .and_then(|st| st.current.as_deref())
        .map(to_base_model_id);
    from_app
        .into_iter()
        .map(|mut m| {
            let val = m["value"].as_str().unwrap_or("").to_owned();
            if m.get("supportedEfforts").is_none() {
                if let Some(eff) = agy_by_value
                    .get(val.as_str())
                    .and_then(|a| a.get("supportedEfforts"))
                {
                    m["supportedEfforts"] = eff.clone();
                }
            }
            if default_base.as_deref() == Some(val.as_str()) {
                m["isDefault"] = json!(true);
            }
            m
        })
        .collect()
}

pub fn resolve_model_id(
    model: Option<&str>,
    effort: Option<&str>,
    agy: Option<&AgyModels>,
) -> Option<String> {
    let chosen = model
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != "__default__" && *m != "pro");
    if matches!(chosen, Some("flash" | "flash_lite")) {
        return chosen.map(str::to_owned);
    }
    let from = chosen.or_else(|| agy.and_then(|a| a.current.as_deref()))?;
    let base = to_base_model_id(from);
    let suffix = chosen.and_then(|c| extract_effort(c, None));
    let raw_effort = effort
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .or(suffix)
        .unwrap_or(DEFAULT_EFFORT)
        .to_ascii_lowercase();
    let norm_effort = match raw_effort.as_str() {
        "low" => "low",
        "medium" => "medium",
        "xhigh" | "max" => "xhigh",
        _ => "high",
    };
    let wanted = format!("{base}-{norm_effort}");
    let available: Vec<&str> = agy
        .map(|a| a.available.iter().map(|m| m.model_id.as_str()).collect())
        .unwrap_or_default();
    if available.is_empty() || available.contains(&wanted.as_str()) {
        return Some(wanted);
    }
    if norm_effort == "xhigh" {
        let high = format!("{base}-high");
        if available.contains(&high.as_str()) {
            return Some(high);
        }
    }
    if available.contains(&base.as_str()) {
        return Some(base);
    }
    available
        .into_iter()
        .find(|id| to_base_model_id(id) == base)
        .map(str::to_owned)
        .or(Some(wanted))
}

// ── Slash commands (antigravity-commands.ts) ──

pub fn parse_agy_commands(raw: &Value) -> Vec<Value> {
    let Some(arr) = raw.as_array() else {
        return vec![];
    };
    let mut out = Vec::new();
    for entry in arr {
        let Some(name) = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.chars().any(char::is_whitespace))
        else {
            continue;
        };
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(name));
        if let Some(desc) = entry.get("description").and_then(Value::as_str) {
            obj.insert("description".into(), json!(desc));
        }
        let hint = entry
            .pointer("/input/hint")
            .and_then(Value::as_str)
            .or_else(|| entry.get("hint").and_then(Value::as_str))
            .filter(|h| !h.is_empty());
        if let Some(h) = hint {
            obj.insert("hint".into(), json!(h));
        }
        out.push(Value::Object(obj));
    }
    out
}

pub fn remember_agy_commands(db: &Connection, project_path: &str, raw: &Value) {
    let commands = parse_agy_commands(raw);
    if project_path.is_empty() || commands.is_empty() {
        return;
    }
    let mut stored = settings_store::get(db, COMMANDS_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let val = Value::Array(commands);
    if stored.get(project_path) == Some(&val) {
        return;
    }
    stored.shift_remove(project_path);
    stored.insert(project_path.to_owned(), val);
    while stored.len() > MAX_COMMAND_PROJECTS {
        if let Some(first) = stored.keys().next().cloned() {
            stored.shift_remove(&first);
        } else {
            break;
        }
    }
    let _ = settings_store::put(db, COMMANDS_KEY, &Value::Object(stored));
}

pub fn agy_slash_items(db: &Connection, project_path: &str) -> Option<Vec<Value>> {
    let stored = settings_store::get(db, COMMANDS_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.as_object().cloned())?;
    let raw = stored
        .get(project_path)
        .or_else(|| stored.values().last())?;
    let cmds = parse_agy_commands(raw);
    if cmds.is_empty() {
        return None;
    }
    Some(
        cmds.into_iter()
            .map(|c| {
                let mut item = json!({
                    "type": "command",
                    "name": c["name"],
                    "description": c["description"].as_str().unwrap_or(""),
                    "scope": "bundled",
                });
                if let Some(hint) = c["hint"].as_str().filter(|h| !h.is_empty()) {
                    item["argumentHint"] = json!(hint);
                }
                item
            })
            .collect(),
    )
}
