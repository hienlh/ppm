use super::{host::Host, ID};
use crate::{
    api,
    body::{AsEmpty, Body},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post, MethodRouter},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path as FsPath, PathBuf},
};

pub struct Entry {
    pub manifest: Value,
    pub folder: PathBuf,
    pub enabled: bool,
}
fn failure(e: impl ToString) -> api::Failure {
    api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn manifest(pkg: &Value) -> Option<Value> {
    let id = pkg["name"].as_str()?;
    let parts: Vec<_> = id.split('/').collect();
    if !(parts.len() == 1 || (parts.len() == 2 && parts[0].starts_with('@')))
        || parts.iter().any(|s| {
            let part = s.strip_prefix('@').unwrap_or(s);
            !part
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                || !part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
        })
    {
        return None;
    }
    let mut m = json!({"id":id,"version":pkg["version"].as_str()?,"main":pkg["main"].as_str()?,"displayName":pkg["ppm"]["displayName"].as_str().or(pkg["displayName"].as_str()).unwrap_or(id)});
    for k in [
        "description",
        "engines",
        "activationEvents",
        "contributes",
        "ppm",
        "permissions",
    ] {
        if let Some(v) = pkg.get(k) {
            m[k] = v.clone();
        }
    }
    if let Some(icon) = pkg["ppm"].get("icon") {
        m["icon"] = icon.clone();
    }
    Some(m)
}
/// The manifests of the extensions that ship inside the binary, for the CLI's alias discovery.
pub fn bundled_manifests() -> Vec<Value> {
    let pkg: Value =
        serde_json::from_str(include_str!("../../../packages/ext-git-graph/package.json")).unwrap();
    manifest(&pkg).into_iter().collect()
}
pub fn seed(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    let pkg: Value =
        serde_json::from_str(include_str!("../../../packages/ext-git-graph/package.json")).unwrap();
    db.execute("INSERT INTO extension_catalog(id,folder,manifest,enabled) VALUES(?1,'packages/ext-git-graph',?2,1) ON CONFLICT(id) DO UPDATE SET manifest=excluded.manifest WHERE extension_catalog.folder=excluded.folder",rusqlite::params![ID,manifest(&pkg).unwrap().to_string()])?;
    Ok(())
}
pub async fn entries(s: &Server) -> Result<Vec<Entry>, api::Failure> {
    api::db(s.clone(), |db| {
        let mut stmt =
            db.prepare("SELECT folder,manifest,enabled FROM extension_catalog ORDER BY rowid")?;
        let mut rows = stmt.query([])?;
        let mut all = Vec::new();
        while let Some(r) = rows.next()? {
            all.push(Entry {
                folder: PathBuf::from(r.get::<_, String>(0)?),
                manifest: serde_json::from_str(&r.get::<_, String>(1)?)?,
                enabled: r.get(2)?,
            });
        }
        Ok(all)
    })
    .await
}
pub async fn activate(s: &Server, h: &Host, e: &Entry) -> io::Result<()> {
    let folder = crate::app_files::extension_folder(&e.folder)?;
    let id = e.manifest["id"].as_str().unwrap();
    let port = s.loopback_port();
    let key=id.to_owned();
    let saved=api::db(s.clone(),move|db|Ok(super::worker_api::state(db,&key)?)).await.map_err(|e|io::Error::other(e.1))?;
    let data = data_dir(&s.home, id)?;
    tokio::fs::create_dir_all(&data).await?;
    let reply = h
        .call(
            "ext:activate",
            json!([
                id,
                folder.join(e.manifest["main"].as_str().unwrap()),
                folder,
                saved,
                format!("http://127.0.0.1:{port}"),
                s.token.get().as_str(),
                data
            ]),
        )
        .await?;
    if reply["ok"] != true {
        return Err(io::Error::other(
            reply["error"]
                .as_str()
                .unwrap_or("Activation failed")
                .to_owned(),
        ));
    }
    Ok(())
}
/// The folder an extension id becomes under `extension-data/` (`extensionDataDirName`, TS `extension-data-dir.ts`):
/// `@` and `/` become `__`, so `@ppm/ext-git-graph` is `__ppm__ext-git-graph`, one folder; an id that is not a folder
/// name is refused.
pub(crate) fn data_dir_name(id: &str) -> io::Result<String> {
    let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Extension id {why}: {id}")));
    if id.is_empty() {
        return refuse("is empty");
    }
    if id.contains("..") {
        return refuse("may not contain \"..\"");
    }
    let name = id.replace(['/', '@'], "__");
    if name == "." || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b)) {
        return refuse("is not a valid folder name");
    }
    Ok(name)
}

/// An extension's data folder (`context.globalStoragePath`): `<home>/extension-data/<data_dir_name>`, the folder PPM
/// 0.27 uses for the same extension, so both builds find its data in `~/.ppm` (ppm/100). Earlier ppm-rs versions used
/// the raw id (`extension-data/@ppm/ext-git-graph`); such a folder is moved to the new name once, and nothing holding
/// files is ever deleted: when both hold files the new one is used and the old one is left where it is.
pub(crate) fn data_dir(home: &FsPath, id: &str) -> io::Result<PathBuf> {
    let root = home.join("extension-data");
    let dir = root.join(data_dir_name(id)?);
    let old = root.join(id);
    if old != dir && old.is_dir() {
        let empty = |p: &FsPath| std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none());
        if empty(&old) {
            std::fs::remove_dir(&old)?;
        } else if !dir.exists() || empty(&dir) {
            if dir.exists() {
                std::fs::remove_dir(&dir)?;
            }
            std::fs::rename(&old, &dir)?;
        } else {
            log_warn!(
                "ExtService",
                "{id}: data in both {} and {}; using the latter, the former is left as it is",
                old.display(),
                dir.display()
            );
        }
        if let Some(scope) = old.parent().filter(|p| *p != root) {
            let _ = std::fs::remove_dir(scope); // only when empty
        }
    }
    Ok(dir)
}

fn info(e: &Entry, active: &Value) -> Value {
    let m = &e.manifest;
    json!({"id":m["id"],"version":m["version"],"displayName":m["displayName"],"description":m["description"].as_str().unwrap_or(""),"icon":m["icon"].as_str().unwrap_or(""),"enabled":e.enabled,"activated":active.as_array().is_some_and(|a|a.contains(&m["id"])),"manifest":m})
}
/// The ids a running host has activated. No host running means none: the reference reads its set of
/// activated ids and never starts a worker for a listing. A host that is running and cannot answer is
/// an error, not an empty set: a removal that took it for "nothing active" would leave the extension
/// running with its record gone.
async fn active_on(h: &Host) -> Result<Value, api::Failure> {
    h.call("ext:list-active", json!([])).await.map_err(failure)
}
async fn active(s: &Server) -> Result<Value, api::Failure> {
    match super::running(s).await {
        Some(h) => active_on(&h).await,
        None => Ok(json!([])),
    }
}
async fn list(State(s): State<Server>) -> api::Reply {
    let active = active(&s).await?;
    Ok(api::ok(json!(entries(&s)
        .await?
        .iter()
        .map(|e| {
            let mut v = info(e, &active);
            v["bundled"] = json!(v["id"] == ID);
            v
        })
        .collect::<Vec<_>>())))
}
async fn detail(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let e = entries(&s)
        .await?
        .into_iter()
        .find(|e| e.manifest["id"] == id)
        .ok_or(api::Failure(
            StatusCode::NOT_FOUND,
            "Extension not found".into(),
        ))?;
    Ok(api::ok(info(&e, &active(&s).await?)))
}
async fn toggle(
    State(s): State<Server>,
    Path(id): Path<String>,
    Body(body, _): Body<Value, AsEmpty>,
) -> api::Reply {
    let enabled = body["enabled"]
        .as_bool()
        .ok_or(api::bad("Missing 'enabled' field"))?;
    let _guard = s.extension_changes.lock().await;
    let e = entries(&s)
        .await?
        .into_iter()
        .find(|e| e.manifest["id"] == id)
        .ok_or_else(|| failure(format!("Extension {id} not found")))?;
    let h = super::ready(&s).await.map_err(failure)?;
    let key = id.clone();
    api::db(s.clone(), move |db| {
        db.execute(
            "UPDATE extension_catalog SET enabled=? WHERE id=?",
            rusqlite::params![enabled, key],
        )?;
        Ok(())
    })
    .await?;
    if enabled {
        activate(&s, &h, &e).await.map_err(failure)?;
    } else {
        h.call("ext:deactivate", json!([id]))
            .await
            .map_err(failure)?;
    }
    publish(&s, Some(&h)).await?;
    detail(State(s.clone()), Path(id)).await
}
async fn publish(s: &Server, h: Option<&Host>) -> Result<(), api::Failure> {
    let c = super::contributions(s).await?;
    if let Some(h) = h {
        let _ = h
            .events
            .send(json!({"type":"contributions:update","contributions":c}));
    }
    let _ = s
        .events
        .send(json!({"type":"extensions:changed"}).to_string());
    Ok(())
}
async fn register(s: &Server, folder: &FsPath) -> Result<Value, api::Failure> {
    let error = || failure(format!("No valid package.json at {}", folder.display()));
    let raw = tokio::fs::read(folder.join("package.json"))
        .await
        .map_err(|_| error())?;
    let m = serde_json::from_slice(&raw)
        .ok()
        .and_then(|v: Value| manifest(&v))
        .ok_or_else(error)?;
    let e = Entry {
        folder: folder.to_owned(),
        manifest: m.clone(),
        enabled: true,
    };
    let id = m["id"].as_str().unwrap().to_owned();
    let h = super::ready(s).await.map_err(failure)?;
    let path = folder.to_string_lossy().into_owned();
    let serialized = m.to_string();
    let enabled=api::db(s.clone(),move|db|Ok(db.query_row("INSERT INTO extension_catalog VALUES(?,?,?,1) ON CONFLICT(id) DO UPDATE SET folder=excluded.folder,manifest=excluded.manifest RETURNING enabled",rusqlite::params![id,path,serialized],|r|r.get::<_,bool>(0))?)).await?;
    if enabled {
        activate(s, &h, &e).await.map_err(failure)?;
    }
    publish(s, Some(&h)).await?;
    Ok(m)
}
async fn link(
    State(s): State<Server>,
    Body(body, _): Body<Value, AsEmpty>,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let path = body["path"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(api::bad("Missing 'path' field"))?;
    let _guard = s.extension_changes.lock().await;
    Ok((
        StatusCode::CREATED,
        api::ok(register(&s, &std::path::absolute(path).map_err(failure)?).await?),
    ))
}
async fn package_manager(root: &FsPath, verb: &str, name: &str) -> Result<(), api::Failure> {
    let mut cmd = tokio::process::Command::new(crate::install_parts::bun_program());
    cmd.args([verb, name, "--offline"])
        .current_dir(root)
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), cmd.output())
        .await
        .map_err(failure)?
        .map_err(failure)?;
    if !output.status.success() {
        return Err(failure(format!(
            "Install failed (exit {}): {}",
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(500)
                .collect::<String>()
        )));
    }
    Ok(())
}
async fn install(
    State(s): State<Server>,
    Body(body, _): Body<Value, AsEmpty>,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let name = body["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(api::bad("Missing 'name' field"))?;
    let valid_part = |v: &str| {
        v.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
    };
    let valid = match name.split_once('/') {
        Some((scope, pkg)) => scope.strip_prefix('@').is_some_and(valid_part) && valid_part(pkg),
        None => valid_part(name),
    };
    if !valid {
        return Err(failure(format!("Invalid package name: {name}")));
    }
    let _guard = s.extension_changes.lock().await;
    let root = s.home.join("extensions");
    tokio::fs::create_dir_all(&root).await.map_err(failure)?;
    let pkg = root.join("package.json");
    if !pkg.try_exists().map_err(failure)? {
        tokio::fs::write(
            &pkg,
            r#"{"name":"ppm-extensions","private":true,"dependencies":{}}"#,
        )
        .await
        .map_err(failure)?;
    }
    package_manager(&root, "add", name).await?;
    let folder = root.join("node_modules").join(name);
    let m = register(&s, &folder).await?;
    Ok((StatusCode::CREATED, api::ok(m)))
}
async fn remove(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    if id == ID {
        return Err(failure(format!(
            "Cannot remove bundled extension \"{id}\". Use 'ppm ext disable {id}' instead."
        )));
    }
    let _guard = s.extension_changes.lock().await;
    // Only an extension that is active is deactivated, and only on a host that is already running.
    let host = super::running(&s).await;
    if let Some(h) = &host {
        // The same host answers the question and takes the deactivation.
        if active_on(h).await?.as_array().is_some_and(|a| a.contains(&json!(id))) {
            h.call("ext:deactivate", json!([id])).await.map_err(failure)?;
        }
    }
    let root = s.home.join("extensions");
    if entries(&s)
        .await?
        .iter()
        .any(|e| e.manifest["id"] == id && e.folder == root.join("node_modules").join(&id))
    {
        package_manager(&root, "remove", &id).await?;
    }
    let key = id.clone();
    api::db(s.clone(), move |db| {
        let tx=db.transaction()?;
        tx.execute("UPDATE extension_sessions SET closed=1 WHERE bindable AND owner=?",[&key])?;
        tx.execute("DELETE FROM extension_catalog WHERE id=?", [key])?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    publish(&s, host.as_ref()).await?;
    Ok(api::ok(json!({"removed":id})))
}
/// `PATCH /api/extensions/:id` for an id that is also a route of its own: the reference's router
/// takes `install` or `commands/execute` as an extension id.
fn patch_as(id: &'static str) -> MethodRouter<Server> {
    patch(move |s: State<Server>, body: Body<Value, AsEmpty>| toggle(s, Path(id.to_owned()), body))
}
pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/extensions", get(list))
        .route(
            "/api/extensions/commands/execute",
            post(super::command::execute).merge(patch_as("commands/execute")),
        )
        .route("/api/extensions/dev-link", post(link).merge(patch_as("dev-link")))
        .route("/api/extensions/install", post(install).merge(patch_as("install")))
        .route("/api/extensions/contributions", patch_as("contributions"))
        .route(
            "/api/extensions/{*id}",
            get(detail).patch(toggle).delete(remove),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn an_extensions_data_folder_has_ppm_0_27s_name() {
        assert_eq!(data_dir_name("@ppm/ext-git-graph").unwrap(), "__ppm__ext-git-graph");
        assert_eq!(data_dir_name("my-ext").unwrap(), "my-ext");
        assert_eq!(data_dir_name("a.b_c~d").unwrap(), "a.b_c~d");
        for bad in ["", ".", "..", "@a/../b", "a\\b", "c:x", "a b"] {
            assert!(data_dir_name(bad).is_err(), "{bad:?}");
        }
    }

    /// A folder an earlier ppm-rs made under the raw id moves to the new name once; nothing holding files is deleted.
    #[test]
    fn an_earlier_ppm_rs_data_folder_moves_to_the_new_name_once() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let root = home.join("extension-data");
        let id = "@ppm/ext-git-graph";
        let (old, new) = (root.join("@ppm/ext-git-graph"), root.join("__ppm__ext-git-graph"));

        // Old with files, new absent or empty (an import made it): moved, and the empty scope folder goes.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("state.json"), "rs").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        assert_eq!(data_dir(home, id).unwrap(), new);
        assert_eq!(std::fs::read_to_string(new.join("state.json")).unwrap(), "rs");
        assert!(!root.join("@ppm").exists());
        assert_eq!(data_dir(home, id).unwrap(), new, "and again, with nothing left to move");

        // Both hold files: the new name is used, the old folder is left alone.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("state.json"), "older").unwrap();
        assert_eq!(data_dir(home, id).unwrap(), new);
        assert_eq!(std::fs::read_to_string(old.join("state.json")).unwrap(), "older");
        assert_eq!(std::fs::read_to_string(new.join("state.json")).unwrap(), "rs");

        // An empty old folder is just removed.
        std::fs::remove_file(old.join("state.json")).unwrap();
        assert_eq!(data_dir(home, id).unwrap(), new);
        assert!(!old.exists() && !root.join("@ppm").exists());

        // An unscoped id already has the same name in both builds.
        assert_eq!(data_dir(home, "my-ext").unwrap(), root.join("my-ext"));
    }

    /// A server whose extension slot holds a host answering as `reply` says; returns the methods it was asked.
    async fn with_host(
        reply: impl Fn(&str) -> io::Result<Value> + Send + 'static,
    ) -> (tempfile::TempDir, Server, Arc<Mutex<Vec<String>>>) {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let host = Host::answering(move |method| {
            log.lock().unwrap().push(method.to_owned());
            reply(method)
        });
        *server.extensions.lock().await = Some(host);
        (dir, server, asked)
    }

    fn asked(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn removing_deactivates_an_active_extension_on_the_running_host() {
        let (_dir, s, log) = with_host(|m| Ok(if m == "ext:list-active" { json!(["sample"]) } else { json!({"ok":true}) })).await;
        let reply = remove(State(s), Path("sample".into())).await.unwrap();
        assert_eq!(reply.0["ok"], true);
        assert_eq!(asked(&log), ["ext:list-active", "ext:deactivate"]);
    }

    #[tokio::test]
    async fn removing_leaves_an_inactive_extension_alone() {
        let (_dir, s, log) = with_host(|_| Ok(json!(["another"]))).await;
        let reply = remove(State(s), Path("sample".into())).await.unwrap();
        assert_eq!(reply.0["ok"], true);
        assert_eq!(asked(&log), ["ext:list-active"], "nothing to deactivate");
    }

    #[tokio::test]
    async fn a_running_host_that_cannot_answer_is_an_error_not_an_empty_set() {
        let (_dir, s, log) = with_host(|_| Err(io::Error::other("host is wedged"))).await;
        let refused = remove(State(s.clone()), Path("sample".into())).await.unwrap_err();
        assert_eq!((refused.0, refused.1.as_str()), (StatusCode::INTERNAL_SERVER_ERROR, "host is wedged"));
        assert_eq!(asked(&log), ["ext:list-active"], "no deactivation was attempted on a guess");
        // A listing says so too, rather than reporting every extension as inactive.
        assert!(list(State(s)).await.is_err());
    }

    #[tokio::test]
    async fn with_no_host_running_the_set_is_empty_and_none_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        assert_eq!(active(&s).await.unwrap(), json!([]));
        let reply = remove(State(s.clone()), Path("sample".into())).await.unwrap();
        assert_eq!(reply.0["ok"], true);
        assert!(s.extensions.lock().await.is_none(), "removing must not start a host");
    }
}
