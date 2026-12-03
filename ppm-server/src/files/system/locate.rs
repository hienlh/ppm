use super::*;
use futures_util::{stream, StreamExt};
use std::path::Path;
use std::time::Duration;

struct Scope {
    home: PathBuf,
    private: Vec<PathBuf>,
    stores: Vec<PathBuf>,
    projects: Vec<PathBuf>,
    guard: Arc<crate::protected::Protected>,
}
fn spellings(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut all = paths.clone();
    for p in paths {
        if let Ok(real) = std::fs::canonicalize(p) {
            all.push(real);
        }
    }
    all
}
impl Scope {
    fn new(s: Server, projects: Vec<PathBuf>) -> Result<Self, Failure> {
        let home = resolve("~")?;
        let private = spellings(vec![
            s.home.as_ref().clone(),
            home.join(".ppm"),
            home.join(".cloudflared"),
            home.join(".ppm-backups"),
            home.join(".ppm-rs-backups"),
        ]);
        let mut stores: Vec<_> = [
            ".ssh",
            ".gnupg",
            ".aws",
            ".azure",
            ".kube",
            ".docker/config.json",
            ".npmrc",
            ".pypirc",
            ".netrc",
            "_netrc",
            ".git-credentials",
            ".config/git/credentials",
            ".config/gcloud",
            ".config/gh",
            ".claude.json",
            ".claude/.credentials.json",
            ".codex/auth.json",
        ]
        .iter()
        .map(|n| home.join(n))
        .collect();
        #[cfg(target_os = "linux")]
        stores.extend(["/proc", "/sys", "/dev"].map(PathBuf::from));
        #[cfg(target_os = "macos")]
        stores.push(PathBuf::from("/dev"));
        for (var, children) in [
            (
                "CLAUDE_CONFIG_DIR",
                &[".credentials.json", ".claude.json"][..],
            ),
            ("CODEX_HOME", &["auth.json"]),
            ("XDG_CONFIG_HOME", &["gcloud", "gh", "git/credentials"]),
            ("GNUPGHOME", &[""]),
            ("APPDATA", &["gcloud", "GitHub CLI"]),
        ] {
            if let Some(path) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                stores.extend(children.iter().map(|c| PathBuf::from(&path).join(c)));
            }
        }
        Ok(Self {
            home,
            private,
            stores: spellings(stores),
            projects: spellings(projects),
            guard: s.protected,
        })
    }
    fn refusal(&self, target: &Path, original: &Path) -> Option<String> {
        let name = original.display();
        if target.starts_with("/net") || target.starts_with("/Network") {
            return Some(if target == original {
                format!("{name} is on a network mount; PPM does not open it from here.")
            } else {
                format!("{name} leads off this machine's drives through a link.")
            });
        }
        if self
            .private
            .iter()
            .any(|p| crate::storage::platform_win::path_starts_with(target, p))
        {
            return Some(format!(
                "PPM does not open {name}: it is in a folder PPM keeps private."
            ));
        }
        let holders: Vec<_> = self
            .projects
            .iter()
            .filter(|p| crate::storage::platform_win::path_starts_with(target, p))
            .collect();
        let state = crate::storage::platform_win::path_strip_prefix_components(target, &self.home)
            .and_then(|parts| parts.into_iter().next())
            .is_some_and(|n| crate::assistant::private_paths::is_home_state_entry(&n));
        if self
            .stores
            .iter()
            .any(|p| crate::storage::platform_win::path_starts_with(target, p))
            || state
                && !holders.is_empty()
                && holders
                    .iter()
                    .all(|p| crate::storage::platform_win::path_starts_with(&self.home, p))
        {
            return Some(format!("{name} is where logins or keys are kept; PPM does not open it from here. Open it yourself if you need it."));
        }
        None
    }
    fn locate(&self, input: &str, path: &Path) -> Value {
        let error = |message: String| json!({"input":input,"ok":false,"error":message});
        if let Some(msg) = self.refusal(path, path) {
            return error(msg);
        }
        let real = match std::fs::canonicalize(path) {
            Ok(p) => p,
            Err(_) => {
                let link = std::fs::read_link(path)
                    .ok()
                    .map(|p| path.parent().unwrap_or(path).join(p));
                for parent in link.as_deref().unwrap_or(path).ancestors() {
                    if let Ok(real) = std::fs::canonicalize(parent) {
                        if let Some(msg) = self.refusal(&real, path) {
                            return error(msg);
                        }
                        break;
                    }
                }
                return error(format!("There is nothing at {}.", path.display()));
            }
        };
        if let Some(msg) = self.refusal(&real, path) {
            return error(msg);
        }
        let Ok(m) = std::fs::metadata(&real) else {
            return error(format!("{} could not be read.", path.display()));
        };
        if self.guard.refuses(&m).unwrap_or(true) {
            return error(format!(
                "PPM does not open {}: it is in a folder PPM keeps private.",
                path.display()
            ));
        }
        if m.is_dir() {
            json!({"input":input,"ok":true,"kind":"folder","dir":path,"select":null})
        } else {
            json!({"input":input,"ok":true,"kind":"file","dir":path.parent(),"select":path})
        }
    }
}
pub(super) async fn run(
    State(s): State<Server>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let Json(v) =
        body.map_err(|_| bad("Body must be JSON: { paths: string[], project?: string }"))?;
    let invalid = || bad("`paths` must be an array of strings");
    let paths = v["paths"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|v| v.as_str().map(str::to_owned).ok_or_else(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.len() > 100 {
        return Err(bad("At most 100 paths per request"));
    }
    let store = s.clone();
    let (scope, base) = api::db(s, move |db| {
        let mut query = db.prepare("SELECT path FROM projects")?;
        let roots = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let base = v["project"]
            .as_str()
            .and_then(|p| api::project_path(db, p).ok());
        Ok((
            Arc::new(Scope::new(
                store,
                roots.into_iter().map(PathBuf::from).collect(),
            )?),
            base,
        ))
    })
    .await?;
    let results=stream::iter(paths).map(|input|{
        let scope=scope.clone();let base=base.clone();
        async move {
            let raw=input.trim();
            let error=|msg:String|json!({"input":input,"ok":false,"error":msg});
            if raw.is_empty(){return error("`path` is required: an absolute folder or file path (\"~\" for the home folder).".into());}
            if input.encode_utf16().count()>4096 || input.contains('\0'){return error("`path` is not a valid path.".into());}
            let path=if Path::new(raw).is_absolute() || raw.starts_with('~'){resolve(raw)}else if let Some(base)=base {resolve(&Path::new(&base).join(raw).to_string_lossy())} else{return error(format!("{raw} is relative; give an absolute path (\"~\" for the home folder)."));};
            let Ok(path)=path else{return error("`path` is not a valid path.".into());};
            let failed=format!("{} could not be read.",path.display());let name=input.clone();
            tokio::time::timeout(Duration::from_millis(1500),tokio::task::spawn_blocking(move||scope.locate(&name,&path))).await.ok().and_then(Result::ok).unwrap_or_else(||error(failed))
        }
    }).buffered(6).collect::<Vec<_>>().await;
    Ok(api::ok(json!({"results":results})))
}
