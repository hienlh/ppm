use super::{daily_guard, codex_reserve, store, usage_caps};
use crate::{api, chat::codex_usage, codex::Client, storage::platform_win, Server};
use axum::{
    body::Bytes,
    extract::{OriginalUri, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use url::Url;
#[derive(Clone, Default)]
pub(crate) struct StateStore {
    flows: Arc<Mutex<HashMap<String, Flow>>>,
    cursor: Arc<AtomicUsize>,
    refusals: Arc<Mutex<HashMap<String, Option<i64>>>>,
    /// TS's shared usage layer for Codex (`getOrFetchUsage`, `refreshUsage`): see `codex_usage_cache`.
    pub(crate) usage: Arc<super::codex_usage_cache::Cache>,
    /// Test seam: the usage an account reports, instead of asking a Codex app-server for it.
    #[cfg(test)]
    quotas: Arc<Mutex<HashMap<String, Value>>>,
    /// Test seam: accounts whose reads fail.
    #[cfg(test)]
    failing_reads: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Test seam: accounts whose next `get_or_fetch` skips the stored snapshot, because `set_quota` changed them.
    #[cfg(test)]
    changed_quotas: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Test seam: how many reads reached the source, how many at most ran at once, and how long each one takes.
    #[cfg(test)]
    reads: Arc<AtomicUsize>,
    #[cfg(test)]
    reads_in_flight: Arc<AtomicUsize>,
    #[cfg(test)]
    most_reads_at_once: Arc<AtomicUsize>,
    #[cfg(test)]
    read_delay_ms: Arc<AtomicUsize>,
    /// Test seam: the clock the daily guard reads, in ms.
    #[cfg(test)]
    clock_ms: Arc<Mutex<Option<i64>>>,
    /// Test seam: hours east of UTC the daily guard's calendar uses (UTC when unset), so no test depends on the zone of
    /// the machine it runs on.
    #[cfg(test)]
    zone_hours: Arc<Mutex<Option<i32>>>,
}
impl StateStore {
    #[cfg(test)]
    pub(crate) fn set_clock(&self, ms: i64) {
        *self.clock_ms.lock().unwrap() = Some(ms);
    }
    #[cfg(test)]
    pub(crate) fn set_zone_hours(&self, hours: i32) {
        *self.zone_hours.lock().unwrap() = Some(hours);
    }
    fn now_ms(&self) -> i64 {
        #[cfg(test)]
        if let Some(ms) = *self.clock_ms.lock().unwrap() {
            return ms;
        }
        chrono::Utc::now().timestamp_millis()
    }
    /// The calendar date `ms` falls on for the daily guard: the machine's own zone (ppm/232).
    pub(crate) fn local_date(&self, ms: i64) -> chrono::NaiveDate {
        #[cfg(test)]
        {
            let offset = chrono::FixedOffset::east_opt(self.zone_hours.lock().unwrap().unwrap_or(0) * 3600).unwrap();
            return chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().with_timezone(&offset).date_naive();
        }
        #[cfg(not(test))]
        daily_guard::host_date(ms)
    }
    /// Test seam: the account reports `quota` from now on, and the next read reaches it (memory and the stored
    /// snapshot are passed over once), as if Codex had been asked again.
    #[cfg(test)]
    pub(crate) fn set_quota(&self, id: &str, quota: Value) {
        self.set_quota_quietly(id, quota);
        self.failing_reads.lock().unwrap().remove(id);
        self.usage.forget(id);
        self.changed_quotas.lock().unwrap().insert(id.to_owned());
    }
    /// Test seam: the account reports `quota` from its next read on, which nothing forces.
    #[cfg(test)]
    pub(crate) fn set_quota_quietly(&self, id: &str, quota: Value) {
        self.quotas.lock().unwrap().insert(id.to_owned(), quota);
    }
    /// Test seam: every read of this account fails from now on.
    #[cfg(test)]
    pub(crate) fn fail_reads(&self, id: &str) {
        self.failing_reads.lock().unwrap().insert(id.to_owned());
    }
    #[cfg(test)]
    pub(crate) fn take_changed_quota(&self, id: &str) -> bool {
        self.changed_quotas.lock().unwrap().remove(id)
    }
    #[cfg(test)]
    pub(crate) fn usage_reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    pub(crate) fn most_reads_at_once(&self) -> usize {
        self.most_reads_at_once.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    pub(crate) fn set_read_delay(&self, ms: usize) {
        self.read_delay_ms.store(ms, Ordering::SeqCst);
    }
    pub(super) fn refusal(&self, id: &str) -> Option<Option<i64>> {
        let mut entries=self.refusals.lock().unwrap();
        let value=*entries.get(id)?;
        if value.is_some_and(|at| at<=chrono::Utc::now().timestamp()) {
            entries.remove(id);
            return None;
        }
        Some(value)
    }

    pub(crate) fn refuse(&self,id:&str,until:Option<i64>) {
        self.refusals.lock().unwrap().insert(id.to_owned(),until);
    }

    pub(crate) fn clear_refusal(&self,id:&str) {
        self.refusals.lock().unwrap().remove(id);
    }
}
struct Flow {
    finalizing: bool,
    browser: bool,
    status: Value,
    callback: Option<(Url, String)>,
    submitted: bool,
    cancel: tokio::sync::watch::Sender<bool>,
}
fn error(code: StatusCode, message: impl Into<String>) -> api::Failure {
    api::Failure(code, message.into())
}
fn bad(e: impl ToString) -> api::Failure {
    api::bad(e.to_string())
}
fn body(raw: &Bytes) -> Value {
    serde_json::from_slice(raw).unwrap_or(Value::Null)
}
fn browser(uri: &OriginalUri) -> bool {
    uri.0.path().contains("/browser-login")
}
fn response(v: Value, browser: bool) -> Response {
    let mut r = api::ok(v).into_response();
    if browser {
        r.headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    r
}
fn create_home(s: &Server, id: &str) -> Result<PathBuf, api::Failure> {
    if FsPath::new(id).file_name().and_then(|x| x.to_str()) != Some(id) {
        return Err(bad("Invalid account id"));
    }
    let path = s.home.join("codex-accounts").join(id);
    platform_win::create_private_dir_all(&path).map_err(bad)?;
    Ok(path)
}
pub(crate) async fn rpc(home: &FsPath) -> Result<Client, api::Failure> {
    Client::open_scoped(home, Some(home), None, None, None, None, None)
        .await
        .map_err(bad)
}
fn record(id: &str, home: &FsPath, label: &str, kind: &str, plan: &Value) -> Value {
    json!({"id":id,"label":label,"type":kind,"home":home,"planType":plan,"status":"active","dailyGuardEnabled":false,"addedAt":chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()})
}
pub(super) async fn add_key(
    State(s): State<Server>,
    raw: Bytes,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let input = body(&raw);
    let key = input["apiKey"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad("apiKey is required"))?;
    let id = uuid::Uuid::new_v4().to_string();
    let dir = create_home(&s, &id)?;
    let result = async {
        let mut c = rpc(&dir).await?;
        c.request("account/login/start", json!({"type":"apiKey","apiKey":key}))
            .await
            .map_err(bad)?;
        let read = c.request("account/read", json!({})).await.map_err(bad)?;
        c.close().await;
        if read["account"].is_null() {
            return Err(bad("apiKey login did not authenticate"));
        }
        let a = record(
            &id,
            &dir,
            input["label"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("API key"),
            "apiKey",
            &read["account"]["planType"],
        );
        let home = s.home.clone();
        let creds = json!({"type":"apiKey","apiKey":key});
        api::db(s, move |db| {
            store::save(db, &home, "codex", &a, &creds)?;
            Ok((StatusCode::CREATED, api::ok(a)))
        })
        .await
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}
/// Every field `PATCH /api/codex-accounts/:id` below reads, one branch each: keep it in step with the
/// handler. The Assistant's catalog must have a row for each (`every_accounts_patch_field_has_a_catalog_row`).
pub(crate) const PATCH_FIELDS: [&str; 5] = ["clearCreditHold", "codexReserve", "usageCaps", "status", "dailyGuardEnabled"];

pub(super) async fn patch(
    State(s): State<Server>,
    Path(id): Path<String>,
    raw: Bytes,
) -> api::Reply {
    let b = body(&raw);
    // A body naming none of the fields is refused up front, from the same list the Assistant's catalog is checked
    // against, with the reference's own wording (the branches below would answer the same).
    if PATCH_FIELDS.iter().all(|k| b.get(k).is_none()) {
        return Err(bad("status, dailyGuardEnabled or usageCaps is required"));
    }
    if b.get("clearCreditHold").is_some() {
        if b["clearCreditHold"] != true { return Err(bad("clearCreditHold must be true")); }
        let lookup=id.clone();
        let (account,card)=api::db(s.clone(), move |db| {
            let account=super::codex_credit_hold::clear(db,&lookup,chrono::Utc::now().timestamp())?;
            let card=match account["creditHold"]["incidentId"].as_str() {
                Some(id)=>crate::assistant::card_store::read(db,id)?, None=>None,
            };
            Ok((account,card))
        }).await?;
        s.account_codex.clear_refusal(&id);
        if let Some(card)=card {crate::assistant::card_store::announce(&s,&card,false,"resolved").await;}
        return Ok(api::ok(account));
    }
    if let Some(patch) = b.get("codexReserve").cloned() {
        return api::db(s, move |db| {
            let mut a = store::account(db, "codex", &id)?
                .ok_or_else(|| error(StatusCode::NOT_FOUND, "Account not found"))?;
            codex_reserve::apply_patch(&mut a, &patch).map_err(bad)?;
            store::update(db, "codex", &a)?;
            Ok(api::ok(a))
        })
        .await;
    }
    if let Some(patch) = b.get("usageCaps").cloned() {
        return api::db(s, move |db| {
            let mut a = store::account(db, "codex", &id)?
                .ok_or_else(|| error(StatusCode::NOT_FOUND, "Account not found"))?;
            usage_caps::apply_patch(&mut a, &patch, false).map_err(bad)?;
            store::update(db, "codex", &a)?;
            a["capState"] = usage_caps::state_for(db, "codex", &a, chrono::Utc::now().timestamp_millis());
            Ok(api::ok(a))
        })
        .await;
    }
    let (k, v) = if let Some(status) = b.get("status") {
        if !matches!(status.as_str(), Some("active" | "disabled")) {
            return Err(bad("status must be active or disabled"));
        }
        ("status", status.clone())
    } else if b["dailyGuardEnabled"].is_boolean() {
        ("dailyGuardEnabled", b["dailyGuardEnabled"].clone())
    } else {
        return Err(bad("status, dailyGuardEnabled or usageCaps is required"));
    };
    api::db(s, move |db| {
        let mut a = store::account(db, "codex", &id)?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "Account not found"))?;
        a[k] = v;
        store::update(db, "codex", &a)?;
        Ok(api::ok(a))
    })
    .await
}
pub(super) async fn delete(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        if let Some(a) = store::account(db, "codex", &id)? {
            let dir = home.join("codex-accounts").join(&id);
            let own_home = FsPath::new(&id).file_name().and_then(|v| v.to_str()) == Some(id.as_str())
                && a["home"].as_str() == dir.to_str();
            // The account, its chats' bindings and its stored readings go together or not at all (ppm/184); its sign-in
            // folder only once that has happened, or a failed delete would keep an account whose login is gone.
            let tx = db.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM managed_accounts WHERE provider='codex' AND id=?",
                [&id],
            )?;
            super::orphans::forget_account(&tx, "codex", &id)?;
            tx.commit()?;
            if own_home {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        Ok(api::ok(json!({"removed":true})))
    })
    .await
}
fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.into_owned())
}
fn browser_info(text: &str) -> Result<(Url, String), api::Failure> {
    let url = Url::parse(text).map_err(|_| bad("Codex returned an unsupported login URL."))?;
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("auth.openai.com" | "chatgpt.com"))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(bad("Codex returned an unsupported login URL."));
    }
    let reject = || bad("Codex returned an unsupported callback URL.");
    let u = Url::parse(&param(&url, "redirect_uri").ok_or_else(reject)?).map_err(|_| reject())?;
    if u.scheme() != "http"
        || u.host_str() != Some("localhost")
        || !matches!(u.port(), Some(1455 | 1457))
        || u.path() != "/auth/callback"
        || u.fragment().is_some()
        || u.query().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return Err(reject());
    }
    Ok((
        u,
        param(&url, "state")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("Codex returned a login URL without state."))?,
    ))
}
pub(super) async fn start(
    State(s): State<Server>,
    uri: OriginalUri,
    raw: Bytes,
) -> Result<Response, api::Failure> {
    let web = browser(&uri);
    let b = body(&raw);
    if web && b.get("label").is_some_and(|v| !v.is_string()) {
        return Err(bad("label must be a string"));
    }
    if b.get("accountId").is_some_and(|v| !v.is_string()) {
        return Err(bad("accountId must be a string"));
    }
    let target = if let Some(id) = b["accountId"].as_str().filter(|v| !v.is_empty()) {
        let id = id.to_owned();
        let a = api::db(s.clone(), move |db| store::account(db, "codex", &id))
            .await?
            .ok_or_else(|| bad("Account not found"))?;
        if a["type"] != "chatgpt" {
            return Err(bad(
                "Only a ChatGPT sign-in can be renewed; replace an API key by adding it again.",
            ));
        }
        Some(a)
    } else {
        None
    };
    let id = uuid::Uuid::new_v4().to_string();
    let (cancel, mut rx) = tokio::sync::watch::channel(false);
    {
        let mut flows = s.account_codex.flows.lock().unwrap();
        if web
            && flows
                .values()
                .any(|f| f.browser && f.status["state"] == "pending")
        {
            return Err(bad(
                "A browser login is already in progress. Finish or cancel it first.",
            ));
        }
        flows.insert(
            id.clone(),
            Flow {
                finalizing: false,
                browser: web,
                status: json!({"state":"pending"}),
                callback: None,
                submitted: false,
                cancel,
            },
        );
    }
    let account_id = target
        .as_ref()
        .and_then(|a| a["id"].as_str())
        .unwrap_or(&id)
        .to_owned();
    let setup=async{
        if web {drop(tokio::net::TcpListener::bind(("127.0.0.1",1455)).await.map_err(|_|bad("Codex login port 1455 is busy. Finish the other browser login or use device code."))?);}
        let dir=create_home(&s,&account_id)?;
        let mut client=rpc(&dir).await?;
        let answer=client.request("account/login/start",json!({"type":if web{"chatgpt"}else{"chatgptDeviceCode"}})).await.map_err(bad)?;
        if web{let info=browser_info(answer["authUrl"].as_str().unwrap_or_default())?;
            let mut flows=s.account_codex.flows.lock().unwrap();
            flows.get_mut(&id).ok_or_else(||bad("Login cancelled"))?.callback=Some(info);}
        Ok::<_,api::Failure>((dir,client,answer))
    }.await;
    let (dir, mut client, answer) = match setup {
        Ok(v) => v,
        Err(e) => {
            s.account_codex.flows.lock().unwrap().remove(&id);
            if target.is_none() {
                let _ = std::fs::remove_dir_all(s.home.join("codex-accounts").join(&account_id));
            }
            return Err(e);
        }
    };
    let result = if web {
        json!({"id":id,"authUrl":answer["authUrl"]})
    } else {
        json!({"id":id,"verificationUrl":answer["verificationUrl"],"userCode":answer["userCode"]})
    };
    tokio::spawn(async move {
        let exchange = async {
            loop {
                let frame = client
                    .read()
                    .await
                    .map_err(|_| bad("login process exited"))?;
                if frame["method"] != "account/login/completed" {
                    continue;
                }
                if frame["params"]["success"] != true {
                    return Err(bad(if web {
                        "ChatGPT sign-in failed. Start a new browser login and try again."
                    } else {
                        frame["params"]["error"]
                            .as_str()
                            .unwrap_or("login not completed")
                    }));
                }
                {
                    let mut flows=s.account_codex.flows.lock().unwrap();
                    let flow=flows.get_mut(&id).ok_or_else(||bad("Login cancelled"))?;
                    flow.finalizing=true;
                }
                let mut read = client
                    .request("account/read", json!({}))
                    .await
                    .map_err(bad)?;
                if read["account"].is_null() {
                    let _ = tokio::time::timeout(Duration::from_secs(5), client.read()).await;
                    read = client
                        .request("account/read", json!({}))
                        .await
                        .map_err(bad)?;
                }
                let info = &read["account"];
                if info.is_null() {
                    return Err(bad("login completed but account is empty"));
                }
                let label = b["label"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .or_else(|| target.as_ref().and_then(|a| a["label"].as_str()))
                    .or_else(|| info["email"].as_str())
                    .unwrap_or("ChatGPT")
                    .to_owned();
                let mut a = target.clone().unwrap_or_else(|| {
                    record(&account_id, &dir, &label, "chatgpt", &info["planType"])
                });
                a["label"] = json!(label);
                if !info["planType"].is_null() {
                    a["planType"] = info["planType"].clone()
                }
                let existing = target.is_some();
                let home = s.home.clone();
                return api::db(s.clone(), move |db| {
                    if existing {
                        if store::account(db, "codex", &account_id)?.is_none() {
                            return Err(bad(
                                "That account was removed while signing in. Add it again.",
                            ));
                        }
                        store::update(db, "codex", &a)?
                    } else {
                        store::save(db, &home, "codex", &a, &Value::Null)?
                    }
                    Ok(a)
                })
                .await;
            }
        };
        let done = tokio::select! {_ = rx.changed()=>Err(bad("Login cancelled")),r=tokio::time::timeout(Duration::from_secs(if web{600}else{200}),exchange)=>r.unwrap_or_else(|_|Err(bad("timed out")))};
        if let Ok(a)=&done {if let Some(id)=a["id"].as_str(){s.account_codex.clear_refusal(id);}}
        if done.is_err() && target.is_none() {
            let _ = std::fs::remove_dir_all(dir);
        }
        if let Some(f) = s.account_codex.flows.lock().unwrap().get_mut(&id) {
            f.status = match done {
                Ok(a) => json!({"state":"done","account":a}),
                Err(e) => json!({"state":"error","error":e.1}),
            };
        }
        client.close().await;
        tokio::time::sleep(Duration::from_secs(120)).await;
        s.account_codex.flows.lock().unwrap().remove(&id);
    });
    Ok(response(result, web))
}
pub(super) async fn status(
    State(s): State<Server>,
    Path(id): Path<String>,
    uri: OriginalUri,
) -> Response {
    let web = browser(&uri);
    let flows = s.account_codex.flows.lock().unwrap();
    let v=flows.get(&id).filter(|f|!web||f.browser).map(|f|f.status.clone()).unwrap_or_else(||json!({"state":"error","error":format!("no pending {} login for that id",if web{"browser"}else{"device"})}));
    response(v, web)
}
pub(super) async fn cancel(
    State(s): State<Server>,
    Path(id): Path<String>,
    uri: OriginalUri,
) -> Response {
    let web = browser(&uri);
    let mut flows = s.account_codex.flows.lock().unwrap();
    if flows
        .get(&id)
        .is_some_and(|f| (!web || f.browser) && !f.finalizing && f.status["state"] != "done")
    {
        if let Some(f) = flows.remove(&id) {
            let _ = f.cancel.send(true);
        }
    }
    response(json!({"cancelled":true}), web)
}
async fn local_get(url: &Url) -> Result<(u16, Option<String>), std::io::Error> {
    let port = url.port().unwrap();
    let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    let request = format!(
        "GET {}?{} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n",
        url.path(),
        url.query().unwrap_or("")
    );
    sock.write_all(request.as_bytes()).await?;
    use tokio::io::AsyncReadExt;
    let mut lines = BufReader::new(sock.take(32 * 1024)).lines();
    let code = lines
        .next_line()
        .await?
        .and_then(|l| l.split_whitespace().nth(1)?.parse::<u16>().ok())
        .unwrap_or(500);
    let mut location = None;
    while let Some(l) = lines.next_line().await? {
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("location") {
                location = Some(v.trim().to_owned())
            }
        }
    }
    Ok((code, location))
}
pub(super) async fn callback(
    State(s): State<Server>,
    Path(id): Path<String>,
    raw: Bytes,
) -> Result<Response, api::Failure> {
    let b = body(&raw);
    let input = b["callbackUrl"]
        .as_str()
        .ok_or_else(|| bad("callbackUrl is required"))?;
    let mut flows = s.account_codex.flows.lock().unwrap();
    let f = flows
        .get_mut(&id)
        .filter(|f| f.browser && f.callback.is_some())
        .ok_or_else(|| bad("No browser login found. Start a new login."))?;
    if f.status["state"] == "error" {
        return Err(bad(f.status["error"].as_str().unwrap_or("Login failed")));
    }
    if f.status["state"] == "done" {
        return Ok(response(json!({"submitted":true}), true));
    }
    let (ref expected, ref state) = *f.callback.as_ref().unwrap();
    let mut url = Url::parse(input.trim())
        .ok()
        .filter(|_| input.len() <= 16384)
        .ok_or_else(|| bad("Paste the full localhost callback URL."))?;
    if url.origin() != expected.origin()
        || url.path() != expected.path()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(bad("Use the localhost callback URL from this Codex login."));
    }
    let states: Vec<_> = url
        .query_pairs()
        .filter(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .collect();
    if states.len() != 1
        || (states[0] != *state
            && states[0] != format!("{state}.onboarding_entrypoint=life_sciences"))
    {
        return Err(bad(
            "This URL belongs to a different login. Use the latest sign-in link.",
        ));
    }
    let codes: Vec<_> = url
        .query_pairs()
        .filter(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .collect();
    if codes.len() != 1 || codes[0].is_empty() || param(&url, "error").is_some() {
        return Err(bad(
            "This URL has no authorization code. Complete ChatGPT sign-in first.",
        ));
    }
    url.set_query(None);
    url.query_pairs_mut()
        .append_pair("code", &codes[0])
        .append_pair("state", &states[0]);
    if !f.submitted {
        f.submitted = true;
        let flows = s.account_codex.flows.clone();
        tokio::spawn(async move {
            let sent = tokio::time::timeout(Duration::from_secs(30), async {
                let (code, location) = local_get(&url).await?;
                if (300..400).contains(&code) {
                    let next = location.and_then(|l| Url::parse(&l).ok()).filter(|u| {
                        u.origin() == url.origin()
                            && u.path() == "/success"
                            && u.username().is_empty()
                            && u.password().is_none()
                            && u.fragment().is_none()
                            && u.query_pairs().filter(|(k, _)| k == "id_token").count() == 1
                    });
                    return if let Some(u) = next {
                        local_get(&u).await.map(|v| v.0)
                    } else {
                        Ok(400)
                    };
                }
                Ok::<_, std::io::Error>(code)
            })
            .await;
            if let Some(f) = flows.lock().unwrap().get_mut(&id) {
                if f.status["state"] == "pending" {
                    match sent {
                        Ok(Err(_)) => f.submitted = false,
                        Ok(Ok(c)) if c >= 400 => {
                            f.status = json!({"state":"error","error":"Codex rejected the callback. Start a new browser login."})
                        }
                        Err(_) => {
                            f.status = json!({"state":"error","error":"Codex did not finish the callback within 30 seconds. Start a new browser login and try again."})
                        }
                        _ => {}
                    }
                }
            }
        });
    }
    Ok(response(json!({"submitted":true}), true))
}
pub(super) async fn quota(a: &Value) -> Result<Value, api::Failure> {
    let mut client = rpc(FsPath::new(
        a["home"]
            .as_str()
            .ok_or_else(|| bad("Account home missing"))?,
    ))
    .await?;
    let r = client
        .request("account/rateLimits/read", json!({}))
        .await
        .map_err(bad)?;
    client.close().await;
    let mut q = codex_usage::quota(&r);
    q["activeAccountId"] = a["id"].clone();
    q["activeAccountLabel"] = a["label"].clone();
    Ok(q)
}
/// TS `getCodexAccountUsage`: an account's usage through the shared layer (`getOrFetchUsage`), `{}` when nothing is
/// known and it cannot be read.
pub(crate) async fn usage_of(s: &Server, a: &Value) -> Value {
    let id = a["id"].as_str().unwrap_or_default();
    let usage = super::codex_usage_cache::get_or_fetch(s, id).await;
    // The reserve's waiver is fixed by the first reading inside the week's last two days, whoever asked for it, so a
    // week that nobody spent ordinary work in does not decide it late from a figure that others have since raised.
    let percent = codex_reserve::percent_of(a);
    let now = s.account_codex.now_ms();
    if percent > 0 && codex_reserve::latch_value(&usage, percent, now).is_some() {
        let (latch_id, latch_usage) = (id.to_owned(), usage.clone());
        let _ = api::db(s.clone(), move |db| Ok(codex_reserve::waived(db, &latch_id, &latch_usage, percent, now))).await;
    }
    usage
}
/// TS `CodexProvider.getUsage`: the usage a Codex chat shows. The chat's bound account (with no session, the account the
/// tab claimed), read through the shared layer under the account's own label; with no binding, the account that will
/// answer named without its quota being read (`peek`); `{}` while managed accounts exist or the binding names a
/// removed account; the `~/.codex` login only when no account is enabled.
pub(crate) async fn chat_usage(s: &Server, session: Option<&str>, picked: Option<&str>) -> Result<Value, api::Failure> {
    use rusqlite::OptionalExtension;
    let (session, picked) = (session.map(str::to_owned), picked.map(str::to_owned));
    let (claimed, bound, accounts, strategy) = api::db(s.clone(), move |db| {
        let claimed: Option<String> = match session {
            Some(session) => db
                .query_row(
                    "SELECT account FROM managed_session_accounts WHERE provider='codex' AND session=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
                    [&session],
                    |r| r.get(0),
                )
                .optional()?,
            None => picked,
        };
        let bound = match &claimed {
            Some(id) => store::account(db, "codex", id)?,
            None => None,
        };
        Ok((claimed, bound, store::all(db, "codex")?, super::stored_codex_strategy(db)?))
    })
    .await?;
    if let Some(a) = bound {
        let mut usage = usage_of(s, &a).await;
        if !usage.is_object() {
            usage = json!({});
        }
        usage["activeAccountId"] = a["id"].clone();
        usage["activeAccountLabel"] = a["label"].clone();
        return Ok(usage);
    }
    if claimed.is_none() {
        if let Some(a) = peek(s, &accounts, &strategy) {
            return Ok(json!({"activeAccountId":a["id"],"activeAccountLabel":a["label"]}));
        }
    }
    if claimed.is_some() || accounts.iter().any(|a| a["status"] != "disabled") {
        return Ok(json!({}));
    }
    Ok(super::codex_usage_cache::get_or_fetch(s, super::codex_usage_cache::AMBIENT).await)
}
/// TS `peekCodexAccount`: the account a new chat will run on when that is already certain without reading any quota —
/// the only servable one (enabled, not signed out; one parked at its limit only when all are), or the first under
/// fill-first.
fn peek<'a>(s: &Server, accounts: &'a [Value], strategy: &Value) -> Option<&'a Value> {
    let refusal = |a: &Value| s.account_codex.refusal(a["id"].as_str().unwrap_or(""));
    let servable: Vec<&Value> = accounts.iter().filter(|a| a["status"] != "disabled" && refusal(a) != Some(None)).collect();
    let left: Vec<&Value> = servable.iter().copied().filter(|a| refusal(a).is_none()).collect();
    let usable = if left.is_empty() { servable } else { left };
    match usable.len() {
        0 => None,
        1 => Some(usable[0]),
        _ => (strategy == "fill-first").then(|| usable[0]),
    }
}
/// Test seam for `codex_usage_cache`'s read of Codex: what `set_quota` seeded, counted, after the read delay.
#[cfg(test)]
pub(crate) async fn test_read(s: &Server, id: &str) -> Result<Value, String> {
    s.account_codex.reads.fetch_add(1, Ordering::SeqCst);
    let at_once = s.account_codex.reads_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    s.account_codex.most_reads_at_once.fetch_max(at_once, Ordering::SeqCst);
    let delay = s.account_codex.read_delay_ms.load(Ordering::SeqCst) as u64;
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    s.account_codex.reads_in_flight.fetch_sub(1, Ordering::SeqCst);
    if s.account_codex.failing_reads.lock().unwrap().contains(id) {
        return Err("codex refused the read".into());
    }
    s.account_codex.quotas.lock().unwrap().get(id).cloned().ok_or_else(|| format!("no test quota for {id:?}"))
}
/// Every account's usage at once (TS `Promise.all` over `getOrFetchUsage`), in `accounts`' order.
async fn usages_of(s: &Server, accounts: &[&Value]) -> Vec<Value> {
    futures_util::future::join_all(accounts.iter().map(|a| usage_of(s, a))).await
}
/// An account its daily guard or one of its usage caps holds back right now, with the refusal's words. `cap` is set
/// when a cap (not the guard) is why, with the label it is named by.
pub(crate) struct GuardBlock {
    pub id: String,
    pub message: String,
    pub cap: Option<(String, usage_caps::CapBlock)>,
    /// The account's reserve is why (ordinary work is kept off the share held for images, video and scripts).
    pub reserve: bool,
    /// The daily guard's reading, when the guard is why.
    pub guard: Option<daily_guard::DailyGuardState>,
}
/// TS `dailyGuardBlockedIds`, plus the accounts their own usage caps hold back: in order, the guard named first when
/// both apply. An account with neither a guard nor a cap is not read.
pub(crate) async fn guard_blocked(s: &Server, accounts: &[&Value], class: codex_reserve::WorkClass) -> Vec<GuardBlock> {
    let now = s.account_codex.now_ms();
    let reserve_applies = |a: &Value| class == codex_reserve::WorkClass::Ordinary && codex_reserve::percent_of(a) > 0;
    let watched: Vec<&Value> = accounts
        .iter()
        .copied()
        .filter(|a| a["dailyGuardEnabled"] != false || usage_caps::Caps::of(a).any() || reserve_applies(*a))
        .collect();
    let usages = usages_of(s, &watched).await;
    let caps = cap_blocks(s, &watched).await;
    let mut blocked = Vec::new();
    for ((a, usage), cap) in watched.iter().zip(usages).zip(caps) {
        let id = a["id"].as_str().unwrap_or_default().to_owned();
        if a["dailyGuardEnabled"] != false {
            if let Some(state) = daily_guard::verdict(&usage, now, &|ms| s.account_codex.local_date(ms)).filter(|st| st.blocked) {
                blocked.push(GuardBlock { id, message: daily_guard::message(&state), cap: None, reserve: false, guard: Some(state) });
                continue;
            }
        }
        // A usage cap is the more specific reason (it protects an account someone lent), so it is named first.
        if let Some(b) = cap {
            let label = usage_caps::label_of(a);
            let message = usage_caps::describe(&label, &b, chrono::Utc::now().timestamp_millis());
            blocked.push(GuardBlock { id, message, cap: Some((label, b)), reserve: false, guard: None });
            continue;
        }
        if reserve_applies(*a) {
            if let Some(message) = reserve_refusal(s, &id, a, &usage, class, now).await {
                blocked.push(GuardBlock { id, message, cap: None, reserve: true, guard: None });
            }
        }
    }
    blocked
}
/// The reserve's refusal for ordinary work on this account, if its weekly bucket is past the reserve line and the
/// waiver (decided once, in the week's last two days) does not lift it. Reading the latch is what keeps it.
async fn reserve_refusal(s: &Server, id: &str, record: &Value, usage: &Value, class: codex_reserve::WorkClass, now: i64) -> Option<String> {
    let percent = codex_reserve::percent_of(record);
    let (latch_id, latch_usage) = (id.to_owned(), usage.clone());
    let waived = api::db(s.clone(), move |db| Ok(codex_reserve::waived(db, &latch_id, &latch_usage, percent, now))).await.unwrap_or(false);
    codex_reserve::verdict(usage, percent, waived, class, now).filter(|st| st.blocked).map(|st| codex_reserve::message(&st, percent))
}
/// What each of `accounts`' usage caps holds back, from the stored readings (which `usage_of` keeps current). An
/// account held back only by a projection on an old reading is read again first, at most once a minute.
async fn cap_blocks(s: &Server, accounts: &[&Value]) -> Vec<Option<usage_caps::CapBlock>> {
    let records: Vec<Value> = accounts.iter().map(|a| (*a).clone()).collect();
    if !records.iter().any(|a| usage_caps::Caps::of(a).any()) {
        return vec![None; records.len()];
    }
    let read = |records: Vec<Value>| {
        api::db(s.clone(), move |db| {
            let db: &rusqlite::Connection = db;
            let now = chrono::Utc::now().timestamp_millis();
            Ok(records.iter().map(|a| usage_caps::block_for(db, "codex", a, now, false)).collect::<Vec<_>>())
        })
    };
    let first = read(records.clone()).await.unwrap_or_else(|_| vec![None; records.len()]);
    let due: Vec<String> = records
        .iter()
        .zip(&first)
        .filter(|(_, b)| b.as_ref().is_some_and(usage_caps::reread_wanted))
        .map(|(a, _)| a["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    if due.is_empty() {
        return first;
    }
    // Side by side; an account another turn is re-reading right now is waited for, not read twice.
    futures_util::future::join_all(due.iter().map(|id| {
        usage_caps::reread_once("codex", id, async move {
            super::codex_usage_cache::refresh(s, id).await;
        })
    }))
    .await;
    read(records.clone()).await.unwrap_or(first)
}
/// The once-a-day heads-up for a chat the user opened when its account is past the reserve line: `Some(text)` the
/// first time on a UTC day, `None` after that. The reserve never holds such a chat back; this only says so.
pub(crate) async fn reserve_notice(s: &Server, a: &Value, session: &str) -> Option<String> {
    let percent = codex_reserve::percent_of(a);
    if percent == 0 {
        return None;
    }
    let usage = usage_of(s, a).await;
    let now = s.account_codex.now_ms();
    let (id, session) = (a["id"].as_str().unwrap_or_default().to_owned(), session.to_owned());
    api::db(s.clone(), move |db| {
        let waived = codex_reserve::waived(db, &id, &usage, percent, now);
        let Some(state) = codex_reserve::verdict(&usage, percent, waived, codex_reserve::WorkClass::Ordinary, now).filter(|st| st.blocked) else {
            return Ok(None);
        };
        let today = chrono::DateTime::from_timestamp_millis(now).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
        let key = format!("codex_reserve_notice/{session}");
        if crate::basic::settings_store::get(db, &key)?.as_ref().and_then(Value::as_str) == Some(today.as_str()) {
            return Ok(None);
        }
        crate::basic::settings_store::put(db, &key, &json!(today))?;
        Ok(Some(codex_reserve::notice(&state, percent)))
    })
    .await
    .ok()
    .flatten()
}
/// TS `dailyGuardError`: the refusal of a turn on a live chat whose account is held: credits depleted, its daily guard
/// (by the machine's calendar, ppm/232) or, for ordinary work, its Codex reserve. `session` names the chat in the log
/// line a guard refusal leaves (ppm/232).
pub(crate) async fn guard_refusal(s: &Server, a: &Value, class: codex_reserve::WorkClass, session: &str) -> Option<String> {
    if super::codex_credit_hold::active(a,chrono::Utc::now().timestamp()) { return Some(super::codex_credit_hold::message(a)); }
    let reserve = class == codex_reserve::WorkClass::Ordinary && codex_reserve::percent_of(a) > 0;
    if a["dailyGuardEnabled"] == false && !reserve {
        return None;
    }
    let usage = usage_of(s, a).await;
    let now = s.account_codex.now_ms();
    if a["dailyGuardEnabled"] != false {
        if let Some(st) = daily_guard::verdict(&usage, now, &|ms| s.account_codex.local_date(ms)).filter(|st| st.blocked) {
            log_warn!("codex", "{}", daily_guard::refusal_log(session, a["id"].as_str().unwrap_or_default(), &st));
            return Some(daily_guard::message(&st));
        }
    }
    if reserve {
        return reserve_refusal(s, a["id"].as_str().unwrap_or_default(), a, &usage, class, now).await;
    }
    None
}
/// One WARN line per account that held a turn back, so a refusal that reaches only the chat's own error is in
/// `ppm.log` too (ppm/232). The account is its first eight id characters, never its label or e-mail.
pub(crate) fn log_blocks(session: &str, blocked: &[GuardBlock]) {
    let short = |s: &str| s.chars().take(8).collect::<String>();
    let chat = if session.is_empty() { "-".to_owned() } else { short(session) };
    for b in blocked {
        if let Some(state) = &b.guard {
            log_warn!("codex", "{}", daily_guard::refusal_log(session, &b.id, state));
        } else if let Some((_, cap)) = &b.cap {
            log_warn!(
                "codex",
                "session={} refused by usage cap: account={} window={:?} used={}% cap={}%",
                chat,
                short(&b.id),
                cap.window,
                cap.used.round(),
                cap.cap
            );
        } else if b.reserve {
            log_warn!("codex", "session={} refused by the Codex reserve: account={}", chat, short(&b.id));
        }
    }
}
/// TS `getAllCodexUsages`: every account's usage through the shared layer, side by side; an account nothing is known of
/// answers `{}`.
pub(super) async fn usage(State(s): State<Server>) -> api::Reply {
    let rows = api::db(s.clone(), |db| store::all(db, "codex")).await?;
    let usages = usages_of(&s, &rows.iter().collect::<Vec<_>>()).await;
    let mut out = json!({});
    let now = s.account_codex.now_ms();
    for (a, mut usage) in rows.iter().zip(usages) {
        // ppm/232: the guard's reading is the server's, by the server's calendar; a browser in another zone would
        // otherwise show another day. Only an account whose plan is paced carries it.
        if let Some(state) = daily_guard::verdict(&usage, now, &|ms| s.account_codex.local_date(ms)) {
            if usage.is_object() {
                usage["dailyGuard"] = daily_guard::usage_json(daily_guard::enabled("codex", a), &state);
            }
        }
        out[a["id"].as_str().unwrap_or_default()] = usage;
    }
    Ok(api::ok(out))
}
pub(super) async fn pick(State(s): State<Server>) -> api::Reply {
    Ok(api::ok(select(&s, None).await?))
}
/// The strategy's pick, consumed. `rotate_from` is the account that just refused a turn: it and
/// every account already signed out or at its limit are left out, with no fallback to them.
pub(crate) async fn select(s: &Server, rotate_from: Option<&str>) -> Result<Value, api::Failure> {
    select_excluding(s, rotate_from, &[]).await
}
/// `select` with `exclude` left out for good (TS `selectCodexAccount({ exclude })`): no fallback to them.
pub(crate) async fn select_excluding(s: &Server, rotate_from: Option<&str>, exclude: &[String]) -> Result<Value, api::Failure> {
    let (accounts, strategy) = api::db(s.clone(), |db| {
        Ok((
            store::all(db, "codex")?,
            Some(super::stored_codex_strategy(db)?),
        ))
    })
    .await?;
    let accounts: Vec<Value> = accounts.into_iter().filter(|a| !exclude.iter().any(|id| a["id"] == id.as_str())).collect();
    let mut candidates = Vec::new();
    let has_fresh=accounts.iter().any(|a|a["status"]=="active" && s.account_codex.refusal(a["id"].as_str().unwrap_or("")).is_none());
    let eligible: Vec<Value> = accounts
        .into_iter()
        .filter(|a| a["status"] == "active")
        .filter(|a| !super::codex_credit_hold::active(a, chrono::Utc::now().timestamp()))
        .filter(|a| {
            let id = a["id"].as_str().unwrap_or("");
            if rotate_from.is_some_and(|from| from == id || s.account_codex.refusal(id).is_some()) {
                return false;
            }
            match s.account_codex.refusal(id) {
                Some(None) => false,
                Some(Some(_)) => !has_fresh,
                None => true,
            }
        })
        .collect();
    let refs = eligible.iter().collect::<Vec<_>>();
    let usages = usages_of(s, &refs).await;
    // An account at its own usage cap is never handed out, not even when nothing else is left.
    let capped = cap_blocks(s, &refs).await;
    for ((a, q), cap) in eligible.into_iter().zip(usages).zip(capped) {
        if super::codex_credit_hold::reading_current(&a,&q,chrono::Utc::now().timestamp()) && super::codex_credit_hold::observe(s,a["id"].as_str().unwrap_or(""),"",&q).await? { continue; }
        if cap.is_some() {
            continue;
        }
        candidates.push((
            a,
            [q["fiveHour"].as_f64(),q["sevenDay"].as_f64()].into_iter().flatten().reduce(f64::max).unwrap_or(f64::INFINITY),
        ));
    }
    if candidates.iter().any(|(_, q)| !q.is_finite() || *q < 0.95) {
        candidates.retain(|(_, q)| !q.is_finite() || *q < 0.95);
    }
    if candidates.is_empty() {
        return Ok(Value::Null);
    }
    let i = match strategy.as_ref().and_then(Value::as_str) {
        Some("lowest-usage") => {
            candidates
                .iter()
                .enumerate()
                .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
                .unwrap()
                .0
        }
        Some("fill-first") => 0,
        _ if candidates.len() > 1 => {
            s.account_codex.cursor.fetch_add(1, Ordering::Relaxed) % candidates.len()
        }
        _ => 0,
    };
    let a = &candidates[i].0;
    Ok(json!({"id":a["id"],"label":a["label"]}))
}
/// One-shot Codex account selection matching TS `pickOneShotAccount("codex")`:
/// never advances the chat round-robin cursor and never hands back a parked/signed-out account.
pub(crate) async fn select_one_shot(s: &Server, exclude: &[String]) -> Result<Value, api::Failure> {
    let accounts = api::db(s.clone(), |db| store::all(db, "codex")).await?;
    let mut candidates = Vec::new();
    let eligible: Vec<Value> = accounts
        .into_iter()
        .filter(|a| a["status"] == "active")
        .filter(|a| !super::codex_credit_hold::active(a, chrono::Utc::now().timestamp()))
        .filter(|a| {
            let id = a["id"].as_str().unwrap_or("");
            s.account_codex.refusal(id).is_none() && !exclude.iter().any(|x| x == id)
        })
        .collect();
    let refs = eligible.iter().collect::<Vec<_>>();
    let usages = usages_of(s, &refs).await;
    let capped = cap_blocks(s, &refs).await;
    for ((a, q), cap) in eligible.into_iter().zip(usages).zip(capped) {
        if super::codex_credit_hold::reading_current(&a,&q,chrono::Utc::now().timestamp()) && super::codex_credit_hold::observe(s,a["id"].as_str().unwrap_or(""),"",&q).await? { continue; }
        if cap.is_some() {
            continue;
        }
        candidates.push((
            a,
            [q["fiveHour"].as_f64(), q["sevenDay"].as_f64()]
                .into_iter()
                .flatten()
                .reduce(f64::max)
                .unwrap_or(f64::INFINITY),
        ));
    }
    if candidates.iter().any(|(_, q)| !q.is_finite() || *q < 0.95) {
        candidates.retain(|(_, q)| !q.is_finite() || *q < 0.95);
    }
    let Some((a, _)) = candidates
        .into_iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
    else {
        return Ok(Value::Null);
    };
    Ok(json!({"id":a["id"],"label":a["label"]}))
}
pub(super) async fn reset(
    State(s): State<Server>,
    Path(id): Path<String>,
    raw: Bytes,
) -> api::Reply {
    let _claim=s.account_oauth.operation("codex-reset",&id).try_lock_owned().map_err(|_|error(StatusCode::CONFLICT,"A reset for this account is already in progress."))?;
    let a = api::db(s.clone(), move |db| store::account(db, "codex", &id))
        .await?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Account not found"))?;
    let label = a["label"].as_str().unwrap_or_default();
    let q = quota(&a).await?;
    if !["fiveHour", "sevenDay"]
        .iter()
        .any(|k| q[*k].as_f64().unwrap_or(0.) >= 1.)
    {
        return Err(error(StatusCode::CONFLICT,format!("{label} has not reached a limit yet, so a reset would waste the usage left and move the weekly reset date. It is kept for when you hit the limit.")));
    }
    if q["resetCredits"]["available"].as_i64().unwrap_or(0) == 0 {
        return Err(error(
            StatusCode::CONFLICT,
            format!("{label} has no free reset left."),
        ));
    }
    let input = body(&raw);
    let selected = input["creditId"].as_str().filter(|v| !v.is_empty());
    if selected.is_some_and(|id| {
        !q["resetCredits"]["credits"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c["id"] == id))
    }) {
        return Err(error(
            StatusCode::CONFLICT,
            format!("{label} no longer has that reset. The list has been refreshed."),
        ));
    }
    let mut params = json!({"idempotencyKey":uuid::Uuid::new_v4().to_string()});
    if let Some(id) = selected.or_else(|| q["resetCredits"]["nextCreditId"].as_str()) {
        params["creditId"] = json!(id)
    }
    let mut c = rpc(FsPath::new(a["home"].as_str().unwrap_or_default())).await?;
    let result = c
        .request("account/rateLimitResetCredit/consume", params)
        .await
        .map_err(bad)?;
    c.close().await;
    // The reset moved the account's usage: read it again through the shared layer (TS `refreshUsage`), so a pick does
    // not go on reading the spent figures.
    let usage = super::codex_usage_cache::refresh(&s, a["id"].as_str().unwrap_or_default()).await;
    Ok(api::ok(json!({"outcome":result["outcome"],"usage":usage})))
}

#[cfg(test)]
mod patch_field_tests {
    use super::*;

    /// A body naming none of `PATCH_FIELDS` is refused before anything is read, in the reference's words.
    #[tokio::test]
    async fn a_patch_naming_none_of_its_fields_is_refused_with_the_reference_wording() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        for body in ["{}", "{\"label\":\"x\"}", "not json"] {
            let err = patch(State(s.clone()), Path("nope".to_owned()), Bytes::from(body)).await.unwrap_err();
            assert_eq!(err.1, "status, dailyGuardEnabled or usageCaps is required", "{body}");
        }
    }
}