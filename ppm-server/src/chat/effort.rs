use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::os::unix::fs::OpenOptionsExt;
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
    {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let user = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"))
            .join("settings.json");
        let shown = user
            .strip_prefix(&home)
            .map(|p| format!("~/{}", p.display()))
            .unwrap_or_else(|_| user.display().to_string());
        let mut env = std::env::var("CLAUDE_CODE_EFFORT_LEVEL")
            .ok()
            .map(|v| json!({"value":v,"source":"environment"}));
        let mut cap = None;
        let mut min = 4;
        let mut sources = vec![("userSettings", user, shown)];
        if let Some(project) = project {
            sources.push(("projectSettings", project.join(".claude/settings.json"), ".claude/settings.json".into()));
        }
        for (source, path, file) in sources {
            let Ok(input) = std::fs::File::options()
                .read(true)
                .custom_flags(
                    (rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW).bits() as i32,
                )
                .open(path)
            else {
                continue;
            };
            let meta = input.metadata().map_err(|e| api::bad(e.to_string()))?;
            if !meta.is_file()
                || s.protected
                    .refuses(&meta)
                    .map_err(|e| api::bad(e.to_string()))?
            {
                continue;
            }
            let Ok(settings) = serde_json::from_reader::<_, Value>(std::io::BufReader::new(
                input.take(50 * 1024 * 1024),
            )) else {
                continue;
            };
            if let Some(v) = settings["env"]["CLAUDE_CODE_EFFORT_LEVEL"].as_str() {
                env = Some(json!({"source":source,"file":file,"value":v}))
            }
            let model = model.map(model_key);
            let local = settings["modelSettings"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| Some(model_key(k)) == model)
                .filter_map(|(_, v)| rank(&v["maxEffortLevel"]))
                .min()
                .or_else(|| rank(&settings["maxEffortLevel"]));
            if let Some(i) = local.filter(|i| *i < min) {
                min = i;
                cap = Some(json!({"value":LEVELS[i],"source":source,"file":file}));
            }
        }
        let mut status = json!({});
        if let Some(env) = env {
            let raw = env["value"].as_str().unwrap_or("").to_ascii_lowercase();
            if LEVELS.contains(&raw.as_str())
                || ["auto", "unset", "med"].contains(&raw.as_str())
                || raw
                    .trim_start()
                    .trim_start_matches(['+', '-'])
                    .starts_with(|c: char| c.is_ascii_digit())
            {
                status["env"] = env;
            }
        }
        if let Some(v) = cap {
            status["cap"] = v
        }
        Ok(json!({"status":status}))
    }
}
