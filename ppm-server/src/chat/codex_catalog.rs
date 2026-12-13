use crate::{api, codex::Client, Server};
use axum::{
    extract::{Path, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use futures_util::future::{BoxFuture, FutureExt, Shared};
use std::{
    collections::HashSet,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub fn routes() -> Router<Server> {
    Router::new().route(
        "/api/project/{name}/chat/providers/codex/models",
        get(models),
    )
}
async fn models(State(s): State<Server>, Path(name): Path<String>) -> api::Reply {
    let s2 = s.clone();
    let home = s.home.clone();
    let path = api::db(s, move |db| api::chat_project_path(db, &home, &name)).await?;
    // A provider the server does not offer is not found, as for any other provider id.
    if !super::prepare::available().as_array().is_some_and(|rows| rows.iter().any(|r| r["id"] == "codex")) {
        return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, "Provider \"codex\" not found".into()));
    }
    Ok(api::ok(json!(model_rows(&s2, path.as_ref()).await)))
}
/// How long a model list read is kept (TS `MODELS_CACHE_TTL`).
const MODELS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// What one read of the model list came to (TS `loadModels`).
pub(crate) enum Loaded {
    /// The list as codex gave it. Kept for five minutes unless empty.
    Read(Vec<Value>),
    /// Nothing was read: no login to read it on, or the read failed. The last list kept stands.
    Kept,
}

/// TS `CodexProvider.modelsCache` + `modelsPending`: one list for the whole server, whatever the project or login, the
/// same 5 minutes, one read at a time.
#[derive(Clone, Default)]
pub(crate) struct ModelCache(Arc<Mutex<CacheState>>);
#[derive(Default)]
struct CacheState {
    models: Option<(Vec<Value>, Instant)>,
    pending: Option<Shared<BoxFuture<'static, Vec<Value>>>>,
}
impl ModelCache {
    /// TS `listModels`: a fresh list is answered as it is; a stale one is answered at once while a read runs behind it;
    /// with none, the caller waits for the read, which concurrent callers share.
    pub(crate) async fn list<F>(&self, load: impl FnOnce() -> F) -> Vec<Value>
    where
        F: std::future::Future<Output = Loaded> + Send + 'static,
    {
        let (kept, pending) = {
            let mut state = self.0.lock().unwrap();
            if let Some((models, expiry)) = &state.models {
                if Instant::now() < *expiry {
                    return models.clone();
                }
            }
            let pending = match &state.pending {
                Some(pending) => pending.clone(),
                None => {
                    let cache = self.clone();
                    let read = load();
                    let pending = async move {
                        let loaded = read.await;
                        let mut state = cache.0.lock().unwrap();
                        state.pending = None;
                        match loaded {
                            Loaded::Read(models) => {
                                if !models.is_empty() {
                                    state.models = Some((models.clone(), Instant::now() + MODELS_CACHE_TTL));
                                }
                                models
                            }
                            Loaded::Kept => state.models.as_ref().map(|(models, _)| models.clone()).unwrap_or_default(),
                        }
                    }
                    .boxed()
                    .shared();
                    state.pending = Some(pending.clone());
                    // The read finishes even when every caller was answered from the stale list.
                    tokio::spawn(pending.clone());
                    pending
                }
            };
            (state.models.as_ref().map(|(models, _)| models.clone()), pending)
        };
        match kept {
            Some(models) => models,
            None => pending.await,
        }
    }
    /// The list last read, fresh or stale; None before any read succeeded.
    pub(crate) fn cached(&self) -> Option<Vec<Value>> {
        self.0.lock().unwrap().models.as_ref().map(|(models, _)| models.clone())
    }
    #[cfg(test)]
    pub(crate) fn expire(&self) {
        if let Some((_, expiry)) = &mut self.0.lock().unwrap().models {
            *expiry = Instant::now();
        }
    }
    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.0.lock().unwrap().pending.is_some()
    }
}

/// The model list, read on the login a new chat would run on (TS `loadModels` → `codexLoginForListing`): the machine's
/// own `~/.codex` only when no Codex account is on, and nothing at all while a new chat would be refused, in which case
/// the last list kept is answered, as when the read fails.
pub(crate) async fn model_rows(s:&Server,path:&FsPath)->Vec<Value>{
    let (server,path)=(s.clone(),path.to_owned());
    s.codex_models.list(move || async move {
        use crate::accounts::CodexListingLogin;
        let home=match crate::accounts::codex_login_for_listing(&server).await{
            Ok(CodexListingLogin::Ambient)=>None,
            Ok(CodexListingLogin::Account(home))=>Some(PathBuf::from(home)),
            Ok(CodexListingLogin::None)|Err(_)=>return Loaded::Kept,
        };
        let cli = match crate::codex::managed::resolve(&server).await {Ok(cli)=>cli,Err(_)=>return Loaded::Kept};
        match read_models_with_cli(&path,home.as_deref(),Some(&cli)).await{Ok(models)=>Loaded::Read(models),Err(_)=>Loaded::Kept}
    }).await
}
/// The effort levels PPM's pickers offer, in their order. Codex may name more (`ultra` on the gpt-6 line); a level
/// PPM cannot send is left out rather than shown.
const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// One `model/list` entry as a picker row (TS `parseModelList`), plus the effort levels the model takes
/// (`supportedReasoningEfforts`), so a picker offers that model's levels only. None for a hidden or unnamed model.
fn model_row(item: &Value) -> Option<Value> {
    let id = item["id"].as_str().filter(|s| !s.is_empty())?;
    if item["hidden"] == true {
        return None;
    }
    let mut row = json!({"value": id, "label": item["displayName"].as_str().filter(|s| !s.is_empty()).unwrap_or(id)});
    if item["inputModalities"].is_array() { row["inputModalities"] = item["inputModalities"].clone(); }
    if item["isDefault"] == true {
        row["isDefault"] = json!(true);
    }
    if let Some(efforts) = item["supportedReasoningEfforts"].as_array() {
        // Each entry is `{reasoningEffort, description}`; a bare string is taken as well.
        let named: Vec<&str> = efforts.iter().filter_map(|e| e["reasoningEffort"].as_str().or(e.as_str())).collect();
        let levels: Vec<&str> = EFFORT_LEVELS.iter().copied().filter(|l| named.contains(l)).collect();
        if !levels.is_empty() {
            row["supportedEfforts"] = json!(levels);
        }
    }
    Some(row)
}

/// The level to send for a saved `effort` on `model` (empty: Codex's default model). It is the saved level when the
/// model takes it, or when PPM does not know the model's levels; otherwise the nearest level the model does take, the
/// lower one on a tie. A level saved before a model lost it (Max on gpt-5.5) therefore still loads and never errors.
pub(crate) fn fit_effort(rows: &[Value], model: &str, effort: &str) -> String {
    let row = rows.iter().find(|r| if model.is_empty() { r["isDefault"] == true } else { r["value"] == model });
    let Some(levels) = row.and_then(|r| r["supportedEfforts"].as_array()).filter(|l| !l.is_empty()) else {
        return effort.to_owned();
    };
    let levels: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
    let Some(want) = EFFORT_LEVELS.iter().position(|l| *l == effort) else {
        return effort.to_owned();
    };
    if levels.contains(&effort) {
        return effort.to_owned();
    }
    levels
        .iter()
        .filter_map(|l| EFFORT_LEVELS.iter().position(|x| x == l).map(|at| (at.abs_diff(want), at, *l)))
        .min_by_key(|(distance, at, _)| (*distance, *at))
        .map(|(_, _, l)| l.to_owned())
        .unwrap_or_else(|| effort.to_owned())
}

/// `fit_effort` against the model list already read, without reading it: a turn never waits on `model/list`.
pub(crate) fn fit_effort_cached(s: &Server, model: &str, effort: &str) -> String {
    match s.codex_models.cached() {
        Some(rows) => fit_effort(&rows, model, effort),
        None => effort.to_owned(),
    }
}

async fn read_models(path:&FsPath,home:Option<&FsPath>)->std::io::Result<Vec<Value>>{
    read_models_with_cli(path,home,None).await
}
async fn read_models_with_cli(path:&FsPath,home:Option<&FsPath>,cli:Option<&std::ffi::OsStr>)->std::io::Result<Vec<Value>>{
    let mut client=match cli {Some(cli)=>Client::open_with_cli(cli,path,home,None,None,None,None,None).await?,None=>Client::open_scoped(path,home,None,None,None,None,None).await?};
    let result=async {
        let mut out=vec![];let mut cursor=Value::Null;let mut seen=HashSet::new();
        loop{
            let page=client.request("model/list",json!({"cursor":cursor})).await?;
            out.extend(page["data"].as_array().into_iter().flatten().filter_map(model_row));
            let Some(next)=page["nextCursor"].as_str().filter(|v|!v.is_empty())else{break};
            if !seen.insert(next.to_owned()){break;}
            cursor=json!(next);
        }
        Ok::<_,std::io::Error>(out)
    }.await;
    client.close().await;
    result
}
pub async fn skills(cwd: &FsPath, s: &Server) -> Vec<Value> {
    let Ok(mut client) = Client::open(cwd).await else {
        return vec![];
    };
    let result = client.request("skills/list", json!({})).await;
    client.close().await;
    let mut seen = HashSet::new();
    let mut out = vec![];
    if let Ok(data) = result {
        for group in data["data"].as_array().into_iter().flatten() {
            for row in group["skills"].as_array().into_iter().flatten() {
                let Some(name) = row["name"].as_str().filter(|v| !v.is_empty()) else {
                    continue;
                };
                if row["enabled"] == false || !seen.insert(name) {
                    continue;
                }
                let interface = &row["interface"];
                let desc = interface["shortDescription"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .or(row["description"].as_str())
                    .unwrap_or("");
                let mut item = json!({"type":"skill","name":name,"description":desc,"scope":if row["scope"]=="system"{"bundled"}else{"user"},"invokeSigil":"$"});
                if let Some(display) = interface["displayName"].as_str().filter(|v| !v.is_empty()) {
                    item["displayName"] = json!(display);
                }
                if let Some(path) = interface["iconSmall"].as_str() {
                    if let Some(uri) = icon(path.as_ref(), s) {
                        item["iconDataUri"] = json!(uri);
                    }
                }
                out.push(item);
            }
        }
    }
    out
}
fn icon(path: &FsPath, s: &Server) -> Option<String> {
    use base64::Engine;
    use std::io::Read;
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        _ => return None,
    };
    let file = crate::platform::open_regular_nofollow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 32768 || s.protected.refuses(&meta).unwrap_or(true) {
        return None;
    }
    let mut bytes = vec![];
    file.take(32769).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 32768 {
        return None;
    }
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod model_row_tests {
    use super::*;

    /// Entries as codex-cli 0.163.0's `model/list` answers them (trimmed).
    #[test]
    fn a_model_row_carries_the_levels_the_model_takes_that_ppm_can_send() {
        let sol = json!({
            "id": "gpt-6.1-sol", "model": "gpt-6.1-sol", "displayName": "GPT-6.1-Sol", "isDefault": true, "hidden": false,
            "supportedReasoningEfforts": [
                {"reasoningEffort": "low"}, {"reasoningEffort": "medium"}, {"reasoningEffort": "high"},
                {"reasoningEffort": "xhigh"}, {"reasoningEffort": "max"}, {"reasoningEffort": "ultra"}
            ],
            "defaultReasoningEffort": "low"
        });
        assert_eq!(
            model_row(&sol),
            Some(json!({"value": "gpt-6.1-sol", "label": "GPT-6.1-Sol", "isDefault": true, "supportedEfforts": ["low", "medium", "high", "xhigh", "max"]}))
        );
        let older = json!({"id": "gpt-5.5", "displayName": "GPT-5.5", "supportedReasoningEfforts": [
            {"reasoningEffort": "xhigh"}, {"reasoningEffort": "low"}, {"reasoningEffort": "medium"}, {"reasoningEffort": "high"}
        ]});
        assert_eq!(model_row(&older).unwrap()["supportedEfforts"], json!(["low", "medium", "high", "xhigh"]), "no Max where the model has none");
        assert!(model_row(&json!({"id": "codex-auto-review", "hidden": true})).is_none());
        assert_eq!(model_row(&json!({"id": "plain"})), Some(json!({"value": "plain", "label": "plain"})), "no levels named, none claimed");
    }

    /// A saved level the model does not take still loads, as the nearest level it does take; nothing errors.
    #[test]
    fn a_saved_effort_the_model_lacks_falls_back_to_the_nearest_level_it_takes() {
        let rows = vec![
            json!({"value": "gpt-6.1-sol", "isDefault": true, "supportedEfforts": ["low", "medium", "high", "xhigh", "max"]}),
            json!({"value": "gpt-5.5", "supportedEfforts": ["low", "medium", "high", "xhigh"]}),
            json!({"value": "mini", "supportedEfforts": ["low", "high"]}),
            json!({"value": "plain"}),
        ];
        assert_eq!(fit_effort(&rows, "gpt-5.5", "max"), "xhigh", "Max saved for a model with no Max");
        assert_eq!(fit_effort(&rows, "gpt-5.5", "high"), "high");
        assert_eq!(fit_effort(&rows, "gpt-6.1-sol", "max"), "max");
        assert_eq!(fit_effort(&rows, "", "max"), "max", "empty model is Codex's default");
        assert_eq!(fit_effort(&rows, "mini", "medium"), "low", "a tie goes to the lower level");
        assert_eq!(fit_effort(&rows, "mini", "max"), "high");
        assert_eq!(fit_effort(&rows, "plain", "max"), "max", "levels unknown: sent as saved");
        assert_eq!(fit_effort(&rows, "gone", "max"), "max", "a model not in the list: sent as saved");
        assert_eq!(fit_effort(&[], "gpt-5.5", "max"), "max", "no list read yet");
        assert_eq!(fit_effort(&rows, "gpt-5.5", "odd"), "odd", "an unknown level is left to the caller's own check");
    }
}

#[cfg(test)]
mod model_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn rows(name: &str) -> Vec<Value> {
        vec![json!({"value": name, "label": name})]
    }
    /// A loader that counts the reads started and answers `loaded` once `gate` lets it.
    fn loader(
        reads: &Arc<AtomicUsize>,
        gate: &Arc<tokio::sync::Semaphore>,
        loaded: fn() -> Loaded,
    ) -> impl FnOnce() -> BoxFuture<'static, Loaded> {
        let (reads, gate) = (reads.clone(), gate.clone());
        move || {
            reads.fetch_add(1, Ordering::SeqCst);
            async move {
                gate.acquire().await.unwrap().forget();
                loaded()
            }
            .boxed()
        }
    }

    /// TS `listModels`: with no list, callers wait for one read they share; a list read is answered without reading
    /// again for five minutes; an empty list is never kept.
    #[tokio::test]
    async fn a_list_read_is_kept_five_minutes_and_shared_by_the_callers_waiting_for_it() {
        let cache = ModelCache::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(tokio::sync::Semaphore::new(100));
        let empty = cache.list(loader(&reads, &open, || Loaded::Read(vec![]))).await;
        assert_eq!(empty, Vec::<Value>::new());
        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Read(rows("a")))).await, rows("a"));
        assert_eq!(reads.load(Ordering::SeqCst), 2, "an empty list is not kept");

        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Read(rows("b")))).await, rows("a"));
        assert_eq!(reads.load(Ordering::SeqCst), 2, "a fresh list is answered without a read");

        let cache = ModelCache::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let shut = Arc::new(tokio::sync::Semaphore::new(0));
        let first = tokio::spawn({
            let (cache, load) = (cache.clone(), loader(&reads, &shut, || Loaded::Read(rows("a"))));
            async move { cache.list(load).await }
        });
        let second = tokio::spawn({
            let (cache, load) = (cache.clone(), loader(&reads, &shut, || Loaded::Read(rows("b"))));
            async move { cache.list(load).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        shut.add_permits(1);
        assert_eq!(first.await.unwrap(), rows("a"));
        assert_eq!(second.await.unwrap(), rows("a"), "the second caller shares the first read");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    /// TS `listModels` + `loadModels`: a stale list is answered at once while a read runs behind it; when that read has
    /// no login to run on or fails, the stale list stands (and is read again next time), and with no list kept the
    /// answer is empty.
    #[tokio::test]
    async fn a_stale_list_is_answered_while_a_read_runs_and_stands_when_none_can_run() {
        let cache = ModelCache::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(tokio::sync::Semaphore::new(100));
        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Kept)).await, Vec::<Value>::new(), "nothing kept yet");
        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Read(rows("a")))).await, rows("a"));

        cache.expire();
        let shut = Arc::new(tokio::sync::Semaphore::new(0));
        assert_eq!(cache.list(loader(&reads, &shut, || Loaded::Kept)).await, rows("a"), "stale, answered at once");
        assert_eq!(cache.list(loader(&reads, &shut, || Loaded::Read(rows("b")))).await, rows("a"));
        assert_eq!(reads.load(Ordering::SeqCst), 3, "one read behind the stale list, not one per caller");
        shut.add_permits(1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(cache.0.lock().unwrap().pending.is_none(), "the read behind the stale list finished");

        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Read(rows("b")))).await, rows("a"), "still stale");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(reads.load(Ordering::SeqCst), 4, "a list that could not be refreshed is read again");
        assert_eq!(cache.list(loader(&reads, &open, || Loaded::Read(rows("c")))).await, rows("b"), "the new read is kept");
        assert_eq!(reads.load(Ordering::SeqCst), 4);
    }
}
