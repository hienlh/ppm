use super::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
pub(crate) struct Runs(Arc<Mutex<HashMap<(String, String, String), Value>>>);

impl Runs {
    pub(super) fn active(&self, name: &str, slug: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .keys()
            .filter(|(n, s, _)| n == name && s == slug)
            .map(|(_, _, k)| k.clone())
            .collect()
    }
    pub(super) fn tasks(&self, name: &str, slug: &str) -> Value {
        let mut result = json!({});
        for ((n, s, key), run) in self.0.lock().unwrap().iter() {
            if n == name && s == slug {
                if let Some(id) = key.strip_prefix("task-") {
                    result[id] = run.clone();
                }
            }
        }
        result
    }
}
struct Active(Server, (String, String, String));
impl Active {
    fn begin(s: &Server, name: &str, slug: &str, kind: &str) -> Result<Self, Failure> {
        let key = (name.into(), slug.into(), kind.into());
        Self::reserve(s, key, kind)
    }
    fn reserve(s: &Server, key: (String, String, String), kind: &str) -> Result<Self, Failure> {
        let mut runs = s.spec_runs.0.lock().unwrap();
        if let Some(busy) = runs.get(&key) {
            let message = if let Some(id) = key.2.strip_prefix("task-") {
                format!("Task {id}'s tests are already running ({}, started {}); wait for that call to answer.",busy["kind"].as_str().unwrap(),busy["startedAt"].as_str().unwrap())
            } else {
                format!("A {kind} run is already in progress.")
            };
            return Err(conflict(message));
        }
        runs.insert(
            key.clone(),
            json!({"kind":kind,"startedAt":format!("{:.3}",jiff::Timestamp::now())}),
        );
        drop(runs);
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

pub(super) async fn task_route(
    State(s): State<Server>,
    Path((name, slug, id, kind)): Path<(String, String, String, String)>,
) -> api::Reply {
    ensure_project(&s, &name).await?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(api::bad("Unknown task"));
    }
    if !matches!(kind.as_str(), "red" | "green") {
        return Err(Failure(StatusCode::NOT_FOUND, "Unknown action".into()));
    }
    task_check(s, name, slug, id, kind).await.map(api::ok)
}

fn quoted(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_./:@%+=,-".contains(&c))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn conflict(s: impl Into<String>) -> Failure {
    Failure(StatusCode::CONFLICT, s.into())
}

pub(super) async fn task_check(
    s: Server,
    name: String,
    slug: String,
    id: String,
    kind: String,
) -> Result<Value, Failure> {
    let project = name.clone();
    let path = api::db(s.clone(), move |db| api::project_path(db, &project)).await?;
    let view = read::detail(s.clone(), name.clone(), slug.clone()).await?;
    let task = view["tasks"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["id"] == id))
        .cloned()
        .unwrap_or(Value::Null);
    let red = kind == "red";
    if task["next"] != kind {
        return Err(conflict(if red && view["checks"] != "thorough" {
            "This spec is Standard: there is no red step; call task_done.".into()
        } else if !red && task["status"] == "running" {
            "Call task_red first: the tests must fail before the code is written.".into()
        } else {
            format!("Task {id} is not waiting for its {kind} check.")
        }));
    }
    let template = view["testCommand"]["task"]
        .as_str()
        .filter(|_| {
            view["phases"]["design"]["status"] == "approved"
                && view["phases"]["tasks"]["status"] == "approved"
        })
        .ok_or_else(|| conflict("There is no approved task command."))?;
    let hashes = tasks::hash_tests(&s, &name, &path, &task)?;
    let files = task["tests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let previous = &task["run"][if red { "startHashes" } else { "lockedHashes" }];
    if red {
        let missing = files
            .iter()
            .copied()
            .filter(|f| hashes[*f].is_null())
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(conflict(format!(
                "Write the test file{} first: {}.",
                if missing.len() == 1 { "" } else { "s" },
                missing.join(", ")
            )));
        }
        if files.iter().all(|f| hashes[*f] == previous[*f]) {
            return Err(conflict(format!("None of {} changed since the task started: write the new tests for this task first.",files.join(", "))));
        }
    } else {
        let edited = files
            .iter()
            .copied()
            .filter(|f| hashes[*f] != previous[*f])
            .collect::<Vec<_>>();
        if !edited.is_empty() {
            return Err(conflict(format!("Refused: {} changed after the red check. Put the test back as it was (the code must change, not the test), or ask the user to restart the task.",edited.join(", "))));
        }
    }
    let command = template.replace(
        "{files}",
        &files
            .iter()
            .map(|f| quoted(f))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let active = Active::reserve(
        &s,
        (name.clone(), slug.clone(), format!("task-{id}")),
        &kind,
    )?;
    let run = report(&s, &path, &command, 300).await?;
    let result=api::db(s.clone(),{
        let (s,name,slug,id)=(s.clone(),name.clone(),slug.clone(),id.clone());
        move|db|{
            let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut input=read::load(&s,&name,&path,&slug)?;
            if input["state"]["tasks"][&id]!=task["run"] || input["state"]["approvals"]!=view["approvals"] || tasks::hash_tests(&s,&name,&path,&task)?!=hashes{
                return Err(conflict(format!("Task {id} changed state while its tests ran.")));
            }
            let handle=tokio::runtime::Handle::current();
            let current=handle.block_on(read::view(input.clone()))?;
            if current["phases"]["design"]["status"]!="approved" || current["phases"]["tasks"]["status"]!="approved" {return Err(conflict("The approved plan changed while its tests ran."));}
            let now=format!("{:.3}",jiff::Timestamp::now());
            let outcome=run["verdict"]["outcome"].as_str().unwrap();
            let ok=if red {outcome=="fail"}else{outcome=="pass"};
            let st=&mut input["state"]["tasks"][&id];
            if ok && red{st["status"]=json!("red");st["red"]=run["record"].clone();st["lockedHashes"]=hashes;st.as_object_mut().unwrap().remove("lastRun");}
            else if ok {st["status"]=json!("done");st["green"]=run["record"].clone();st["finishedAt"]=json!(now);st.as_object_mut().unwrap().remove("lastRun");
                input["format"]=json!("tick");input["task"]=json!(id);
                let doc=handle.block_on(read::view(input.clone()))?;
                if input["docs"]["tasks"]!=doc {tasks::write_tasks(&s,&name,&path,&slug,doc.as_str().unwrap())?;input["docs"]["tasks"]=doc;}
            }else{st["lastRun"]=run["record"].clone();}
            input["state"]["updatedAt"]=json!(now);
            tasks::persist(&s,&path,&slug,&input["state"])?;
            input["format"]=Value::Null;
            tx.commit()?;
            if let Some(runs)=input["taskRuns"].as_object_mut(){runs.remove(&id);}
            let spec=handle.block_on(read::view(input))?;
            let v=&run["verdict"];
            let counts=if v["failed"].is_number()||v["passed"].is_number(){format!(" ({} failing, {} passing)",v["failed"].as_i64().unwrap_or(0),v["passed"].as_i64().unwrap_or(0))}else{String::new()};
            let names=v["failing"].as_array().into_iter().flatten().filter_map(Value::as_str).take(8).collect::<Vec<_>>().join("; ");
            let names=if names.is_empty(){names}else{format!("\nFailing: {names}")};
            let lines=run["record"]["output"].as_str().unwrap().split('\n').collect::<Vec<_>>();
            let summary=format!("{outcome}{counts} — {}{names}\n--- last lines ---\n{}",v["reason"].as_str().unwrap(),lines[lines.len().saturating_sub(25)..].join("\n"));
            if !ok {
                let why=match outcome{"pass"=>"the tests already pass — they must fail before the code exists.","broken"=>"the tests did not run (a load, import or compile error is not a red). Make them load and fail on an assertion.","empty"=>"no test ran: check the _Test:_ files and the test command.",_=>"the run hit its time limit."};
                return Err(conflict(if red{format!("Not a valid red: {why}\n{summary}")}else{format!("Not green yet: {summary}")}));
            }
            Ok(json!({"message":if red{format!("Red: {summary}\nThe test files are now locked. Write the code, then call task_green.")}else{format!("Green: task {id} done.")},"spec":spec}))
        }
    }).await;
    drop(active);
    let mut result = result?;
    if !red {
        let others = result["spec"]["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|t| matches!(t["status"].as_str(), Some("running" | "red")));
        let suffix = if others {
            "The whole suite is checked when the tasks running beside it finish.".into()
        } else {
            let suite = suite(s, name, slug).await?;
            result["spec"] = suite["spec"].clone();
            suite["message"].as_str().unwrap().to_owned()
        };
        result["message"] = json!(format!("{} {suffix}", result["message"].as_str().unwrap()));
    }
    Ok(result)
}
