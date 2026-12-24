use super::*;

fn wave(view: &Value) -> Option<usize> {
    let tasks = view["tasks"].as_array()?;
    view["waves"]["waves"].as_array()?.iter().position(|row| {
        row.as_array()
            .into_iter()
            .flatten()
            .any(|id| !tasks.iter().any(|t| t["id"] == *id && t["done"] == true))
    })
}
fn blocked(message: impl Into<String>) -> Failure {
    Failure(StatusCode::CONFLICT, message.into())
}
fn ready(view: &Value) -> Result<usize, Failure> {
    if view["current"] != "execution" {
        return Err(blocked(format!(
            "Approve {} first.",
            view["current"].as_str().unwrap()
        )));
    }
    if let Some(issue) = view["waves"]["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["severity"] == "error")
    {
        return Err(blocked(issue["message"].as_str().unwrap()));
    }
    let n = wave(view).ok_or_else(|| blocked("Every required task is already done."))?;
    if view["suite"]["newFailures"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        return Err(blocked(
            "The whole suite has new failures; fix them and check the suite first.",
        ));
    }
    Ok(n)
}
pub(super) fn run_all_blocker(view: &Value) -> Option<String> {
    ready(view).err().map(|e| e.1)
}

pub(super) async fn run_all_for_mode(
    s: Server,
    name: String,
    slug: String,
    mode: &str,
) -> Result<String, Failure> {
    if mode == "sessions" {
        let res = start(s, name, slug, String::new(), String::new()).await?;
        return Ok(res["message"].as_str().unwrap_or_default().to_owned());
    }
    if s.spec_schedulers.live(&name, &slug) {
        return Err(blocked(
            "The tasks are already running in task chats; stop that run first.",
        ));
    }
    let view = read::detail(s.clone(), name.clone(), slug).await?;
    ready(&view)?;
    let session = view["sessionId"]
        .as_str()
        .ok_or_else(|| blocked("This spec has no chat to run the tasks in."))?;
    let message = read::view(json!({"format":"runAllMessage","view":view})).await?;
    crate::chat::socket::send_project_turn(
        s,
        name,
        session.into(),
        message.as_str().unwrap().into(),
    )
    .await
    .map_err(|_| blocked("The spec's chat could not take the tasks."))?;
    Ok("The tasks were handed to the spec's chat.".to_owned())
}

pub(super) async fn run(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
    raw: Bytes,
) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if body["mode"] == "sessions" {
        return start(
            s,
            name,
            slug,
            field(&body, "providerId").into(),
            field(&body, "permissionMode").into(),
        )
        .await
        .map(api::ok);
    }
    if s.spec_schedulers.live(&name, &slug) {
        return Err(blocked(
            "The tasks are already running in task chats; stop that run first.",
        ));
    }
    let view = read::detail(s.clone(), name.clone(), slug).await?;
    ready(&view)?;
    let session = view["sessionId"]
        .as_str()
        .ok_or_else(|| blocked("This spec has no chat to run the tasks in."))?;
    let message = read::view(json!({"format":"runAllMessage","view":view})).await?;
    crate::chat::socket::send_project_turn(
        s,
        name,
        session.into(),
        message.as_str().unwrap().into(),
    )
    .await
    .map_err(|_| blocked("The spec's chat could not take the tasks."))?;
    Ok(api::ok(
        json!({"message":"The tasks were handed to the spec's chat.","spec":view}),
    ))
}

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
type Key = (String, String);
#[derive(Clone, Default)]
pub(crate) struct Controllers(Arc<Mutex<HashMap<Key, watch::Sender<bool>>>>);
impl Controllers {
    pub(super) fn live(&self, name: &str, slug: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .contains_key(&(name.into(), slug.into()))
    }
}
struct Controller {
    server: Server,
    name: String,
    slug: String,
    provider: String,
    permission: String,
    checked: isize,
    children: HashMap<String, (String, Option<Instant>)>,
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.server
            .spec_schedulers
            .0
            .lock()
            .unwrap()
            .remove(&(self.name.clone(), self.slug.clone()));
    }
}
pub(super) async fn stop(s: &Server, name: &str, slug: &str) -> bool {
    let stop = s
        .spec_schedulers
        .0
        .lock()
        .unwrap()
        .get(&(name.into(), slug.into()))
        .cloned();
    if let Some(stop) = stop {
        stop.send_replace(true);
        stop.closed().await;
        true
    } else {
        false
    }
}
pub(super) async fn start(
    s: Server,
    name: String,
    slug: String,
    mut provider: String,
    permission: String,
) -> Result<Value, Failure> {
    let view = read::detail(s.clone(), name.clone(), slug.clone()).await?;
    if provider.is_empty() {
        let driver = view["sessionId"].as_str().unwrap_or("").to_owned();
        provider = api::db(s.clone(), move |db| {
            // Each task chat runs on the spec chat's own provider (TS spec-mcp-endpoint.ts:145).
            Ok(crate::basic::sessions::chat_provider(db, &driver).unwrap_or("claude").to_owned())
        })
        .await?;
    }
    // TS creates each task chat through the provider registry, so any provider a chat runs on is accepted.
    if !matches!(provider.as_str(), "claude" | "codex" | "antigravity" | "cursor" | "mock") {
        return Err(api::bad(format!("Provider \"{provider}\" not found")));
    }
    let n = ready(&view)?;
    let (stop, rx) = watch::channel(false);
    {
        let mut runs = s.spec_schedulers.0.lock().unwrap();
        match runs.entry((name.clone(), slug.clone())) {
            std::collections::hash_map::Entry::Occupied(_) => {
                return Err(blocked("The tasks are already running."))
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(stop);
            }
        }
    }
    let started = format!("{:.3}", jiff::Timestamp::now());
    let mut ctl = Controller {
        server: s.clone(),
        name: name.clone(),
        slug: slug.clone(),
        provider,
        permission,
        checked: n as isize - 1,
        children: HashMap::new(),
    };
    for t in view["tasks"].as_array().into_iter().flatten() {
        if matches!(t["status"].as_str(), Some("red" | "running")) {
            if let (Some(id), Some(session)) = (t["id"].as_str(), t["run"]["sessionId"].as_str()) {
                ctl.children.insert(id.into(), (session.into(), None));
            }
        }
    }
    let view = tasks::update(s, name, slug, move |state| {
        state["run"] = json!({"active":true,"wave":n,"startedAt":started});
        true
    })
    .await?;
    tokio::spawn(ctl.drive(rx));
    Ok(json!({"message":format!("Running from wave {}.",n+1),"spec":view}))
}

impl Controller {
    async fn drive(mut self, mut stop: watch::Receiver<bool>) {
        let mut events = self.server.events.subscribe();
        loop {
            if *stop.borrow() {
                break;
            }
            match self.step().await {
                Ok(true) => {}
                Ok(false) => {
                    self.finish(false).await;
                    return;
                }
                Err(_) => break,
            }
            tokio::select! {
                _=stop.changed()=>{},
                _=tokio::time::sleep(Duration::from_secs(3))=>{},
                _=async{while let Ok(event)=events.recv().await{if serde_json::from_str::<Value>(&event).is_ok_and(|v|v["type"]=="spec:changed" && v["projectName"]==self.name && v["slug"]==self.slug){break;}}}=>{}
            }
        }
        self.finish(true).await;
    }
    async fn finish(&mut self, cancel: bool) {
        if cancel {
            for (id, (session, _)) in self.children.drain() {
                let _ = self.server.chats.cancel(&self.name, &session);
                let slug = self.slug.clone();
                let name = self.name.clone();
                let task_id=id.clone();
                let _=api::db(self.server.clone(),move|db|{
                    // In turn with a spec step that may be writing this binding (`lock_state`).
                    let _state=super::lock_state();
                    db.execute("DELETE FROM spec_session_bindings WHERE session_id=? AND project=? AND slug=? AND task_id=?",rusqlite::params![session,name,slug,task_id])?;
                    Ok(())
                }).await;
                let _ = tasks::update(
                    self.server.clone(),
                    self.name.clone(),
                    self.slug.clone(),
                    move |st| {
                        st["tasks"].as_object_mut().unwrap().remove(&id);
                        true
                    },
                )
                .await;
            }
        }
        let _ = tasks::update(
            self.server.clone(),
            self.name.clone(),
            self.slug.clone(),
            |st| {
                st["run"]["active"] = json!(false);
                st["run"]["stoppedAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
                true
            },
        )
        .await;
    }
    async fn step(&mut self) -> Result<bool, Failure> {
        let s = &self.server;
        let mut view = read::detail(s.clone(), self.name.clone(), self.slug.clone()).await?;
        if view["current"] != "execution" {
            return Err(blocked("Approval changed"));
        }
        let mut failed = Vec::new();
        self.children.retain(|id, (session, idle)| {
            let running = view["tasks"].as_array().unwrap().iter().any(|t| {
                t["id"] == id.as_str() && matches!(t["status"].as_str(), Some("running" | "red"))
            });
            if !running {
                return false;
            }
            if s.chats.phase(&self.name, session)["running"] == true {
                *idle = None;
            } else if idle.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(20) {
                failed.push(id.clone());
                return false;
            }
            true
        });
        for id in failed {
            view=tasks::update(s.clone(),self.name.clone(),self.slug.clone(),move|st|{st["tasks"][&id]["status"]=json!("failed");st["tasks"][&id]["error"]=json!("The task's chat stopped before finishing it. Open the chat to see why, then start the run again.");true}).await?;
        }
        let n = wave(&view);
        if view["checks"] == "thorough"
            && !view["testCommand"].is_null()
            && self.children.is_empty()
        {
            let ended = n.unwrap_or(view["waves"]["waves"].as_array().unwrap().len()) as isize - 1;
            if ended > self.checked {
                let result =
                    testing::suite(s.clone(), self.name.clone(), self.slug.clone()).await?;
                self.checked = ended;
                if result["ok"] != true {
                    let failing = result["spec"]["suite"]["newFailures"].clone();
                    tasks::update(s.clone(),self.name.clone(),self.slug.clone(),move|st|{st["run"]["suiteBlocked"]=json!({"wave":ended,"failing":failing,"at":format!("{:.3}",jiff::Timestamp::now())});true}).await?;
                    return Ok(false);
                }
            }
        }
        let Some(n) = n else { return Ok(false) };
        if view["run"]["wave"] != n {
            tasks::update(s.clone(), self.name.clone(), self.slug.clone(), move |st| {
                st["run"]["wave"] = json!(n);
                true
            })
            .await?;
        }
        for id in view["waves"]["waves"][n]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
        {
            if self.children.len() >= 3 {
                break;
            }
            let Some(task) = view["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == id && t["next"] == "start" && t["status"] != "failed")
            else {
                continue;
            };
            let (name, slug, id) = (self.name.clone(), self.slug.clone(), id.to_owned());
            let title = format!("Task {id} · {}", task["title"].as_str().unwrap());
            let provider = self.provider.clone();
            let mode = self.permission.clone();
            let parent=view["sessionId"].as_str().map(str::to_owned);
            let session = api::db(s.clone(), {
                let name = name.clone();
                move |db| {
                    let tx = db.transaction()?;
                    let (session, _) = crate::schedules::insert_provider_session(
                        &tx,
                        &name,
                        &title.chars().take(120).collect::<String>(),
                        &provider,
                    )?;
                    tx.execute("INSERT INTO session_titles(session_id,title) VALUES(?,?)",rusqlite::params![session,title.chars().take(120).collect::<String>()])?;
                    if let Some(parent)=parent {crate::collab::record_spawn(&tx,&session,&parent,&name)?;}
                    if !mode.is_empty() {
                        tx.execute(
                            "INSERT INTO chat_permission_modes VALUES(?,?)",
                            rusqlite::params![session, mode],
                        )?;
                    }
                    tx.commit()?;
                    Ok(session)
                }
            })
            .await?;
            let started = api::db(s.clone(), {
                let (s, session, id) = (s.clone(), session.clone(), id.clone());
                move |db| tasks::start_in_project(db, &s, &name, &slug, &id, &session)
            })
            .await;
            if started.is_err() {
                continue;
            }
            let steps = if view["checks"] == "thorough" && task["noTest"].is_null() {
                "write its failing tests, call task_red, then the code, then task_green"
            } else {
                "do the work, then call task_done with a one-line summary"
            };
            let msg=format!("Run task {id} of the spec \"{}\": {}.\n\nRead {}/ (requirements, design, tasks.md) first, then {steps}. Touch only this task's files: other tasks run beside you.",view["title"].as_str().unwrap(),task["title"].as_str().unwrap(),view["folder"].as_str().unwrap());
            self.children.insert(id.clone(), (session.clone(), None));
            crate::chat::socket::send_project_turn(s.clone(), self.name.clone(), session, msg)
                .await?;
        }
        Ok(!self.children.is_empty())
    }
}
