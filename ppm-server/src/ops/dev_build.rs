//! The dev channel (TS 9bf9e26b5…43ee09b2b, `src/services/dev-build/`): `ppm upgrade --from-local <checkout>` builds
//! PPM from a local ppm-rs checkout and installs it over this machine's npm or bun global install, in the very folder
//! a release upgrade replaces, then lets the supervisor restart into it as after any upgrade; `ppm upgrade --rollback
//! [version]` puts a published version back. The database is never touched here: the restarted server migrates it
//! itself, after its usual pre-migration snapshot, and nothing ever lowers its schema.
//!
//! Where TS differs (docs/ts-sync.md, row K):
//! - TS packs the checkout into a tarball and `bun install -g`s it. A Rust release is a platform package laid out by
//!   `scripts/npm-packages.ts`, so the build lays one out and swaps its `ppm`, `ppm-walk`, `web/` and `app/` into the
//!   running binary's package folder (`swap_binary_and_web`, the release updater's own swap), then writes the marker.
//!   The main package (and the Agent SDK it carries) stays the release's.
//! - Both npm and bun global installs are served (TS: bun only), read from where the running binary sits
//!   (`npm_install_for`). A release folder under `~/.local/share/ppm-rs-release/` is always refused, after following
//!   every symlink (`current`), because its own deploy (`switch-release.sh`, rs-launch) manages it.
//! - The marker is written into the installed package only, never into the checkout, so an interrupted build cannot
//!   leave one behind to ship in a release.
//!
//! Every step runs through a `Runner`, so the sequencing is unit-tested with a fake one: no test builds, and none runs
//! a real `npm`/`bun install -g`.

use super::upgrade::{
    installed_platform_version, npm_install_for, remove_path_any_checked, swap_binary_and_web, NpmInstall, NPM_PACKAGE,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The marker a dev build carries in its platform package, beside the binary; a release never has it.
pub const DEV_BUILD_FILE: &str = "dev-build.json";
/// What `--rollback` returns to, in the PPM data folder.
pub const DEV_CHANNEL_STATE_FILE: &str = "dev-channel.json";
/// Where builds are laid out, in the PPM data folder.
pub const DEV_BUILDS_DIR: &str = "dev-builds";
const LOCK_FILE: &str = ".lock";
const BUILD_PREFIX: &str = "ppm-dev-";
const KEEP_BUILDS: usize = 2;
/// The folder the live ppm-rs deploy keeps its releases in, under the user's home.
const RELEASE_ROOT: &str = ".local/share/ppm-rs-release";
const SDK_PACKAGE: &str = "@anthropic-ai/claude-agent-sdk";

/// A dev build, as its marker records it (TS `DevBuild`, same JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevBuild {
    /// Full commit hash the build was made from.
    pub commit: String,
    /// Branch checked out when it was built (`HEAD` for a detached checkout).
    pub branch: String,
    /// ISO time of the build.
    pub built_at: String,
    /// The checkout's version (`ppm-server/Cargo.toml`): the release this build sits on top of.
    pub base_version: String,
    /// The database schema the build migrates to (`storage::SCHEMA_VERSION` in the checkout).
    pub schema_version: Option<i64>,
}

/// A stored marker read back, or none when it is not one (TS `parseDevBuild`).
pub fn parse_dev_build(v: &Value) -> Option<DevBuild> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let commit = s("commit")?;
    if !(7..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let built_at = s("builtAt")?;
    chrono::DateTime::parse_from_rfc3339(&built_at).ok()?;
    Some(DevBuild {
        commit,
        branch: s("branch")?,
        built_at,
        base_version: s("baseVersion")?,
        schema_version: v.get("schemaVersion").and_then(Value::as_i64),
    })
}

/// The short form shown in the UI and the CLI.
pub fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(9)]
}

/// The marker in the package folder `pkg_dir`, read from disk now; none for a release.
pub fn read_dev_build_marker(pkg_dir: &Path) -> Option<DevBuild> {
    let raw = fs::read(pkg_dir.join(DEV_BUILD_FILE)).ok()?;
    parse_dev_build(&serde_json::from_slice(&raw).ok()?)
}

/// What `--rollback` returns to (TS `DevChannelState`, same JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevChannelState {
    /// The published version to reinstall.
    pub rollback_version: String,
    /// The schema that release knows, to tell whether a dev build migrated past it.
    pub rollback_schema_version: Option<i64>,
    /// When the first dev build replaced it.
    pub since: String,
    /// The highest schema any dev build since then migrated the database to.
    pub max_dev_schema_version: Option<i64>,
}

/// A published version npm can install: `1.2.3` or `1.2.3-beta.4`. Nothing that could name a path or a tag.
pub fn is_installable_version(v: &str) -> bool {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
}

pub fn read_dev_channel_state(home: &Path) -> Option<DevChannelState> {
    let raw: Value = serde_json::from_slice(&fs::read(home.join(DEV_CHANNEL_STATE_FILE)).ok()?).ok()?;
    let version = raw.get("rollbackVersion")?.as_str().filter(|v| is_installable_version(v))?;
    Some(DevChannelState {
        rollback_version: version.to_owned(),
        rollback_schema_version: raw.get("rollbackSchemaVersion").and_then(Value::as_i64),
        since: raw.get("since").and_then(Value::as_str).unwrap_or_default().to_owned(),
        max_dev_schema_version: raw.get("maxDevSchemaVersion").and_then(Value::as_i64),
    })
}

/// Written to a temporary file, synced, renamed over the old one and the folder synced: the record must be on disk
/// before anything is swapped, or a crash mid-swap leaves nothing to roll back to.
pub fn write_dev_channel_state(home: &Path, state: &DevChannelState) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    write_synced(&home.join(DEV_CHANNEL_STATE_FILE), &[body.as_slice(), b"\n"].concat())
        .map_err(|e| format!("could not record the release to roll back to: {e}"))
}

pub fn clear_dev_channel_state(home: &Path) -> Result<(), String> {
    match fs::remove_file(home.join(DEV_CHANNEL_STATE_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("could not remove {DEV_CHANNEL_STATE_FILE}: {e}")),
        _ => {
            sync_dir(home);
            Ok(())
        }
    }
}

fn write_synced(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("file"), std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(body)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    sync_dir(dir);
    Ok(())
}

fn sync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// What the running install is, for `next_dev_channel_state`.
pub struct RunningInstall {
    pub version: String,
    pub is_dev_build: bool,
    pub schema_version: Option<i64>,
}

/// The record to keep before installing a dev build (TS `nextDevChannelState`): a release installed now is what to
/// come back to; a dev build installed now keeps the release recorded when the first one went in, and one with no
/// record has nothing to come back to by itself (`--rollback <version>` still works).
pub fn next_dev_channel_state(
    existing: Option<DevChannelState>,
    running: &RunningInstall,
    now: &str,
) -> Option<DevChannelState> {
    if running.is_dev_build || !is_installable_version(&running.version) {
        return existing;
    }
    Some(DevChannelState {
        rollback_version: running.version.clone(),
        rollback_schema_version: running.schema_version,
        since: now.to_owned(),
        max_dev_schema_version: None,
    })
}

/// One command, run with no shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Stream it to this terminal (the long build steps) instead of capturing it.
    pub show_output: bool,
}

impl Cmd {
    fn new(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Cmd { program: program.into(), args: args.iter().map(|a| (*a).to_owned()).collect(), env: Vec::new(), cwd: None, show_output: false }
    }
    fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }
    fn cwd(mut self, dir: &Path) -> Self {
        self.cwd = Some(dir.to_path_buf());
        self
    }
    fn shown(mut self) -> Self {
        self.show_output = true;
        self
    }
}

pub struct RunOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait Runner {
    fn run(&mut self, cmd: &Cmd) -> RunOutput;
}

/// The real runner. A program that cannot be started is exit 127 with the reason on stderr.
pub struct SpawnRunner;

impl Runner for SpawnRunner {
    fn run(&mut self, cmd: &Cmd) -> RunOutput {
        use std::process::{Command, Stdio};
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args).envs(cmd.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null());
        if let Some(dir) = &cmd.cwd {
            c.current_dir(dir);
        }
        let out = if cmd.show_output {
            c.stdout(Stdio::inherit()).stderr(Stdio::inherit()).status().map(|s| (s, Vec::new(), Vec::new()))
        } else {
            c.output().map(|o| (o.status, o.stdout, o.stderr))
        };
        match out {
            Ok((status, stdout, stderr)) => RunOutput {
                code: status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            },
            Err(e) => RunOutput { code: 127, stdout: String::new(), stderr: format!("{}: {e}", cmd.program.display()) },
        }
    }
}

/// Everything the dev channel reads from the machine, so tests can give their own.
pub struct DevEnv<'a> {
    /// The PPM data folder (`dev-channel.json`, `dev-builds/`).
    pub home: PathBuf,
    /// The running binary: the install acted on is the one it belongs to.
    pub exe: PathBuf,
    /// Release-folder roots to refuse (`~/.local/share/ppm-rs-release`, and under `$XDG_DATA_HOME`).
    pub release_roots: Vec<PathBuf>,
    /// npm's name for this machine (`npm_platform`).
    pub platform: &'static str,
    /// The schema the running binary knows (`storage::SCHEMA_VERSION`): the release's, when a release is running.
    pub running_schema: i64,
    /// `CARGO_TARGET_DIR`, when set.
    pub cargo_target_dir: Option<PathBuf>,
    pub run: &'a mut dyn Runner,
    pub say: &'a mut dyn FnMut(&str),
}

/// The roots a release folder can live under, for this user.
pub fn release_roots(user_home: Option<&Path>, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = user_home.map(|h| h.join(RELEASE_ROOT)).into_iter().collect();
    if let Some(x) = xdg_data_home.filter(|x| x.is_absolute()) {
        let r = x.join("ppm-rs-release");
        if !roots.contains(&r) {
            roots.push(r);
        }
    }
    roots
}

/// The install the dev channel acts on.
#[derive(Debug)]
struct Target {
    install: NpmInstall,
    /// The binary, every symlink followed.
    exe: PathBuf,
    /// Its platform package folder (`<NPM_PACKAGE>-<platform>`).
    pkg_dir: PathBuf,
}

/// The running binary's npm or bun global install, or why the dev channel refuses it. The binary is resolved through
/// every symlink first, so a path through `current` (or any link into a release folder) is judged by where it lands.
fn resolve_target(env: &DevEnv) -> Result<Target, String> {
    let exe = fs::canonicalize(&env.exe).map_err(|e| format!("cannot resolve the running binary {}: {e}", env.exe.display()))?;
    for root in &env.release_roots {
        let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if exe.starts_with(&real_root) || exe.starts_with(root) || env.exe.starts_with(root) {
            return Err(format!(
                "this PPM runs from a release folder ({}), which its own deploy manages; the dev channel works only \
                 for a PPM installed with npm or bun (`npm install -g {NPM_PACKAGE}`).",
                exe.parent().unwrap_or(&exe).display()
            ));
        }
    }
    let install = npm_install_for(&exe, NPM_PACKAGE, env.platform).ok_or_else(|| {
        format!(
            "the dev channel works only for a PPM installed with npm or bun (`npm install -g {NPM_PACKAGE}` or \
             `bun install -g {NPM_PACKAGE}`); this one is a standalone binary at {}.",
            exe.display()
        )
    })?;
    let pkg_dir = exe.parent().map(Path::to_path_buf).ok_or("the running binary has no folder")?;
    Ok(Target { install, exe, pkg_dir })
}

/// One dev-channel command at a time per PPM folder: an OS lock on `dev-builds/.lock`, held for as long as the command
/// runs. The OS releases it when the process ends, however it ends, so no lock is ever left behind to take over; and
/// the file is never deleted, because a command that deleted it would let the next one lock a new file beside one still
/// held. The pid written into it only names the holder in the refusal.
struct Lock(fs::File);

impl Drop for Lock {
    /// Released by hand, not by the close: a child another thread forks holds a copy of the descriptor until its
    /// own exec, and an flock lasts while any copy does, so a close alone left the next command refused.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Lock {
    fn take(home: &Path) -> Result<Lock, String> {
        let dir = home.join(DEV_BUILDS_DIR);
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let path = dir.join(LOCK_FILE);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {
                let mut f = &file;
                let _ = file.set_len(0).and_then(|()| write!(f, "{}", std::process::id()));
                Ok(Lock(file))
            }
            Err(fs::TryLockError::WouldBlock) => {
                let holder = fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u32>().ok());
                Err(format!(
                    "another dev-channel command is running{}. Wait for it to finish.",
                    holder.map(|p| format!(" (pid {p})")).unwrap_or_default()
                ))
            }
            Err(fs::TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
        }
    }
}

/// Keep the newest `keep` builds laid out under `dev-builds/`; `0` removes them all.
pub fn prune_dev_builds(home: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(home.join(DEV_BUILDS_DIR)) else { return };
    let mut builds: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(BUILD_PREFIX))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    builds.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in builds.into_iter().skip(keep) {
        let _ = fs::remove_dir_all(&path);
    }
}

/// A release was installed by the ordinary upgrade (`apply_binary_upgrade`): drop the dev channel's record and builds,
/// which would otherwise name a release to roll back to long after there is no dev build to leave.
pub fn leave_dev_channel(home: &Path) {
    if let Err(e) = clear_dev_channel_state(home) {
        log_warn!("upgrade", "{e}");
    }
    prune_dev_builds(home, 0);
}

/// `SCHEMA_VERSION` in the checkout's `ppm-server/src/storage.rs`, without building it.
pub fn read_checkout_schema_version(checkout: &Path) -> Option<i64> {
    let src = fs::read_to_string(checkout.join("ppm-server/src/storage.rs")).ok()?;
    let rest = src.split("pub const SCHEMA_VERSION: i64 = ").nth(1)?;
    rest.split(';').next()?.trim().parse().ok()
}

/// `version` in the checkout's `ppm-server/Cargo.toml` (the one `npm-packages.ts` publishes).
fn read_checkout_version(checkout: &Path) -> Option<String> {
    let toml = fs::read_to_string(checkout.join("ppm-server/Cargo.toml")).ok()?;
    toml.lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|rest| rest.split('"').next())
        .map(str::to_owned)
}

fn json_field(path: &Path, pointer: &str) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    v.pointer(pointer)?.as_str().map(str::to_owned)
}

/// The Agent SDK the install's main package carries, which the SDK host loads and a dev build does not replace.
fn installed_sdk_version(install: &NpmInstall) -> Option<String> {
    let modules = match install {
        NpmInstall::Npm { prefix } => prefix.join("lib/node_modules").join(NPM_PACKAGE).join("node_modules"),
        NpmInstall::Bun { root } => root.join("install/global/node_modules"),
    };
    json_field(&modules.join(SDK_PACKAGE).join("package.json"), "/version")
}

fn git(env: &mut DevEnv, checkout: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Cmd::new("git", &["-C"]).arg(checkout.to_string_lossy());
    for a in args {
        cmd = cmd.arg(*a);
    }
    let r = env.run.run(&cmd);
    (r.code == 0).then(|| r.stdout.trim().to_owned())
}

/// "v6", or "v6–v8" when it spans several.
fn schema_range(from: i64, to: i64) -> String {
    if from == to {
        format!("v{from}")
    } else {
        format!("v{from}–v{to}")
    }
}

fn max_of(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn tail(s: &str, n: usize) -> String {
    let s = s.trim();
    let skip = s.chars().count().saturating_sub(n);
    s.chars().skip(skip).collect()
}

#[derive(Debug)]
pub struct InstalledDevBuild {
    pub build: DevBuild,
    /// Things the person should know, such as a database already past what this build knows.
    pub notes: Vec<String>,
}

/// Build the checkout, lay it out as a platform package and swap it into the running install. The caller restarts PPM.
pub fn install_from_local(checkout: &Path, env: &mut DevEnv) -> Result<InstalledDevBuild, String> {
    let target = resolve_target(env)?;
    let _lock = Lock::take(&env.home)?;
    build_and_install(checkout, &target, env)
}

fn build_and_install(checkout_arg: &Path, target: &Target, env: &mut DevEnv) -> Result<InstalledDevBuild, String> {
    let checkout = fs::canonicalize(checkout_arg).map_err(|e| format!("{}: {e}", checkout_arg.display()))?;
    match json_field(&checkout.join("package.json"), "/name") {
        None => return Err(format!("{} has no package.json — give the path of a ppm-rs checkout.", checkout.display())),
        Some(name) if name != NPM_PACKAGE => return Err(format!("{} is not a PPM checkout.", checkout.display())),
        Some(_) => {}
    }
    let Some(base_version) = read_checkout_version(&checkout) else {
        return Err(format!(
            "{} has no ppm-server/Cargo.toml — this is not a ppm-rs checkout (a TS checkout is built by the TS PPM's \
             own `ppm upgrade --from-local`).",
            checkout.display()
        ));
    };
    let installed_version = installed_platform_version(&target.exe)
        .ok_or_else(|| format!("no package.json beside {} — is this an npm or bun install?", target.exe.display()))?;

    let commit = git(env, &checkout, &["rev-parse", "HEAD"]);
    let branch = git(env, &checkout, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let (Some(commit), Some(branch)) = (commit, branch) else {
        return Err(format!("{} is not a git checkout.", checkout.display()));
    };
    let dirty = git(env, &checkout, &["status", "--porcelain", "--untracked-files=no"])
        .ok_or_else(|| format!("could not read git status in {}.", checkout.display()))?;
    // A build must be exactly a commit, or "dev <commit>" in the UI would not say what runs.
    if !dirty.is_empty() {
        return Err(format!("{} has uncommitted changes to tracked files. Commit them first.", checkout.display()));
    }

    let now = chrono::Utc::now();
    let build = DevBuild {
        commit: commit.clone(),
        branch: branch.clone(),
        built_at: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        base_version: base_version.clone(),
        schema_version: read_checkout_schema_version(&checkout),
    };
    let short = short_commit(&commit).to_owned();
    (env.say)(&format!("Building PPM {base_version} from {branch} @ {short} in {}", checkout.display()));

    let target_dir = env.cargo_target_dir.clone().unwrap_or_else(|| checkout.join("target"));
    let out = env.home.join(DEV_BUILDS_DIR).join(format!("{BUILD_PREFIX}{short}-{}", now.timestamp_millis()));
    let plat = env.platform;
    let bin = |name: &str| format!("{plat}={}", target_dir.join("release").join(name).display());
    let steps: Vec<(&str, Cmd, bool)> = vec![
        // Only when missing: a worktree's dependencies may be a link into another checkout.
        ("Installing dependencies", Cmd::new("bun", &["install", "--frozen-lockfile"]), !checkout.join("node_modules").exists()),
        ("Building the server", Cmd::new("cargo", &["build", "--release", "-p", "ppm-server", "-p", "ppm-walk"]), true),
        ("Building the web app", Cmd::new("bun", &["run", "build:web"]), true),
        (
            "Laying out the package",
            Cmd::new("bun", &["scripts/npm-packages.ts", "--bin"])
                .arg(bin("ppm-server"))
                .arg("--walk")
                .arg(bin("ppm-walk"))
                .arg("--web")
                .arg("dist/web")
                .arg("--out")
                .arg(out.to_string_lossy()),
            true,
        ),
    ];
    for (label, cmd, when) in steps {
        if !when {
            continue;
        }
        (env.say)(&format!("  {label}…"));
        let r = env.run.run(&cmd.cwd(&checkout).shown());
        if r.code != 0 {
            return Err(format!("{} failed (exit {}). Nothing was installed.", label.to_lowercase(), r.code));
        }
    }
    let payload = out.join("packages").join(format!("{}-{plat}", NPM_PACKAGE.rsplit('/').next().unwrap_or("ppm")));
    for part in ["ppm", "web/index.html", "app"] {
        if !payload.join(part).exists() {
            return Err(format!("the laid-out package {} has no {part}. Nothing was installed.", payload.display()));
        }
    }

    let mut notes = Vec::new();
    if let (Some(pinned), Some(installed)) =
        (json_field(&checkout.join("package.json"), &format!("/dependencies/{}", SDK_PACKAGE.replace('/', "~1"))), installed_sdk_version(&target.install))
    {
        if pinned != installed {
            notes.push(format!(
                "This build pins {SDK_PACKAGE} {pinned}; the install keeps {installed}, which its SDK host goes on \
                 loading (a dev build replaces the binary, web and app only)."
            ));
        }
    }

    // Recorded, and on disk, before anything is swapped: a half-finished install can still be rolled back.
    let prior = read_dev_channel_state(&env.home);
    let running = RunningInstall {
        version: installed_version.clone(),
        is_dev_build: read_dev_build_marker(&target.pkg_dir).is_some(),
        schema_version: Some(env.running_schema),
    };
    if let Some(state) = next_dev_channel_state(prior.clone(), &running, &build.built_at) {
        let reached = state.max_dev_schema_version;
        if let (Some(reached), Some(schema)) = (reached, build.schema_version) {
            if schema < reached {
                notes.push(format!(
                    "An earlier dev build migrated the database to schema v{reached}; this build knows v{schema}. It \
                     runs on the newer schema, and migrations it adds under those numbers will be skipped."
                ));
            }
        }
        write_dev_channel_state(&env.home, &DevChannelState { max_dev_schema_version: max_of(reached, build.schema_version), ..state })?;
    }

    (env.say)(&format!("  Installing into {}…", target.pkg_dir.display()));
    if let Err(SwapFailed { error, left }) = swap_in(&payload, target) {
        if let Some(left) = left {
            // The install is no longer the release: the record stays, so `--rollback` knows what to reinstall.
            return Err(format!(
                "install failed: {error}; and {left}. The installed PPM is not as it was: reinstall the release with \
                 `ppm upgrade --rollback {installed_version}`."
            ));
        }
        // The swap has put every `.old` back; only then is the record put back as it was.
        let restored = match &prior {
            Some(p) => write_dev_channel_state(&env.home, p),
            None => clear_dev_channel_state(&env.home),
        };
        let restored = restored.err().map(|r| format!(" ({r})")).unwrap_or_default();
        return Err(format!("install failed: {error}. The installed PPM (v{installed_version}) was left as it was.{restored}"));
    }
    let marker = serde_json::to_vec_pretty(&build).map_err(|e| e.to_string())?;
    write_synced(&target.pkg_dir.join(DEV_BUILD_FILE), &[marker.as_slice(), b"\n"].concat())
        .map_err(|e| format!("installed, but the marker could not be written: {e}"))?;
    if read_dev_build_marker(&target.pkg_dir).map(|b| b.commit) != Some(commit) {
        return Err(format!("installed, but {} does not carry the new build's marker.", target.pkg_dir.display()));
    }
    prune_dev_builds(&env.home, KEEP_BUILDS);
    Ok(InstalledDevBuild { build, notes })
}

/// `app/` first, set aside as `app.old` and put back if the binary and web swap then fails; that swap restores its
/// own `.old` files before it returns an error.
fn swap_in(payload: &Path, target: &Target) -> Result<(), SwapFailed> {
    let app = AppSwap::stage(&payload.join("app"), &target.pkg_dir)?;
    match swap_binary_and_web(payload, &target.exe, &target.pkg_dir.join("web")) {
        Ok(()) => {
            app.commit();
            Ok(())
        }
        Err(e) => match app.restore() {
            Ok(()) => Err(SwapFailed { error: e, left: None }),
            Err(left) => Err(SwapFailed { error: e, left: Some(left) }),
        },
    }
}

/// Why the swap failed, and what it could not put back (none when the install is as it was).
struct SwapFailed {
    error: String,
    left: Option<String>,
}

impl From<String> for SwapFailed {
    fn from(error: String) -> Self {
        SwapFailed { error, left: None }
    }
}

struct AppSwap {
    live: PathBuf,
    old: Option<PathBuf>,
}

impl AppSwap {
    fn stage(src: &Path, pkg_dir: &Path) -> Result<AppSwap, SwapFailed> {
        let live = pkg_dir.join("app");
        let stage = pkg_dir.join(format!(".ppm-dev-app-stage-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        let staged = copy_tree(src, &stage).map_err(|e| format!("could not stage app/: {e}"));
        if let Err(e) = staged {
            let _ = fs::remove_dir_all(&stage);
            return Err(e.into());
        }
        let old_path = pkg_dir.join("app.old");
        if let Err(e) = remove_path_any_checked(&old_path) {
            let _ = fs::remove_dir_all(&stage);
            return Err(e.into());
        }
        let old = if fs::symlink_metadata(&live).is_ok() {
            if let Err(e) = fs::rename(&live, &old_path) {
                let _ = fs::remove_dir_all(&stage);
                return Err(format!("could not set app/ aside: {e}").into());
            }
            Some(old_path)
        } else {
            None
        };
        if let Err(e) = fs::rename(&stage, &live) {
            let _ = fs::remove_dir_all(&stage);
            if let Some(old) = &old {
                if let Err(back) = fs::rename(old, &live) {
                    return Err(SwapFailed {
                        error: format!("could not put the new app/ in place: {e}"),
                        left: Some(format!("app/ could not be put back: the previous one is still at {} ({back})", old.display())),
                    });
                }
            }
            return Err(format!("could not put the new app/ in place: {e}").into());
        }
        Ok(AppSwap { live, old })
    }

    fn commit(self) {
        if let Some(old) = &self.old {
            let _ = fs::remove_dir_all(old);
        }
    }

    /// Puts the previous `app/` back; an error names what is left where, since the install is then not as it was.
    fn restore(self) -> Result<(), String> {
        let removed = match fs::remove_dir_all(&self.live) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        let Some(old) = &self.old else {
            return removed.map_err(|e| format!("the new app/ could not be removed from {}: {e}", self.live.display()));
        };
        removed
            .and_then(|()| fs::rename(old, &self.live))
            .map_err(|e| format!("app/ could not be put back: the previous one is still at {} ({e})", old.display()))
    }
}

/// A copy of `src` at `dst`, keeping symlinks as links and file modes.
fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
            #[cfg(not(unix))]
            fs::copy(&from, &to).map(|_| ())?;
        } else if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct RollbackOutcome {
    pub version: String,
    /// Set when a dev build migrated the database past what the release knows.
    pub schema_note: Option<String>,
}

/// Reinstall the published version (the one recorded, or `explicit`). The caller restarts PPM.
pub fn rollback_to_release(explicit: Option<&str>, env: &mut DevEnv) -> Result<RollbackOutcome, String> {
    let target = resolve_target(env)?;
    let _lock = Lock::take(&env.home)?;
    reinstall_release(explicit, &target, env)
}

fn reinstall_release(explicit: Option<&str>, target: &Target, env: &mut DevEnv) -> Result<RollbackOutcome, String> {
    let state = read_dev_channel_state(&env.home);
    let running = read_dev_build_marker(&target.pkg_dir);
    if let Some(v) = explicit.filter(|v| !is_installable_version(v)) {
        return Err(format!("\"{v}\" is not a published version."));
    }
    if explicit.is_none() && running.is_none() {
        // The record is kept: an install that broke halfway leaves no marker yet still needs it.
        let hint = state
            .as_ref()
            .map(|s| format!(" To reinstall v{0} anyway: ppm upgrade --rollback {0}", s.rollback_version))
            .unwrap_or_default();
        let installed = installed_platform_version(&target.exe).unwrap_or_else(|| "?".into());
        return Err(format!("the installed PPM (v{installed}) is not a dev build — nothing to roll back.{hint}"));
    }
    let version = explicit
        .map(str::to_owned)
        .or_else(|| state.as_ref().map(|s| s.rollback_version.clone()))
        .ok_or("no release is recorded for this machine. Name one: `ppm upgrade --rollback <version>`.")?;

    let spec = format!("{NPM_PACKAGE}@{version}");
    (env.say)(&format!("Installing {spec} with {}…", target.install.method()));
    // `--force`: a dev build keeps its release's version in package.json, so to the package manager the release is
    // already there and a plain install could leave the dev build's files in place (TS, same flag).
    let (program, args, cmd_env) = target.install.command_forced(&spec);
    let r = env.run.run(&Cmd { program, args, env: cmd_env, cwd: None, show_output: false });
    if r.code != 0 {
        return Err(format!("{} install failed (exit {}): {}", target.install.method(), r.code, tail(&r.stderr, 300)));
    }
    if read_dev_build_marker(&target.pkg_dir).is_some() || installed_platform_version(&target.exe).as_deref() != Some(version.as_str()) {
        return Err(format!(
            "installed, but {} is not {spec} — the dev build is still in place. Run `{}` by hand.",
            target.pkg_dir.display(),
            target.install.shown_forced(&spec)
        ));
    }

    let dev_schema = max_of(state.as_ref().and_then(|s| s.max_dev_schema_version), running.and_then(|b| b.schema_version));
    let release_schema = state.as_ref().filter(|s| s.rollback_version == version).and_then(|s| s.rollback_schema_version);
    let schema_note = match (dev_schema, release_schema) {
        (Some(dev), Some(rel)) if dev > rel => Some(format!(
            "Dev builds migrated the database to schema v{dev}; v{version} knows v{rel}. It starts on the newer schema, \
             and a later release skips any migration numbered {}. Unless those migrations are on main and will ship \
             unchanged, `ppm restore` the snapshot taken before them (`ppm restore --list`).",
            schema_range(rel + 1, dev)
        )),
        (Some(dev), None) => Some(format!(
            "Dev builds migrated the database to schema v{dev}, and PPM cannot tell which schema v{version} knows. If \
             it is older, v{version} starts on the newer schema and a later release skips the migrations in between: \
             `ppm restore` the snapshot taken before them (`ppm restore --list`) unless they will ship unchanged."
        )),
        _ => None,
    };
    clear_dev_channel_state(&env.home)?;
    prune_dev_builds(&env.home, 0);
    Ok(RollbackOutcome { version, schema_note })
}

/// The dev build this server started as, read once from beside its binary: `--from-local` replaces the files under a
/// running server, which keeps reporting the build it actually runs until the supervisor restarts it.
pub fn running_dev_build(exe: &Path) -> Option<DevBuild> {
    let exe = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    read_dev_build_marker(exe.parent()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;

    const PLAT: &str = "linux-x64";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A fake runner: answers git, lays out a package for `npm-packages.ts`, and plays the package manager by
    /// rewriting the fake install. Records every command.
    struct Fake {
        seen: Vec<Cmd>,
        fail: Option<&'static str>,
        dirty: bool,
        /// What the package manager does on `install -g`.
        reinstall: Option<Box<dyn FnMut()>>,
        script: VecDeque<i32>,
    }

    impl Fake {
        fn new() -> Self {
            Fake { seen: Vec::new(), fail: None, dirty: false, reinstall: None, script: VecDeque::new() }
        }
    }

    impl Runner for Fake {
        fn run(&mut self, cmd: &Cmd) -> RunOutput {
            self.seen.push(cmd.clone());
            let ok = |stdout: &str| RunOutput { code: 0, stdout: stdout.into(), stderr: String::new() };
            let joined = cmd.args.join(" ");
            if let Some(f) = self.fail {
                if joined.contains(f) {
                    return RunOutput { code: 3, stdout: String::new(), stderr: format!("{f} broke") };
                }
            }
            if let Some(code) = self.script.pop_front() {
                return RunOutput { code, stdout: String::new(), stderr: "scripted".into() };
            }
            let prog = cmd.program.to_string_lossy();
            if prog == "git" {
                return match cmd.args.get(2).map(String::as_str) {
                    Some("rev-parse") if joined.contains("--abbrev-ref") => ok("feat/x\n"),
                    Some("rev-parse") => ok(&format!("{COMMIT}\n")),
                    Some("status") => ok(if self.dirty { " M a.rs\n" } else { "" }),
                    _ => RunOutput { code: 1, stdout: String::new(), stderr: "?".into() },
                };
            }
            if joined.starts_with("scripts/npm-packages.ts") {
                let out = PathBuf::from(cmd.args.last().unwrap());
                let pkg = out.join("packages").join(format!("ppm-{PLAT}"));
                fs::create_dir_all(pkg.join("web")).unwrap();
                fs::create_dir_all(pkg.join("app")).unwrap();
                fs::write(pkg.join("ppm"), b"#!/bin/sh\necho new\n").unwrap();
                fs::write(pkg.join("ppm-walk"), b"walk-new").unwrap();
                fs::write(pkg.join("web/index.html"), b"<html>new</html>").unwrap();
                fs::write(pkg.join("app/host.js"), b"new").unwrap();
                return ok("");
            }
            if joined.contains("install -g") {
                if let Some(f) = self.reinstall.as_mut() {
                    f();
                }
                return ok("");
            }
            ok("")
        }
    }

    struct Machine {
        _dir: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        checkout: PathBuf,
        pkg_dir: PathBuf,
        exe: PathBuf,
        user_home: PathBuf,
    }

    /// A fake npm global install (`<prefix>/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm`) at
    /// release `version`, a PPM home and a ppm-rs checkout, all inside a tempdir.
    fn machine(version: &str) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let prefix = root.join("npm-prefix");
        let main = prefix.join("lib/node_modules/@hienlh/ppm");
        let pkg_dir = main.join(format!("node_modules/@hienlh/ppm-{PLAT}"));
        fs::create_dir_all(pkg_dir.join("web")).unwrap();
        fs::create_dir_all(pkg_dir.join("app")).unwrap();
        // `npm install -g` leaves its `ppm` launcher in `<prefix>/bin`; a prefix without it is not npm's (ppm/258).
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::write(prefix.join("bin/ppm"), b"").unwrap();
        fs::write(pkg_dir.join("ppm"), b"old").unwrap();
        fs::write(pkg_dir.join("ppm-walk"), b"walk-old").unwrap();
        fs::write(pkg_dir.join("web/index.html"), b"old").unwrap();
        fs::write(pkg_dir.join("app/host.js"), b"old").unwrap();
        fs::write(pkg_dir.join("package.json"), json!({"version": version}).to_string()).unwrap();
        let sdk = main.join("node_modules/@anthropic-ai/claude-agent-sdk");
        fs::create_dir_all(&sdk).unwrap();
        fs::write(sdk.join("package.json"), json!({"version": "0.3.322"}).to_string()).unwrap();
        let checkout = root.join("checkout");
        fs::create_dir_all(checkout.join("ppm-server/src")).unwrap();
        fs::create_dir_all(checkout.join("node_modules")).unwrap();
        fs::write(
            checkout.join("package.json"),
            json!({"name": "@hienlh/ppm", "dependencies": {"@anthropic-ai/claude-agent-sdk": "0.3.322"}}).to_string(),
        )
        .unwrap();
        fs::write(checkout.join("ppm-server/Cargo.toml"), "[package]\nname = \"ppm-server\"\nversion = \"0.29.0-beta.1\"\n").unwrap();
        fs::write(checkout.join("ppm-server/src/storage.rs"), "pub const SCHEMA_VERSION: i64 = 7; // x\n").unwrap();
        let home = root.join("ppm-home");
        fs::create_dir_all(&home).unwrap();
        let user_home = root.join("user");
        fs::create_dir_all(&user_home).unwrap();
        let exe = pkg_dir.join("ppm");
        Machine { _dir: dir, root, home, checkout, pkg_dir, exe, user_home }
    }

    fn env<'a>(m: &Machine, run: &'a mut dyn Runner, say: &'a mut dyn FnMut(&str)) -> DevEnv<'a> {
        DevEnv {
            home: m.home.clone(),
            exe: m.exe.clone(),
            release_roots: release_roots(Some(&m.user_home), None),
            platform: PLAT,
            running_schema: 5,
            cargo_target_dir: None,
            run,
            say,
        }
    }

    #[cfg(unix)]
    fn install(m: &Machine, fake: &mut Fake) -> Result<InstalledDevBuild, String> {
        let mut said = |_: &str| {};
        install_from_local(&m.checkout, &mut env(m, fake, &mut said))
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_build_is_swapped_into_the_install_with_its_marker_and_the_release_recorded() {
        let m = machine("0.28.0-beta.1");
        let mut fake = Fake::new();
        let done = install(&m, &mut fake).unwrap();
        assert_eq!(done.build.commit, COMMIT);
        assert_eq!(done.build.base_version, "0.29.0-beta.1");
        assert_eq!(done.build.schema_version, Some(7));
        assert_eq!(fs::read(m.pkg_dir.join("ppm")).unwrap(), b"#!/bin/sh\necho new\n");
        assert_eq!(fs::read(m.pkg_dir.join("web/index.html")).unwrap(), b"<html>new</html>");
        assert_eq!(fs::read(m.pkg_dir.join("app/host.js")).unwrap(), b"new");
        assert!(!m.pkg_dir.join("app.old").exists());
        assert_eq!(read_dev_build_marker(&m.pkg_dir).unwrap().commit, COMMIT);
        let state = read_dev_channel_state(&m.home).unwrap();
        assert_eq!(state.rollback_version, "0.28.0-beta.1");
        assert_eq!(state.rollback_schema_version, Some(5));
        assert_eq!(state.max_dev_schema_version, Some(7));
        let steps: Vec<String> = fake.seen.iter().filter(|c| c.program != Path::new("git")).map(|c| c.args.join(" ")).collect();
        assert_eq!(steps[0], "build --release -p ppm-server -p ppm-walk");
        assert_eq!(steps[1], "run build:web");
        assert!(steps[2].starts_with(&format!(
            "scripts/npm-packages.ts --bin {PLAT}={}",
            m.checkout.join("target/release/ppm-server").display()
        )));
        assert!(!m.checkout.join(DEV_BUILD_FILE).exists(), "the marker is never written into the checkout");
        assert!(!fake.seen.iter().any(|c| c.args.iter().any(|a| a == "-g")), "no package manager runs on a dev install");
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn dependencies_are_installed_only_when_the_checkout_has_none() {
        let m = machine("0.28.0");
        fs::remove_dir(m.checkout.join("node_modules")).unwrap();
        let mut fake = Fake::new();
        install(&m, &mut fake).unwrap();
        assert!(fake.seen.iter().any(|c| c.args == ["install", "--frozen-lockfile"]));
    }

    // Symlinks are a Unix call here (on Windows a symlink needs a privilege), and the release folder it guards is
    // the Linux live deploy's.
    #[cfg(unix)]
    #[test]
    fn a_binary_reached_through_a_symlink_into_a_release_folder_is_refused() {
        let m = machine("0.28.0");
        let release = m.user_home.join(".local/share/ppm-rs-release");
        // Laid out like a platform package, so only the release root can tell it apart.
        let folder = release.join("abc/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("ppm"), b"x").unwrap();
        fs::write(folder.join("package.json"), json!({"version": "0.28.0"}).to_string()).unwrap();
        std::os::unix::fs::symlink(release.join("abc"), release.join("current")).unwrap();
        let link = m.root.join("bin-ppm");
        std::os::unix::fs::symlink(release.join("current/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm"), &link).unwrap();
        for exe in [link, release.join("current/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm")] {
            let mut fake = Fake::new();
            let mut said = |_: &str| {};
            let mut e = env(&m, &mut fake, &mut said);
            e.exe = exe;
            let err = install_from_local(&m.checkout, &mut e).unwrap_err();
            assert!(err.contains("release folder"), "{err}");
            let err = rollback_to_release(Some("0.28.0"), &mut e).unwrap_err();
            assert!(err.contains("release folder"), "{err}");
            assert!(fake.seen.is_empty());
        }
        assert!(!m.home.join(DEV_CHANNEL_STATE_FILE).exists());
    }

    #[test]
    fn a_standalone_binary_is_refused() {
        let m = machine("0.28.0");
        let lone = m.root.join("lone/ppm");
        fs::create_dir_all(lone.parent().unwrap()).unwrap();
        fs::write(&lone, b"x").unwrap();
        let mut fake = Fake::new();
        let mut said = |_: &str| {};
        let mut e = env(&m, &mut fake, &mut said);
        e.exe = lone;
        assert!(install_from_local(&m.checkout, &mut e).unwrap_err().contains("standalone binary"));
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_ts_checkout_or_a_dirty_one_is_refused_before_building() {
        let m = machine("0.28.0");
        let mut fake = Fake::new();
        fake.dirty = true;
        assert!(install(&m, &mut fake).unwrap_err().contains("uncommitted changes"));
        fs::remove_file(m.checkout.join("ppm-server/Cargo.toml")).unwrap();
        let mut fake = Fake::new();
        assert!(install(&m, &mut fake).unwrap_err().contains("not a ppm-rs checkout"));
        assert!(fake.seen.is_empty());
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_failed_build_installs_nothing_and_records_nothing() {
        let m = machine("0.28.0");
        let mut fake = Fake::new();
        fake.fail = Some("build:web");
        let err = install(&m, &mut fake).unwrap_err();
        assert!(err.starts_with("building the web app failed (exit 3)"), "{err}");
        assert_eq!(fs::read(m.pkg_dir.join("ppm")).unwrap(), b"old");
        assert!(!m.home.join(DEV_CHANNEL_STATE_FILE).exists());
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_failed_swap_puts_back_every_file_and_then_the_record() {
        let m = machine("0.28.0");
        // A swap that fails: the laid-out package's web/index.html is empty, which the swap refuses after app/ moved.
        struct Broken(Fake);
        impl Runner for Broken {
            fn run(&mut self, cmd: &Cmd) -> RunOutput {
                let r = self.0.run(cmd);
                if cmd.args.first().is_some_and(|a| a == "scripts/npm-packages.ts") {
                    let out = PathBuf::from(cmd.args.last().unwrap());
                    fs::write(out.join(format!("packages/ppm-{PLAT}/web/index.html")), b"").unwrap();
                }
                r
            }
        }
        let mut run = Broken(Fake::new());
        let mut said = |_: &str| {};
        let err = install_from_local(&m.checkout, &mut env(&m, &mut run, &mut said)).unwrap_err();
        assert!(err.contains("was left as it was"), "{err}");
        assert_eq!(fs::read(m.pkg_dir.join("ppm")).unwrap(), b"old");
        assert_eq!(fs::read(m.pkg_dir.join("app/host.js")).unwrap(), b"old");
        assert_eq!(fs::read(m.pkg_dir.join("web/index.html")).unwrap(), b"old");
        assert!(!m.pkg_dir.join("app.old").exists());
        assert!(!m.pkg_dir.join(DEV_BUILD_FILE).exists());
        assert!(!m.home.join(DEV_CHANNEL_STATE_FILE).exists(), "a record made for this install is removed");

        // A record kept from an earlier dev build is put back as it was.
        let earlier = DevChannelState {
            rollback_version: "0.27.0".into(),
            rollback_schema_version: Some(4),
            since: "2026-12-01T00:00:00.000Z".into(),
            max_dev_schema_version: Some(6),
        };
        write_dev_channel_state(&m.home, &earlier).unwrap();
        fs::write(m.pkg_dir.join(DEV_BUILD_FILE), serde_json::to_vec(&json!({
            "commit": "abcdef1", "branch": "b", "builtAt": "2026-12-01T00:00:00.000Z", "baseVersion": "0.28.0", "schemaVersion": 6
        })).unwrap()).unwrap();
        let mut run = Broken(Fake::new());
        install_from_local(&m.checkout, &mut env(&m, &mut run, &mut said)).unwrap_err();
        assert_eq!(read_dev_channel_state(&m.home).unwrap(), earlier);
    }

    #[test]
    fn an_app_folder_that_cannot_be_put_back_is_named_never_reported_as_left_as_it_was() {
        let m = machine("0.28.0");
        let src = m.root.join("new-app");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("host.js"), b"new").unwrap();
        let swap = AppSwap::stage(&src, &m.pkg_dir).ok().unwrap();
        assert_eq!(fs::read(m.pkg_dir.join("app/host.js")).unwrap(), b"new");
        // Something removed the set-aside copy before it could go back.
        fs::remove_dir_all(m.pkg_dir.join("app.old")).unwrap();
        let err = swap.restore().unwrap_err();
        assert!(err.contains("app/ could not be put back"), "{err}");

        // A restore that works leaves the old app/ in place and nothing beside it.
        fs::create_dir_all(m.pkg_dir.join("app")).unwrap();
        fs::write(m.pkg_dir.join("app/marker"), b"previous").unwrap();
        let swap = AppSwap::stage(&src, &m.pkg_dir).ok().unwrap();
        assert!(!m.pkg_dir.join("app/marker").exists());
        swap.restore().unwrap();
        assert_eq!(fs::read(m.pkg_dir.join("app/marker")).unwrap(), b"previous");
        assert!(!m.pkg_dir.join("app.old").exists());
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_later_dev_build_keeps_the_first_release_and_says_when_its_schema_is_behind() {
        let m = machine("0.28.0");
        install(&m, &mut Fake::new()).unwrap();
        fs::write(m.checkout.join("ppm-server/src/storage.rs"), "pub const SCHEMA_VERSION: i64 = 6;\n").unwrap();
        let again = install(&m, &mut Fake::new()).unwrap();
        assert!(again.notes.iter().any(|n| n.contains("schema v7; this build knows v6")), "{:?}", again.notes);
        let state = read_dev_channel_state(&m.home).unwrap();
        assert_eq!(state.rollback_version, "0.28.0");
        assert_eq!(state.max_dev_schema_version, Some(7));
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_different_sdk_pin_is_noted() {
        let m = machine("0.28.0");
        fs::write(
            m.checkout.join("package.json"),
            json!({"name": "@hienlh/ppm", "dependencies": {"@anthropic-ai/claude-agent-sdk": "0.3.400"}}).to_string(),
        )
        .unwrap();
        let done = install(&m, &mut Fake::new()).unwrap();
        assert!(done.notes.iter().any(|n| n.contains("pins @anthropic-ai/claude-agent-sdk 0.3.400")), "{:?}", done.notes);
    }

    #[cfg(unix)]
    fn reinstall_as(m: &Machine, version: &'static str) -> Box<dyn FnMut()> {
        let pkg = m.pkg_dir.clone();
        Box::new(move || {
            let _ = fs::remove_file(pkg.join(DEV_BUILD_FILE));
            fs::write(pkg.join("package.json"), json!({"version": version}).to_string()).unwrap();
            fs::write(pkg.join("ppm"), b"release").unwrap();
        })
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn rollback_reinstalls_the_recorded_release_with_force_and_names_the_schema_it_left_behind() {
        let m = machine("0.28.0");
        install(&m, &mut Fake::new()).unwrap();
        let mut fake = Fake::new();
        fake.reinstall = Some(reinstall_as(&m, "0.28.0"));
        let mut said = |_: &str| {};
        let out = rollback_to_release(None, &mut env(&m, &mut fake, &mut said)).unwrap();
        assert_eq!(out.version, "0.28.0");
        let note = out.schema_note.unwrap();
        assert!(note.contains("schema v7; v0.28.0 knows v5"), "{note}");
        assert!(note.contains("v6–v7"), "{note}");
        let cmd = &fake.seen[0];
        assert_eq!(cmd.program, PathBuf::from("npm"), "no npm beside the fake prefix, so the one on PATH");
        assert_eq!(cmd.args.last().unwrap(), "@hienlh/ppm@0.28.0");
        assert!(cmd.args.contains(&"--force".to_owned()) && cmd.args.contains(&"-g".to_owned()));
        assert!(!m.home.join(DEV_CHANNEL_STATE_FILE).exists());
        assert!(!m.home.join(DEV_BUILDS_DIR).read_dir().unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(BUILD_PREFIX)));
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn rollback_that_leaves_the_dev_build_in_place_fails_and_keeps_the_record() {
        let m = machine("0.28.0");
        install(&m, &mut Fake::new()).unwrap();
        let mut fake = Fake::new();
        let mut said = |_: &str| {};
        let err = rollback_to_release(None, &mut env(&m, &mut fake, &mut said)).unwrap_err();
        assert!(err.contains("the dev build is still in place"), "{err}");
        assert!(err.contains("--force @hienlh/ppm@0.28.0`"), "the command to run by hand is the forced one: {err}");
        assert!(read_dev_channel_state(&m.home).is_some());
        let mut fake = Fake::new();
        fake.script.push_back(1);
        let err = rollback_to_release(None, &mut env(&m, &mut fake, &mut said)).unwrap_err();
        assert!(err.starts_with("npm install failed (exit 1)"), "{err}");
        assert!(read_dev_channel_state(&m.home).is_some());
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn rollback_on_a_release_is_refused_with_a_hint_and_an_explicit_version_is_checked() {
        let m = machine("0.28.0");
        let mut fake = Fake::new();
        let mut said = |_: &str| {};
        let err = rollback_to_release(None, &mut env(&m, &mut fake, &mut said)).unwrap_err();
        assert!(err.contains("is not a dev build"), "{err}");
        let err = rollback_to_release(Some("latest"), &mut env(&m, &mut fake, &mut said)).unwrap_err();
        assert!(err.contains("not a published version"), "{err}");
        assert!(fake.seen.is_empty());
        // An explicit version with no record: nothing tells which schema it knows, and nothing is claimed.
        fake.reinstall = Some(reinstall_as(&m, "0.27.9"));
        let out = rollback_to_release(Some("0.27.9"), &mut env(&m, &mut fake, &mut said)).unwrap();
        assert_eq!(out.schema_note, None);
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_lock_held_with_no_pid_written_yet_still_refuses_and_is_never_deleted() {
        // The race the first lock lost: a command that has just created the lock file but not yet written its pid.
        // Read as "left by a dead process", it was deleted and taken, so two commands ran at once.
        let m = machine("0.28.0");
        let first = Lock::take(&m.home).unwrap();
        let path = m.home.join(DEV_BUILDS_DIR).join(LOCK_FILE);
        fs::write(&path, b"").unwrap();
        let err = Lock::take(&m.home).err().expect("a held lock must refuse");
        assert_eq!(err, "another dev-channel command is running. Wait for it to finish.");
        assert!(install(&m, &mut Fake::new()).unwrap_err().contains("another dev-channel command is running"));
        assert!(path.exists(), "a refused command must not delete the holder's lock");
        drop(first);
        assert!(path.exists(), "the file stays; only the OS lock goes");
        drop(Lock::take(&m.home).unwrap());
    }

    #[test]
    fn commands_racing_for_the_lock_never_hold_it_together() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        let m = machine("0.28.0");
        let home = Arc::new(m.home.clone());
        let (active, won, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let start = Arc::new(Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let (home, active, won, most, start) = (home.clone(), active.clone(), won.clone(), most.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    for _ in 0..20 {
                        if let Ok(lock) = Lock::take(&home) {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(now, Ordering::SeqCst);
                            won.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(2));
                            active.fetch_sub(1, Ordering::SeqCst);
                            drop(lock);
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), 1, "two commands held the lock at once");
        assert!(won.load(Ordering::SeqCst) >= 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_held_by_another_process_refuses_until_it_exits_and_a_stale_file_is_taken() {
        let m = machine("0.28.0");
        let path = m.home.join(DEV_BUILDS_DIR).join(LOCK_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A file left by a process that died holds no OS lock: it is simply taken.
        fs::write(&path, b"999999").unwrap();
        drop(Lock::take(&m.home).unwrap());
        // util-linux `flock` takes the same flock(2) lock `File::try_lock` does. It forks `sleep`, which inherits the
        // lock, so the whole group is killed below.
        use std::os::unix::process::CommandExt as _;
        let Ok(mut child) = std::process::Command::new("flock").arg(&path).args(["sleep", "30"]).process_group(0).spawn() else {
            return;
        };
        let held = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            Lock::take(&m.home).is_err()
        });
        assert!(held, "flock never took the lock");
        assert!(install(&m, &mut Fake::new()).unwrap_err().contains("another dev-channel command is running"));
        let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = child.wait();
        let free = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            Lock::take(&m.home).is_ok()
        });
        assert!(free, "the lock outlived the process holding it");
        install(&m, &mut Fake::new()).unwrap();
    }

    #[test]
    #[cfg(unix)] // the dev channel is unsupported on Windows (`npm_install_for` answers None)
    fn a_release_upgrade_leaves_the_dev_channel() {
        let m = machine("0.28.0");
        install(&m, &mut Fake::new()).unwrap();
        assert!(m.home.join(DEV_CHANNEL_STATE_FILE).exists());
        leave_dev_channel(&m.home);
        assert!(read_dev_channel_state(&m.home).is_none());
        let left: Vec<_> = fs::read_dir(m.home.join(DEV_BUILDS_DIR)).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.iter().all(|n| !n.to_string_lossy().starts_with(BUILD_PREFIX)), "{left:?}");
        leave_dev_channel(&m.home); // nothing to drop is not an error
    }

    #[test]
    fn markers_states_and_versions_parse_as_ts_writes_them() {
        assert!(parse_dev_build(&json!({"commit": "abc", "branch": "b", "builtAt": "2026-12-01T00:00:00Z", "baseVersion": "1"})).is_none());
        let b = parse_dev_build(&json!({"commit": "abcdef1", "branch": "b", "builtAt": "2026-12-01T00:00:00.000Z", "baseVersion": "1", "schemaVersion": 3})).unwrap();
        assert_eq!(serde_json::to_value(&b).unwrap()["builtAt"], "2026-12-01T00:00:00.000Z");
        for ok in ["1.2.3", "0.28.0-beta.1"] {
            assert!(is_installable_version(ok), "{ok}");
        }
        for bad in ["latest", "1.2", "1.2.3-", "../x", "1.2.3-a/b", "v1.2.3"] {
            assert!(!is_installable_version(bad), "{bad}");
        }
        let running = RunningInstall { version: "0.28.0".into(), is_dev_build: true, schema_version: Some(5) };
        assert_eq!(next_dev_channel_state(None, &running, "t"), None);
        assert_eq!(read_checkout_schema_version(Path::new("/nonexistent")), None);
    }
}
