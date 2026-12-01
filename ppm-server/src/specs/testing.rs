use super::*;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
pub(crate) struct Runs(Arc<Mutex<HashSet<(String, String, String)>>>);

impl Runs {
    pub(super) fn active(&self, name: &str, slug: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(n, s, _)| n == name && s == slug)
            .map(|(_, _, k)| k.clone())
            .collect()
    }
}
struct Active(Server, (String, String, String));
impl Active {
    fn begin(s: &Server, name: &str, slug: &str, kind: &str) -> Result<Self, Failure> {
        let key = (name.into(), slug.into(), kind.into());
        if !s.spec_runs.0.lock().unwrap().insert(key.clone()) {
            return Err(Failure(
                StatusCode::CONFLICT,
                format!("A {kind} run is already in progress."),
            ));
        }
        let active = Self(s.clone(), key);
        active.changed();
        Ok(active)
    }
    fn changed(&self) {
        let _ = self.0.events.send(
            json!({"type":"spec:changed","projectName":self.1.0,"slug":self.1.1}).to_string(),
        );
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.0.spec_runs.0.lock().unwrap().remove(&self.1);
        self.changed();
    }
}

async fn report(s: &Server, path: &str, command: &str, seconds: u64) -> Result<Value, Failure> {
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.env("CI", "1").env("FORCE_COLOR", "0");
    let mut output = crate::terminal::run::run_command(
        s,
        path,
        cmd,
        "-c",
        command,
        Duration::from_secs(seconds),
    )
    .await?;
    output["command"] = json!(command);
    output["format"] = json!("judge");
    read::view(output).await
}

pub(super) fn baseline(s: &Server, name: &str, slug: &str, path: &str, view: &Value) {
    if view["checks"] != "thorough"
        || view["current"] != "execution"
        || view["phases"]["design"]["status"] != "approved"
    {
        return;
    }
    let Some(command) = view["testCommand"]["suite"].as_str().map(str::to_owned) else {
        return;
    };
    let Ok(active) = Active::begin(s, name, slug, "baseline") else {
        return;
    };
    let (s, name, slug, path) = (s.clone(), name.to_owned(), slug.to_owned(), path.to_owned());
    let approval = view["approvals"]["design"].clone();
    tokio::spawn(async move {
        if let Ok(run) = report(&s, &path, &command, 1200).await {
            let _ = tasks::update(s, name, slug, move |state| {
                if state["approvals"]["design"] != approval {
                    return false;
                }
                state["baseline"] = run["record"].clone();
                true
            })
            .await;
        }
        drop(active);
    });
}

pub(super) async fn suite_route(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> api::Reply {
    suite(s, name, slug).await.map(api::ok)
}
pub(super) async fn suite(s: Server, name: String, slug: String) -> Result<Value, Failure> {
    let project = name.clone();
    let path = api::db(s.clone(), move |db| api::project_path(db, &project)).await?;
    let mut events = s.events.subscribe();
    while s
        .spec_runs
        .active(&name, &slug)
        .iter()
        .any(|k| k == "baseline")
    {
        if let Err(tokio::sync::broadcast::error::RecvError::Closed) = events.recv().await {
            return Err(internal("Spec event stream closed"));
        }
    }
    let view = read::detail(s.clone(), name.clone(), slug.clone()).await?;
    let Some(command) = view["testCommand"]["suite"]
        .as_str()
        .filter(|_| view["phases"]["design"]["status"] == "approved")
    else {
        return Ok(json!({"ok":false,"message":"There is no approved suite command.","spec":view}));
    };
    let active = Active::begin(&s, &name, &slug, "suite")?;
    let run = report(&s, &path, command, 1200).await?;
    drop(active);
    let mut record = run["record"].clone();
    let verdict = &run["verdict"];
    let base = &view["baseline"];
    let fresh = match verdict["outcome"].as_str() {
        Some("pass") => Vec::new(),
        Some("fail") if verdict["weak"] == false => verdict["failing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| !base["failing"].as_array().is_some_and(|b| b.contains(n)))
            .cloned()
            .collect(),
        Some("fail") if base["outcome"] == "fail" => Vec::new(),
        _ => vec![json!(format!(
            "the suite run was {}: {}",
            verdict["outcome"].as_str().unwrap(),
            verdict["reason"].as_str().unwrap()
        ))],
    };
    record["newFailures"] = json!(fresh);
    let clean = fresh.is_empty();
    let view = tasks::update(s, name, slug, move |state| {
        state["suite"] = record;
        if clean {
            if let Some(run) = state["run"].as_object_mut() {
                run.remove("suiteBlocked");
            }
        }
        true
    })
    .await?;
    if clean {
        Ok(json!({"ok":true,"message":"Whole suite: no new failures.","spec":view}))
    } else {
        let names = fresh
            .iter()
            .take(5)
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; ");
        Ok(
            json!({"ok":false,"spec":view,"message":format!("Whole suite: {} new failure{} since the baseline — {names}. Fix them, then check the suite again.",fresh.len(),if fresh.len()==1{""}else{"s"})}),
        )
    }
}
