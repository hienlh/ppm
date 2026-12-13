use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub(super) fn on_path(program: &str) -> Option<PathBuf> {
    crate::storage::platform_win::which_in_path(program, None)
}

pub(super) fn asset(d: &Value) -> &Value {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        s => s,
    };
    &d["install"]["assets"][format!("{os}-{arch}")]
}

pub(super) fn installable(d: &Value) -> bool {
    let tool = match d["installWith"].as_str() {
        Some("download") => match asset(d)["archive"].as_str() {
            Some("zip") => return on_path("unzip").is_some() || on_path("bsdtar").is_some(),
            Some(_) => "tar",
            None => return false,
        },
        Some(tool) => tool,
        None => return false,
    };
    on_path(tool).is_some()
}

pub(super) fn package_name(spec: &str) -> &str {
    let end = spec
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '@')
        .map_or(spec.len(), |(i, _)| i);
    &spec[..end]
}
pub(super) fn package_command(dir: &Path, package: &str, bin: &str) -> Option<Command> {
    let dir = dir.join("node_modules").join(package);
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    let entry = dir.join(meta["bin"].as_str().or_else(|| meta["bin"][bin].as_str())?);
    if !entry.is_file() {
        return None;
    }
    let mut cmd = Command::new(on_path("bun")?);
    cmd.arg(entry);
    Some(cmd)
}

pub(super) async fn resolve(
    d: &Value,
    dirs: &[&Path],
    home: &Path,
) -> Option<(Command, &'static str)> {
    let bin = d["command"].as_str()?;
    let root = home.join("lsp-servers");
    let result = async {
        for dir in dirs {
            let p = dir.join("node_modules/.bin").join(bin);
            if p.is_file() {
                return Some((Command::new(p), "project"));
            }
        }
        if d["installWith"] == "rustup" {
            if let Some(rustup) = on_path("rustup") {
                let mut query = Command::new(rustup);
                query.args(["which", bin]).kill_on_drop(true);
                if let Some(dir) = dirs.first() {
                    query.current_dir(dir);
                }
                if let Ok(Ok(out)) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), query.output()).await
                {
                    let path = std::str::from_utf8(&out.stdout).unwrap_or("").trim();
                    if out.status.success() && !path.is_empty() {
                        return Some((Command::new(path), "rustup"));
                    }
                }
            }
        }
        if let Some(p) = on_path(bin) {
            return Some((Command::new(p), "path"));
        }
        let native = match d["installWith"].as_str() {
            Some("gem") => Some(root.join("ruby/bin").join(bin)),
            Some("go") => Some(root.join("bin").join(bin)),
            Some("download") => asset(d)["binary"]
                .as_str()
                .map(|b| root.join(d["id"].as_str().unwrap()).join(b)),
            _ => None,
        };
        if let Some(path) = native.filter(|p| p.is_file()) {
            let mut cmd = Command::new(path);
            if d["installWith"] == "gem" {
                let mut paths = vec![root.join("ruby")];
                if let Some(prev) = std::env::var_os("GEM_PATH") {
                    paths.extend(std::env::split_paths(&prev));
                }
                cmd.env("GEM_PATH", std::env::join_paths(paths).ok()?);
            }
            return Some((cmd, "ppm"));
        }
        if let Some(spec) = d["install"]["packages"][0].as_str() {
            if let Some(cmd) = package_command(&root, package_name(spec), bin) {
                return Some((cmd, "ppm"));
            }
        }
        let pkg = d["bundledPackage"].as_str()?;
        Some((
            package_command(&std::env::current_dir().ok()?, pkg, bin)?,
            "bundled",
        ))
    }
    .await?;
    let (mut cmd, origin) = result;
    cmd.args(d["args"].as_array()?.iter().filter_map(Value::as_str));
    Some((cmd, origin))
}

use crate::{api, Server};
use axum::{
    extract::{Path as RoutePath, Query, State},
    routing::get,
    Router,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct Running(Arc<Mutex<BTreeMap<(String, PathBuf), usize>>>);
pub struct Lease {
    running: Running,
    key: (String, PathBuf),
}
impl Running {
    pub(crate) fn len(&self) -> usize {
        self.0.lock().map_or(0, |m| m.len())
    }

    pub fn acquire(&self, id: &str, root: &Path) -> Lease {
        let key = (id.to_owned(), root.to_owned());
        *self.0.lock().unwrap().entry(key.clone()).or_default() += 1;
        Lease {
            running: self.clone(),
            key,
        }
    }
    fn list(&self, project: Option<&Path>) -> Vec<Value> {
        self.0.lock().unwrap().iter().filter(|((_,root),_)|project.is_none_or(|p|root.starts_with(p)))
            .map(|((id,root),count)|json!({"key":format!("{id} {}",root.display()),"serverId":id,"rootPath":root,"state":"ready","subscribers":count})).collect()
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut entries = self.running.0.lock().unwrap();
        if let Some(count) = entries.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                entries.remove(&self.key);
            }
        }
    }
}

pub(crate) async fn availability(home: &Path, dir: Option<&Path>, language: Option<&str>) -> Vec<Value> {
    let mut rows = Vec::new();
    let dirs: Vec<_> = dir.into_iter().collect();
    for d in super::socket::REGISTRY.iter() {
        if language.is_some_and(|l| !d["languages"].as_array().unwrap().iter().any(|v| v == l)) {
            continue;
        }
        let origin = resolve(d, &dirs, home).await.map(|(_, origin)| origin);
        let removable = matches!(origin, Some("ppm" | "rustup"));
        let mut row = json!({"id":d["id"],"displayName":d["displayName"],"languages":d["languages"],"installed":origin.is_some(),"installHint":d["installHint"],"installable":installable(d),"removable":removable});
        if let Some(origin) = origin {
            row["origin"] = json!(origin);
        }
        if let Some(tool) = d["installWith"].as_str() {
            row["installWith"] = json!(tool);
        }
        if removable && d["installWith"] == "bun" {
            let others: Vec<_> = super::socket::REGISTRY
                .iter()
                .filter(|v| {
                    v["id"] != d["id"] && v["install"]["packages"][0] == d["install"]["packages"][0]
                })
                .map(|v| &v["displayName"])
                .collect();
            if !others.is_empty() {
                row["alsoRemoves"] = json!(others);
            }
        }
        rows.push(row);
    }
    rows
}
async fn global(State(s): State<Server>) -> api::Reply {
    Ok(api::ok(
        json!({"servers":availability(&s.home,None,None).await,"installDir":s.home.join("lsp-servers"),"running":s.languages.list(None)}),
    ))
}
async fn project(
    State(s): State<Server>,
    RoutePath(name): RoutePath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let root = PathBuf::from(api::db(s.clone(), move |db| api::project_path(db, &name)).await?);
    let lang = q
        .get("path")
        .and_then(|path| super::socket::language(Path::new(path)));
    Ok(api::ok(
        json!({"language":lang,"servers":availability(&s.home,Some(&root),lang).await,"running":s.languages.list(Some(&root))}),
    ))
}
pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/lsp/servers", get(global))
        .route("/api/project/{name}/lsp/status", get(project))
}

#[cfg(test)]
mod imported_install_tests {
    use super::*;

    /// An install imported from the TS app has every package and its `package.json` but no `node_modules/.bin`
    /// (the import used to drop symlinks). A global install is found through `package_command`, which reads the
    /// package's own `bin`, never through `.bin`, so those servers still start.
    #[test]
    fn a_server_in_an_imported_install_is_found_without_node_modules_bin() {
        if on_path("bun").is_none() {
            eprintln!("skipped: bun is not on PATH");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lsp-servers");
        let modules = root.join("node_modules");
        let packages = [
            ("typescript-language-server", r#"{"bin":{"typescript-language-server":"lib/cli.mjs"}}"#, "lib/cli.mjs"),
            ("pyright", r#"{"bin":{"pyright":"index.js","pyright-langserver":"langserver.index.js"}}"#, "langserver.index.js"),
            ("vscode-langservers-extracted", r#"{"bin":{"vscode-json-language-server":"bin/vscode-json-language-server"}}"#, "bin/vscode-json-language-server"),
            ("yaml-language-server", r#"{"bin":"bin/yaml-language-server"}"#, "bin/yaml-language-server"),
        ];
        for (name, manifest, entry) in packages {
            let dir = modules.join(name);
            std::fs::create_dir_all(dir.join(entry).parent().unwrap()).unwrap();
            std::fs::write(dir.join("package.json"), manifest).unwrap();
            std::fs::write(dir.join(entry), b"").unwrap();
        }
        assert!(!modules.join(".bin").exists());
        for (name, bin) in [
            ("typescript-language-server", "typescript-language-server"),
            ("pyright", "pyright-langserver"),
            ("vscode-langservers-extracted", "vscode-json-language-server"),
            ("yaml-language-server", "yaml-language-server"),
        ] {
            assert!(package_command(&root, name, bin).is_some(), "{bin} is found without .bin");
        }
        assert!(package_command(&root, "pyright", "no-such-bin").is_none());
    }
}
