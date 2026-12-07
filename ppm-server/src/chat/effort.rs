use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;
use std::{collections::HashMap, io::Read, path::PathBuf};

pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/providers/{provider}/effort-status",
        get(read),
    )
}

fn model_key(name: &str) -> String {
    static SUFFIX: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"\[[^\]]*\]$",
            r"@.*$",
            r"-v\d+(?::\d+)?$",
            r"^(?:[a-z-]+\.)?anthropic\.",
            r"-\d{8}$",
        ]
        .map(|r| Regex::new(r).unwrap())
        .into()
    });
    SUFFIX
        .iter()
        .fold(name.to_lowercase(), |s, re| re.replace(&s, "").into_owned())
}
const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
fn rank(value: &Value) -> Option<usize> {
    LEVELS
        .iter()
        .position(|level| value.as_str() == Some(*level))
}
async fn read(
    State(s): State<Server>,
    Path((project, provider)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s.clone(), move |db| {
        let project = PathBuf::from(api::chat_project_path(db, &s.home, &project)?);
        if provider != "claude" {
            if ["codex", "antigravity", "cursor"].contains(&provider.as_str()) {
                return Ok(api::ok(json!({"status":null})));
            }
            return Err(api::Failure(
                axum::http::StatusCode::NOT_FOUND,
                format!("Provider \"{provider}\" not found"),
            ));
        }
        claude_status(&s, Some(&project), q.get("model").map(String::as_str)).map(api::ok)
    })
    .await
}

/// What overrides Claude's effort outside PPM: the user's settings, the environment and, given a project, its own settings.
pub(crate) fn claude_status(s: &Server, project: Option<&std::path::Path>, model: Option<&str>) -> Result<Value, api::Failure> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let (user, shown) = user_settings_file(&home);
    let mut files = vec![("userSettings", user)];
    if let Some(project) = project {
        files.push(("projectSettings", project.join(".claude/settings.json")));
    }
    let mut sources = Vec::new();
    for (source, path) in files {
        let Ok(input) = crate::platform::open_regular_nofollow(&path) else {
            continue;
        };
        let meta = input.metadata().map_err(|e| api::bad(e.to_string()))?;
        if !meta.is_file() || s.protected.refuses(&meta).map_err(|e| api::bad(e.to_string()))? {
            continue;
        }
        let Ok(settings) = serde_json::from_reader::<_, Value>(std::io::BufReader::new(input.take(50 * 1024 * 1024))) else {
            continue;
        };
        sources.push(json!({"source": source, "settings": settings}));
    }
    Ok(json!({"status": overrides(&sources, process_env().as_deref(), model, &shown)}))
}

/// TS `userSettingsFile`: where the CLI keeps its user settings, and how it is shown (`~/` for the home folder).
fn user_settings_file(home: &std::path::Path) -> (PathBuf, String) {
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
        .join("settings.json");
    let shown = user
        .strip_prefix(home)
        .map(|p| format!("~/{}", p.display()))
        .unwrap_or_else(|_| user.display().to_string());
    (user, shown)
}

fn process_env() -> Option<String> {
    std::env::var("CLAUDE_CODE_EFFORT_LEVEL").ok()
}

/// TS `effortEnvMeaning`: whether the CLI reads the variable at all (a level, `auto`/`unset`/`med`, or a number).
fn env_means_something(raw: &str) -> bool {
    let raw = raw.to_ascii_lowercase();
    LEVELS.contains(&raw.as_str())
        || ["auto", "unset", "med"].contains(&raw.as_str())
        || raw.trim_start().trim_start_matches(['+', '-']).starts_with(|c: char| c.is_ascii_digit())
}

/// TS `effortOverrides`, over the settings sources lowest priority first (`get_settings`' `sources`, or the files the
/// estimate read): the `CLAUDE_CODE_EFFORT_LEVEL` that wins (the highest source that sets it, else the environment)
/// and the lowest cap (`modelSettings` for the model replaces a source's `maxEffortLevel`; `max` caps nothing).
fn overrides(sources: &[Value], process_env: Option<&str>, model: Option<&str>, user_file: &str) -> Value {
    let place = |source: &str| -> Value {
        let file = match source {
            "userSettings" => Some(user_file),
            "projectSettings" => Some(".claude/settings.json"),
            "localSettings" => Some(".claude/settings.local.json"),
            _ => None,
        };
        let mut v = json!({"source": source});
        if let Some(file) = file {
            v["file"] = json!(file);
        }
        v
    };
    let sources: Vec<&Value> = sources.iter().filter(|s| s["settings"].is_object()).collect();
    let mut status = json!({});
    let env = sources
        .iter()
        .rev()
        .find_map(|s| {
            let value = s["settings"]["env"]["CLAUDE_CODE_EFFORT_LEVEL"].as_str()?;
            let mut v = json!({"value": value});
            v.as_object_mut().unwrap().extend(place(s["source"].as_str().unwrap_or("")).as_object().unwrap().clone());
            Some(v)
        })
        .or_else(|| process_env.map(|v| json!({"value": v, "source": "environment"})));
    if let Some(env) = env.filter(|e| env_means_something(e["value"].as_str().unwrap_or(""))) {
        status["env"] = env;
    }
    let model = model.map(model_key);
    let mut min = LEVELS.len() - 1;
    for s in sources {
        let settings = &s["settings"];
        let own = settings["modelSettings"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| Some(model_key(k)) == model)
            .filter_map(|(_, v)| rank(&v["maxEffortLevel"]))
            .min()
            .or_else(|| rank(&settings["maxEffortLevel"]));
        if let Some(i) = own.filter(|i| *i < min) {
            min = i;
            let mut cap = json!({"value": LEVELS[i]});
            cap.as_object_mut().unwrap().extend(place(s["source"].as_str().unwrap_or("")).as_object().unwrap().clone());
            status["cap"] = cap;
        }
    }
    status
}

/// TS `supportedLevels`: the model's levels as the CLI's `initialize` answer lists them; `None` for a model it does
/// not list.
fn supported_levels(models: &Value, model: &str) -> Option<Value> {
    let bare = |name: &str| Regex::new(r"\[[^\]]*\]$").unwrap().replace(&name.to_lowercase(), "").into_owned();
    let want = bare(model);
    let hit = models.as_array()?.iter().find(|m| {
        [&m["value"], &m["resolvedModel"]].iter().any(|n| n.as_str().filter(|n| !n.is_empty()).is_some_and(|n| bare(n) == want))
    })?;
    let levels: Vec<Value> = hit["supportedEffortLevels"].as_array().into_iter().flatten().filter(|l| rank(l).is_some()).cloned().collect();
    Some(json!(levels))
}

/// TS `effortStatusFromCli`: the running CLI's `get_settings` answer as a status, its overrides plus what it said it
/// sends (`observed`) and, when its `initialize` answer lists the model, the levels the model takes.
pub(crate) fn status_from_cli(answer: &Value, models: &Value, requested: Option<&str>) -> Value {
    let model = answer["applied"]["model"].as_str();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let (_, shown) = user_settings_file(&home);
    let sources: Vec<Value> = answer["sources"].as_array().cloned().unwrap_or_default();
    let mut status = overrides(&sources, process_env().as_deref(), model, &shown);
    let level = |v: Option<&str>| v.filter(|l| LEVELS.contains(l)).map_or(Value::Null, |l| json!(l));
    let mut observed = json!({"requested": level(requested), "applied": level(answer["applied"]["effort"].as_str())});
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        observed["model"] = json!(m);
    }
    status["observed"] = observed;
    if let Some(supported) = model.and_then(|m| supported_levels(models, m)) {
        status["supported"] = supported;
    }
    status
}

/// TS `effortOverrideLogLine`, for a status the CLI reported: the session log's line when the turn does not send the
/// effort it was started with.
pub(crate) fn override_log_line(status: &Value) -> Option<String> {
    let observed = &status["observed"];
    let requested = observed["requested"].as_str()?;
    let applied = observed["applied"].as_str();
    let env = status.get("env").filter(|e| env_means_something(e["value"].as_str().unwrap_or("")));
    let reason = if env.is_some() {
        "env"
    } else if applied == Some(requested) {
        return None;
    } else if status["cap"]["value"].as_str().is_some_and(|cap| rank(&json!(requested)) > rank(&json!(cap))) {
        "cap"
    } else {
        "model"
    };
    let place = |setting: &Value| -> String {
        if let Some(file) = setting["file"].as_str() {
            return file.to_owned();
        }
        match setting["source"].as_str().unwrap_or("") {
            "userSettings" => "~/.claude/settings.json",
            "projectSettings" => ".claude/settings.json",
            "localSettings" => ".claude/settings.local.json",
            "policySettings" => "managed settings",
            "flagSettings" => "the settings PPM passes to Claude Code",
            "environment" => "the environment PPM runs in",
            other => other,
        }
        .to_owned()
    };
    let by = match (reason, env, status.get("cap")) {
        ("env", Some(env), _) => format!("CLAUDE_CODE_EFFORT_LEVEL={} in {}", env["value"].as_str().unwrap_or(""), place(env)),
        ("cap", _, Some(cap)) => format!("maxEffortLevel {} in {}", cap["value"].as_str().unwrap_or(""), place(cap)),
        _ => format!("what {} allows", observed["model"].as_str().unwrap_or("the model")),
    };
    Some(format!("Effort {requested} was picked; Claude Code sends {} ({by})", applied.unwrap_or("no effort")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_answer_becomes_a_status_with_what_it_sends() {
        let answer = json!({
            "sources": [
                {"source": "userSettings", "settings": {"env": {"CLAUDE_CODE_EFFORT_LEVEL": "medium"}}},
                null,
                {"source": "policySettings", "settings": {"maxEffortLevel": "high", "modelSettings": {"claude-sonnet-5-5-20260101": {"maxEffortLevel": "xhigh"}}}},
            ],
            "applied": {"model": "claude-sonnet-5-5", "effort": "medium"},
        });
        let models = json!([{"value": "sonnet[1m]", "resolvedModel": "claude-sonnet-5-5[1m]", "supportedEffortLevels": ["low", "high", "extra"]}]);
        let status = status_from_cli(&answer, &models, Some("max"));
        assert_eq!(status["env"]["source"], "userSettings");
        assert_eq!(status["cap"], json!({"value": "xhigh", "source": "policySettings"}));
        assert_eq!(status["observed"], json!({"requested": "max", "applied": "medium", "model": "claude-sonnet-5-5"}));
        assert_eq!(status["supported"], json!(["low", "high"]));
        let line = override_log_line(&status).unwrap();
        assert!(line.starts_with("Effort max was picked; Claude Code sends medium (CLAUDE_CODE_EFFORT_LEVEL=medium in "), "{line}");
        let capped = json!({"cap": {"value": "high", "source": "policySettings"}, "observed": {"requested": "max", "applied": "high"}});
        assert_eq!(override_log_line(&capped).unwrap(), "Effort max was picked; Claude Code sends high (maxEffortLevel high in managed settings)");
        assert_eq!(override_log_line(&json!({"observed": {"requested": "high", "applied": "high"}})), None);
        assert_eq!(status_from_cli(&json!({}), &json!([]), Some("extra"))["observed"], json!({"requested": null, "applied": null}));
    }
}
