//! Everything one run of a script schedule needs before its process starts (`script-launch.ts`):
//! the inputs with the secrets decrypted, a log that masks them, the state, the script on disk, the
//! ctx host. Shared by the tick runner and the always-on supervisor. Answers an error instead of a
//! child when the schedule cannot run as saved.
use super::{files, guard, log::RunLog, process::{OnCall, OnLine, ScriptInit, ScriptProcess, SpawnOptions}};
use crate::{
    api,
    schedules::{definition, secrets::{self, Masker}, view},
    Server,
};
use serde_json::{json, Map, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub struct Launched {
    pub child: ScriptProcess,
    pub log: Arc<RunLog>,
    /// Hides the secrets in any text, such as the error the script ended with.
    pub mask: Masker,
    /// What the run's `ai.ask` and `ai.chat` calls have cost so far.
    pub cost: Arc<Mutex<f64>>,
}

impl Launched {
    pub fn cost_usd(&self) -> f64 {
        *self.cost.lock().unwrap()
    }
}

pub async fn launch(s: &Server, schedule: &Value, heartbeat_timeout: Option<Duration>) -> Result<Launched, String> {
    let id = schedule["id"].as_i64().unwrap_or(0);
    if s.schedules.script(id).is_some() {
        return Err("It is already running".into());
    }
    if let Some(pid) = s.schedules.blocked_by(id) {
        return Err(format!("Its previous process (pid {pid}) is still running and could not be stopped"));
    }
    let path = schedule["project_path"].as_str().unwrap_or("").to_owned();
    if !std::path::Path::new(&path).exists() {
        return Err(format!("The project folder {path} does not exist"));
    }
    let decls: Vec<Value> = serde_json::from_str(schedule["inputs_json"].as_str().unwrap_or("[]")).map_err(|e| e.to_string())?;
    let values: Map<String, Value> = serde_json::from_str(schedule["input_values_json"].as_str().unwrap_or("{}")).map_err(|e| e.to_string())?;
    let secret_values = secrets::read(&s.home, schedule["secrets_enc"].as_str())?;
    let secret_keys: Vec<String> = secret_values.keys().cloned().collect();
    let missing = definition::missing_required(&decls, &values, &secret_keys);
    if !missing.is_empty() {
        return Err(format!("Fill in {} before it can run", missing.join(", ")));
    }
    let mask = Masker::new(secret_values.values().filter_map(Value::as_str));
    let log = Arc::new(RunLog::new(s.schedules.ring(id), mask.clone()));
    let cost = Arc::new(Mutex::new(0.0));
    let host = super::ctx::host(s.clone(), schedule.clone());
    let on_call: OnCall = {
        let cost = cost.clone();
        Arc::new(move |method, params| {
            let (host, cost) = (host.clone(), cost.clone());
            Box::pin(async move {
                let result = host(method, params).await?;
                if let Some(spent) = result["costUsd"].as_f64() {
                    *cost.lock().unwrap() += spent;
                }
                Ok(result)
            })
        })
    };
    let on_line: OnLine = {
        let log = log.clone();
        Arc::new(move |line, cut| log.push(line, cut))
    };
    let project_name = {
        let lookup = path.clone();
        api::db(s.clone(), move |db| Ok(view::resolve_project(db, &lookup))).await.ok().flatten().map(|(n, _)| n)
    }
    .unwrap_or_else(|| std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let script_path = files::write_script(&s.home, id, schedule["script"].as_str().unwrap_or("")).map_err(|e| format!("Could not start its process: {}", mask.mask(&e.to_string(), false)))?;
    let state = schedule["state_json"].as_str().filter(|t| serde_json::from_str::<Value>(t).is_ok()).unwrap_or("{}");
    let inputs = resolve_ordered(&decls, &values, &secret_values);
    let message = format!(
        "{{\"t\":\"init\",\"schedule\":{},\"project\":{},\"inputs\":{},\"state\":{},\"scriptPath\":{}}}",
        definition::ordered_json(&[("id", json!(id)), ("name", schedule["name"].clone()), ("mode", schedule["mode"].clone())]),
        definition::ordered_json(&[("name", json!(project_name)), ("path", json!(path))]),
        inputs,
        state,
        Value::from(script_path.to_string_lossy().as_ref()),
    );
    let (cwd, token) = (std::path::PathBuf::from(&path), uuid::Uuid::new_v4().to_string());
    let started = guard::start(s, id, token, |token| SpawnOptions { init: ScriptInit { message }, cwd, token, on_call, on_line, heartbeat_timeout }).await;
    match started {
        None => Err("It is already running".into()),
        Some(Err(e)) => Err(format!("Could not start its process: {}", mask.mask(&e.to_string(), false))),
        Some(Ok(child)) => Ok(Launched { child, log, mask, cost }),
    }
}

/// `resolveInputValues` as JSON text, keys in declaration order: the value, else the default, else none.
fn resolve_ordered(decls: &[Value], values: &Map<String, Value>, secrets: &Map<String, Value>) -> String {
    let resolved = definition::resolve_inputs(decls, values, secrets);
    let pairs: Vec<(&str, Value)> = decls.iter().filter_map(|d| {
        let key = d["key"].as_str()?;
        resolved.get(key).map(|v| (key, v.clone()))
    }).collect();
    definition::ordered_json(&pairs)
}
