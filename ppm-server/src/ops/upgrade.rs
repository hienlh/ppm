//! Upgrade routes (`src/server/routes/upgrade.ts`, `upgrade.service.ts`, `binary-upgrade-*.ts`):
//! `GET /api/upgrade` (`?refresh=1`), `PUT /api/upgrade/channel`, and `POST /api/upgrade/apply`.
use crate::{api, api::ok, basic::settings_store, notifications::http, Server};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::{
    collections::HashMap,
    fs,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

/// The one version this build reports everywhere (`--version`, the banner, `/api/info`, the upgrade check, cloud,
/// bug reports): the crate version in `ppm-server/Cargo.toml`. The Rust build is the 0.28 line (`0.28.0-beta.N`, then
/// `0.28.0`) while TS stays on 0.27.x, so it sorts above every TS release on npm and neither channel offers it a TS
/// build to "upgrade" to (see `docs/deviations.md`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The commit this binary was built from (short sha, `build.rs`), or `None` for a build made without git that was not
/// given one. A dev build installed before its version was bumped reports the release's version and only this tells it
/// apart (restart news, `ppm_status`, `ppm --version`).
pub const BUILD_SHA: Option<&str> = option_env!("PPM_BUILD_SHA");
/// The npm package this build is released as: `@hienlh/ppm`, the package the TS build was released as, so a TS
/// install upgrades onto it with the same command (Victor, 2026-12-09). It is published esbuild-style (anh, card
/// 7cc8d315): a main package whose `optionalDependencies` name one package per platform, `<NPM_PACKAGE>-<platform>`
/// (`@hienlh/ppm-linux-x64`, …), each holding the binary as `ppm[.exe]`, `ppm-walk[.exe]` and `web/`. The update check
/// reads this package's dist-tags (stable → `latest`, beta → `next`) and an upgrade installs its platform package.
/// `scripts/npm-packages.ts` reads the name from this line.
pub const NPM_PACKAGE: &str = "@hienlh/ppm";
/// Whether this build may read `NPM_PACKAGE` from the registry. Only the `@hienlh` scope's owner can publish
/// `@hienlh/ppm` and every `@hienlh/ppm-<platform>`, so the name is the project's. True since the change that added
/// the publish workflow (ppm/95 T9, `.github/workflows/publish.yml`), which puts the platform packages on the registry
/// before the main package that names them. Set back to false, the update check asks the registry nothing and an
/// upgrade is refused.
pub const NPM_PACKAGE_OWNED: bool = true;
/// Contract-test builds only (`--features contract-tests`): the package to read while `NPM_PACKAGE_OWNED` is false
/// (the paired suites' fake registry). An ordinary build does not contain this name, so no environment can make it ask
/// a registry; `scripts/npm-packages.ts` refuses to package a binary that does. Ignored once the name is owned.
#[cfg(feature = "contract-tests")]
const TEST_PACKAGE_ENV: &str = "PPM_RS_TEST_NPM_PACKAGE";
const UPDATES_OFF: &str = "Updates are off until the Rust build of PPM is published on npm";
pub(crate) const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const LATEST_VERSION_CACHE_TTL: Duration = Duration::from_secs(300);
const FETCH_TIMEOUT_SECS: u64 = 10;
const ARCHIVE_TIMEOUT_SECS: u64 = 120;
const ARCHIVE_MAX_BYTES: u64 = 256 * 1024 * 1024;
const OLD_SUFFIX: &str = ".old";

pub const UPDATE_CHANNELS: &[&str] = &["stable", "beta"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateChannel {
    Stable,
    Beta,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateChannel::Stable => "stable",
            UpdateChannel::Beta => "beta",
        }
    }

    pub fn parse_strict(v: &Value) -> Option<Self> {
        match v.as_str() {
            Some("stable") => Some(UpdateChannel::Stable),
            Some("beta") => Some(UpdateChannel::Beta),
            _ => None,
        }
    }

    pub fn parse_or_default(v: Option<&Value>) -> Self {
        v.and_then(Self::parse_strict).unwrap_or(UpdateChannel::Stable)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSemver {
    // JS Numbers, as `Number.parseInt` returns them: a part past 2^53 rounds, one past f64's range is 0.
    pub major: f64,
    pub minor: f64,
    pub patch: f64,
    pub prerelease: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub available: bool,
    pub current: &'static str,
    pub latest: Option<String>,
    pub channel: UpdateChannel,
    /// A newer version the registry names but this machine is not offered, and why (`upgrade_offer`): "v0.28.1 is not
    /// offered on this machine yet: …". `ppm upgrade --check` prints it, and an apply answers with it.
    pub not_offered: Option<String>,
}

struct CacheEntry {
    at: Instant,
    version: Option<String>,
    channel: UpdateChannel,
}

#[derive(Default)]
struct LatestVersionCache {
    entry: Mutex<Option<CacheEntry>>,
    inflight: tokio::sync::Mutex<()>,
}

impl LatestVersionCache {
    async fn get_with<F, Fut>(
        &self,
        force: bool,
        channel: UpdateChannel,
        ttl: Duration,
        fetch: F,
    ) -> Option<String>
    where
        F: FnOnce(UpdateChannel) -> Fut,
        Fut: Future<Output = Option<String>>,
    {
        if !force {
            let guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.as_ref() {
                if entry.channel == channel && entry.at.elapsed() < ttl {
                    return entry.version.clone();
                }
            }
        }
        let _inflight = self.inflight.lock().await;
        if !force {
            let guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.as_ref() {
                if entry.channel == channel && entry.at.elapsed() < ttl {
                    return entry.version.clone();
                }
            }
        }
        let fetched = fetch(channel).await;
        let mut guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
        let kept = guard
            .as_ref()
            .filter(|e| e.channel == channel)
            .and_then(|e| e.version.clone());
        let remembered = fetched.or(kept);
        *guard = Some(CacheEntry {
            at: Instant::now(),
            version: remembered.clone(),
            channel,
        });
        remembered
    }
}

static VERSION_CACHE: OnceLock<LatestVersionCache> = OnceLock::new();
static REGISTRY_FAILING: AtomicBool = AtomicBool::new(false);
static EXEC_PATH: OnceLock<PathBuf> = OnceLock::new();
static UPGRADE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
/// The dev build this server started as (`ppm upgrade --from-local`), read once: the files under it can be replaced
/// while it runs, and it keeps reporting the build it actually runs until the supervisor restarts it.
static RUNNING_DEV_BUILD: OnceLock<Option<super::dev_build::DevBuild>> = OnceLock::new();

pub fn routes() -> Router<Server> {
    if let Ok(exe) = std::env::current_exe() {
        let _ = EXEC_PATH.set(exe.clone());
        let _ = RUNNING_DEV_BUILD.set(super::dev_build::running_dev_build(&exe));
        cleanup_stale_binary_upgrade_artifacts(&exe, cfg!(windows));
    }
    let upgrade = Router::new()
        .route("/", get(status))
        .route("/channel", put(set_channel))
        .route("/apply", post(apply))
        .route("/parts", get(parts_status))
        .route("/parts/retry", post(parts_retry))
        .route("/previous", get(previous_build))
        .route("/rollback", post(rollback))
        .fallback(crate::static_files::unmatched_req)
        .method_not_allowed_fallback(crate::static_files::unmatched_req);
    Router::new().nest("/api/upgrade", upgrade)
}

/// `GET /api/upgrade/parts`: what this install still lacks beside its binary and how far the fetch is
/// (`install_parts`), for Settings → Updates after an upgrade from a 0.27 binary install.
async fn parts_status() -> Response {
    ok(serde_json::to_value(crate::install_parts::status()).unwrap_or_default()).into_response()
}

/// `POST /api/upgrade/parts/retry`: fetches the missing parts again after a failure.
async fn parts_retry(State(s): State<Server>) -> Response {
    match crate::install_parts::retry(s.home.to_path_buf()) {
        Ok(()) => ok(json!({})).into_response(),
        Err(e) => (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

/// Drops what only the supervisor would have applied (a staged release folder, a pending Windows install), for an
/// upgrade whose supervisor could not be told. True when there was something to drop.
pub(crate) fn undo_pending_upgrade(home: &Path) -> bool {
    let mut dropped = false;
    if let Some(dir) = running_release_folder().filter(|d| super::release_upgrade::staged(d).is_some()) {
        super::release_upgrade::drop_stage(&dir);
        dropped = true;
    }
    dropped |= super::pm_upgrade::drop_pending(home);
    dropped
}

fn running_release_folder() -> Option<PathBuf> {
    let exe = EXEC_PATH.get().cloned().or_else(|| std::env::current_exe().ok())?;
    super::release_upgrade::release_folder(&exe)
}

/// `GET /api/upgrade/previous`: the build a release folder can go back to (`release_upgrade`), `null` when none.
async fn previous_build() -> Response {
    let version = running_release_folder().and_then(|dir| super::release_upgrade::previous_version(&dir));
    ok(json!({ "version": version })).into_response()
}

/// `POST /api/upgrade/rollback`: goes back to the previous build of a release folder, through the same swap and
/// supervisor hand-over as an upgrade (`ppm upgrade --rollback` calls it).
async fn rollback(State(s): State<Server>) -> Response {
    if UPGRADE_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": "Upgrade already in progress" }))).into_response();
    }
    let _reset = ResetFlag;
    let home = s.home.to_path_buf();
    let staged = tokio::task::spawn_blocking(move || {
        running_release_folder()
            .ok_or_else(|| "Going back is offered for a release folder only; reinstall the previous version instead".to_owned())
            .and_then(|dir| match super::release_upgrade::staged(&dir) {
                Some(_) => Err("An upgrade is already waiting for the supervisor; try again in a minute".to_owned()),
                None => super::release_upgrade::stage_previous(&dir, &home),
            })
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    let version = match staged {
        Ok(v) => v,
        Err(e) => return (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": e }))).into_response(),
    };
    match signal_supervisor_upgrade(&s.home) {
        Ok(()) => ok(json!({ "success": true, "version": version, "restart": true })).into_response(),
        Err(err) => {
            undo_pending_upgrade(&s.home);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("The supervisor could not be told ({err}); nothing was changed") })),
            )
                .into_response()
        }
    }
}

/// `Number.parseInt(s, 10)` made finite (`Number.isFinite(v) ? v : 0`): missing or non-numeric parts
/// are 0, a long digit run rounds to the nearest f64 exactly as JS does, and one past f64's range is 0.
fn parse_int_base10(s: &str) -> f64 {
    let trimmed = crate::basic::appearance::js_trim(s);
    let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (-1.0f64, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (1.0f64, r)
    } else {
        (1.0f64, trimmed)
    };
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return 0.0;
    }
    match rest[..digits_len].parse::<f64>() {
        Ok(v) if v.is_finite() => sign * v,
        _ => 0.0,
    }
}

/// Tolerant semver parser matching TS `src/shared/semver.ts`: accepts a leading `v`/`V`,
/// missing minor/patch parts, and `+build` metadata (ignored).
pub fn parse_semver(version: &str) -> ParsedSemver {
    let trimmed = crate::basic::appearance::js_trim(version);
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let no_build = stripped.split('+').next().unwrap_or("");
    let (core, pre) = match no_build.find('-') {
        Some(idx) => (&no_build[..idx], &no_build[idx + 1..]),
        None => (no_build, ""),
    };
    let mut parts = core.split('.');
    let major = parts.next().map_or(0.0, parse_int_base10);
    let minor = parts.next().map_or(0.0, parse_int_base10);
    let patch = parts.next().map_or(0.0, parse_int_base10);
    let prerelease = if pre.is_empty() {
        Vec::new()
    } else {
        pre.split('.').map(str::to_owned).collect()
    };
    ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    }
}

/// True for a version carrying a prerelease part (e.g. `0.27.0-beta.1`).
pub fn is_prerelease(version: &str) -> bool {
    !parse_semver(version).prerelease.is_empty()
}

fn is_numeric_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn compare_identifiers(a: &str, b: &str) -> i8 {
    let an = is_numeric_ident(a);
    let bn = is_numeric_ident(b);
    if an && bn {
        // `Math.sign(Number(a) - Number(b))`: both go through f64, so identifiers past 2^53 compare
        // as the rounded numbers do, and a difference that is NaN (two infinities) is neither 0 nor < 0.
        let diff = a.parse::<f64>().unwrap_or(f64::NAN) - b.parse::<f64>().unwrap_or(f64::NAN);
        return if diff == 0.0 {
            0
        } else if diff < 0.0 {
            -1
        } else {
            1
        };
    }
    // A numeric identifier always ranks below an alphanumeric one.
    if an {
        return -1;
    }
    if bn {
        return 1;
    }
    // JS `a < b` on strings compares UTF-16 code units, not UTF-8 bytes (an astral char sorts below U+E000).
    match a.encode_utf16().cmp(b.encode_utf16()) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Compare two semver strings with prerelease precedence matching TS `src/shared/semver.ts`.
/// Returns -1 (`a < b`), 0 (`a == b`), or 1 (`a > b`); build metadata is ignored.
pub fn compare_semver(a: &str, b: &str) -> i8 {
    let pa = parse_semver(a);
    let pb = parse_semver(b);
    for (x, y) in [(pa.major, pb.major), (pa.minor, pb.minor), (pa.patch, pb.patch)] {
        if x != y {
            return if x < y { -1 } else { 1 };
        }
    }
    // A release outranks every prerelease of the same version.
    if pa.prerelease.is_empty() || pb.prerelease.is_empty() {
        return if pa.prerelease.len() == pb.prerelease.len() {
            0
        } else if pa.prerelease.is_empty() {
            1
        } else {
            -1
        };
    }
    let n = pa.prerelease.len().max(pb.prerelease.len());
    for i in 0..n {
        let Some(x) = pa.prerelease.get(i) else {
            return -1;
        };
        let Some(y) = pb.prerelease.get(i) else {
            return 1;
        };
        let d = compare_identifiers(x, y);
        if d != 0 {
            return d;
        }
    }
    0
}

/// Whether `version` may ever be offered to a machine on `channel` (`src/shared/update-channel.ts`).
pub fn channel_allows(channel: UpdateChannel, version: &str) -> bool {
    channel == UpdateChannel::Beta || !is_prerelease(version)
}

/// Newest version `channel` follows from npm dist-tags, or `None` when none is allowed.
pub fn channel_target(
    channel: UpdateChannel,
    latest: Option<&str>,
    next: Option<&str>,
) -> Option<String> {
    let latest = latest.filter(|v| !v.is_empty() && channel_allows(channel, v));
    if channel == UpdateChannel::Stable {
        return latest.map(str::to_owned);
    }
    let next = next.filter(|v| !v.is_empty());
    match (next, latest) {
        (None, l) => l.map(str::to_owned),
        (Some(n), None) => Some(n.to_owned()),
        (Some(n), Some(l)) => Some(if compare_semver(n, l) > 0 {
            n.to_owned()
        } else {
            l.to_owned()
        }),
    }
}

pub fn read_update_channel_from_db(db: &Connection) -> UpdateChannel {
    settings_store::get(db, "update_channel")
        .ok()
        .flatten()
        .map_or(UpdateChannel::Stable, |v| UpdateChannel::parse_or_default(Some(&v)))
}

/// Read `update_channel` fresh from the database in `home` without creating a DB if absent.
/// Any error or unknown value falls back to `UpdateChannel::Stable`.
pub fn read_update_channel_for_home(home: &Path) -> UpdateChannel {
    let Ok(path) = crate::storage::db_path(home) else {
        return UpdateChannel::Stable;
    };
    if !path.is_file() {
        return UpdateChannel::Stable;
    }
    let Ok(db) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return UpdateChannel::Stable;
    };
    let _ = db.busy_timeout(Duration::from_secs(5));
    read_update_channel_from_db(&db)
}

fn newer_of(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => {
            if compare_semver(&a, &b) < 0 {
                Some(b)
            } else {
                Some(a)
            }
        }
    }
}

fn read_recorded_version(home: &Path) -> Option<String> {
    let raw = fs::read_to_string(home.join("status.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val["availableVersion"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn note_registry_check(failure: Option<&str>) {
    match failure {
        None => {
            if REGISTRY_FAILING.swap(false, Ordering::SeqCst) {
                log_info!("upgrade", "npm registry check succeeded again");
            }
        }
        Some(msg) => {
            if !REGISTRY_FAILING.swap(true, Ordering::SeqCst) {
                log_warn!("upgrade", "npm registry check failed: {msg} — treated as no update until it answers"
                );
            }
        }
    }
}

async fn check_for_update_at(channel: UpdateChannel, url: &str) -> UpdateCheck {
    let reply = match http::send("GET", url, &[], None, FETCH_TIMEOUT_SECS, true).await {
        Ok(r) => r,
        Err(e) => {
            note_registry_check(Some(&e));
            return UpdateCheck {
                available: false,
                current: VERSION,
                latest: None,
                channel,
                not_offered: None,
            };
        }
    };
    // The registry answers 404 until the package's first release: no update, and nothing failed.
    if reply.status == 404 {
        note_registry_check(None);
        return UpdateCheck {
            available: false,
            current: VERSION,
            latest: None,
            channel,
            not_offered: None,
        };
    }
    // Like TS `checkForUpdate`: a non-2xx answer is only named by its status when its body does not
    // parse into dist-tags (a 429/5xx page has no version); a body that does is used as it stands.
    let http_status = (!(200..300).contains(&reply.status)).then_some(reply.status);
    let parsed: Result<Value, String> = serde_json::from_slice::<Value>(&reply.body)
        .map_err(|e| e.to_string())
        .and_then(|val| {
            if val.get("latest").and_then(Value::as_str).is_none() {
                return Err("registry answer has no latest dist-tag".into());
            }
            Ok(val)
        })
        .map_err(|e| http_status.map_or(e, |status| format!("HTTP {status}")));
    match parsed {
        Ok(val) => {
            let latest = channel_target(
                channel,
                val.get("latest").and_then(Value::as_str),
                val.get("next").and_then(Value::as_str),
            );
            let available = latest
                .as_deref()
                .is_some_and(|v| compare_semver(VERSION, v) < 0);
            note_registry_check(None);
            UpdateCheck {
                available,
                current: VERSION,
                latest,
                channel,
                not_offered: None,
            }
        }
        Err(e) => {
            note_registry_check(Some(&e));
            UpdateCheck {
                available: false,
                current: VERSION,
                latest: None,
                channel,
                not_offered: None,
            }
        }
    }
}

/// Why a build with `app/` beside it cannot upgrade itself, and what to do instead. One installed by a package manager
/// in a place `npm_install_for` does not recognise (a project-local install, a custom bun `globalDir`, Windows) sits
/// under a `node_modules`; anything else is a release folder laid out by hand (the platform package's files copied
/// into a folder of their own, as the live ppm-rs is), which no package manager knows about.
fn upgrade_refusal(exe: Option<&Path>, package: &str, version: &str) -> String {
    let dir = exe.and_then(Path::parent);
    let spec = format!("{package}@{version}");
    if dir.is_some_and(|d| d.components().any(|c| c.as_os_str() == "node_modules")) {
        return format!(
            "This PPM was installed by a package manager in a place it cannot update itself: update it with the one \
             that installed it, e.g. `npm install -g {spec}`, `pnpm add -g {spec}` or `bun install -g {spec}`"
        );
    }
    let dir = dir.map_or_else(|| "its folder".to_owned(), |d| d.display().to_string());
    format!(
        "This PPM runs from a release folder ({dir}), not from an npm install, so it cannot upgrade itself: replace \
         the whole release folder with the v{version} release and restart PPM, or install it with \
         `npm install -g {spec}` and run that `ppm` instead"
    )
}

/// `word` as one shell word: as it is when it needs no quoting, else in single quotes.
fn shell_word(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c)) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// How long the package manager may take to install a release (TS waits without a limit).
const NPM_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

/// A global install of this build by a package manager, read from where its binary sits. Measured with npm 11 and
/// bun 1.3.11 (tests/packaging/npm-upgrade-in-app.sh):
/// - `npm install -g`: `<prefix>/lib/node_modules/<NPM_PACKAGE>/node_modules/<NPM_PACKAGE>-<platform>/ppm`;
/// - `bun install -g`: `<BUN_INSTALL>/install/global/node_modules/<NPM_PACKAGE>-<platform>/ppm`.
///
/// Both replace the platform package's folder while its binary runs (the old one stays mapped), and the new binary
/// lands at the same path, so the supervisor's self-replace starts the new release. On Windows npm keeps no `lib`
/// (`<prefix>\node_modules\…`, with its `ppm.cmd` in `<prefix>`), and neither manager can replace a folder whose
/// `ppm.exe` runs, so the install runs once PPM has stopped (`ops::pm_upgrade`). Anything else (a project-local
/// install, a custom bun `globalDir`) is not recognised, and the upgrade is refused with the command to run instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NpmInstall {
    Npm { prefix: PathBuf },
    Bun { root: PathBuf },
}

impl NpmInstall {
    /// TS's `installMethod` for the same install (`getInstallMethod`).
    pub(crate) fn method(&self) -> &'static str {
        match self {
            NpmInstall::Npm { .. } => "npm",
            NpmInstall::Bun { .. } => "bun",
        }
    }

    /// The command that installs `spec` over this install, as TS's `buildUpgradeCommand` does, but pinned to the
    /// same location: npm to the same `--prefix`, bun to the same `BUN_INSTALL`, so a second npm or bun found on
    /// `PATH` cannot install somewhere else and leave this one as it is. The package manager is the one beside the
    /// install when there is one, because an autostart unit's `PATH` often lacks it. Program, arguments, environment.
    pub(crate) fn command(&self, spec: &str) -> (PathBuf, Vec<String>, Vec<(String, String)>) {
        match self {
            NpmInstall::Npm { prefix } => {
                let (bin, npm) = if cfg!(windows) {
                    // A Node install keeps `npm.cmd` beside `node.exe` (`Program Files\nodejs`), not in the global prefix,
                    // and a bare `npm` would only find an `npm.exe` there is none of.
                    let npm = windows_npm_cmd(prefix, std::env::var_os("PATH").as_deref())
                        .unwrap_or_else(|| PathBuf::from("npm.cmd"));
                    (npm.parent().map(Path::to_path_buf).unwrap_or_else(|| prefix.clone()), npm)
                } else {
                    let bin = prefix.join("bin");
                    let npm = Some(bin.join("npm")).filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("npm"));
                    (bin, npm)
                };
                // npm starts with `#!/usr/bin/env node`: the node of the same prefix comes first.
                let path = std::env::var_os("PATH").unwrap_or_default();
                let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let args = ["install", "-g", "--prefix"]
                    .map(String::from)
                    .into_iter()
                    .chain([prefix.to_string_lossy().into_owned(), "--no-audit".into(), "--no-fund".into(), spec.into()])
                    .collect();
                (npm, args, vec![("PATH".into(), path)])
            }
            NpmInstall::Bun { root } => {
                let exe = if cfg!(windows) { "bin/bun.exe" } else { "bin/bun" };
                let bun = Some(root.join(exe)).filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("bun"));
                // `--no-cache`: a cached manifest may not list the version the check just found (TS, same flag).
                let args = ["install", "-g", "--no-cache", spec].map(String::from).to_vec();
                (bun, args, vec![("BUN_INSTALL".into(), root.to_string_lossy().into_owned())])
            }
        }
    }

    /// `command(spec)` with `--force` before the spec: a dev build keeps its release's version, so to the package
    /// manager that release is already installed (`ops/dev_build.rs` rollback).
    pub(crate) fn command_forced(&self, spec: &str) -> (PathBuf, Vec<String>, Vec<(String, String)>) {
        let (program, mut args, env) = self.command(spec);
        let at = args.len() - 1;
        args.insert(at, "--force".into());
        (program, args, env)
    }

    /// `command(spec)` as a person would type it into a shell (bun's `BUN_INSTALL` in front; npm's `PATH` left out).
    pub(crate) fn shown(&self, spec: &str) -> String {
        self.shown_command(self.command(spec))
    }

    /// `command_forced(spec)` as a person would type it.
    pub(crate) fn shown_forced(&self, spec: &str) -> String {
        self.shown_command(self.command_forced(spec))
    }

    fn shown_command(&self, (program, args, env): (PathBuf, Vec<String>, Vec<(String, String)>)) -> String {
        let prefix = match self {
            NpmInstall::Npm { .. } => Vec::new(),
            NpmInstall::Bun { .. } => env.iter().map(|(k, v)| format!("{k}={}", shell_word(v))).collect(),
        };
        // As on unix (`<prefix>/bin/npm` when the prefix has its own, else `npm`): on Windows an `npm.cmd` found on PATH,
        // beside Node rather than in the prefix, is shown as the `npm` a person types.
        let program = match self {
            NpmInstall::Npm { prefix } if cfg!(windows) && program.parent() != Some(prefix.as_path()) => "npm".to_owned(),
            _ => program.to_string_lossy().into_owned(),
        };
        prefix
            .into_iter()
            .chain(std::iter::once(shell_word(&program)))
            .chain(args.iter().map(|a| shell_word(a)))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Windows: the `npm.cmd` to run for an install in `prefix`: the prefix's own when it has one (a Node installed into
/// it), else the first `npm.cmd` on `path` (beside `node.exe`).
fn windows_npm_cmd(prefix: &Path, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::iter::once(prefix.to_path_buf())
        .chain(path.map(|p| std::env::split_paths(p).collect::<Vec<_>>()).unwrap_or_default())
        .map(|dir| dir.join("npm.cmd"))
        .find(|p| p.is_file())
}

/// The install `exe` (this binary) belongs to, if a package manager made it; `platform` is npm's name for this
/// machine (`npm_platform`).
pub(crate) fn npm_install_for(exe: &Path, package: &str, platform: &str) -> Option<NpmInstall> {
    npm_install_for_os(exe, package, platform, cfg!(windows))
}

/// The `ppm` launcher `npm install -g` writes into its prefix (`BIN_NAME` in scripts/npm-packages.ts).
fn npm_launcher(prefix: &Path) -> PathBuf {
    prefix.join("bin").join("ppm")
}

fn npm_install_for_os(exe: &Path, package: &str, platform: &str, windows: bool) -> Option<NpmInstall> {
    npm_install_for_with(exe, package, platform, windows, |p| p.exists())
}

/// `npm_install_for`, with the OS and the file check passed in. On Unix a prefix is npm's only when the `ppm` launcher
/// sits in it (`<prefix>/bin/ppm`; TS `npmPrefixOf`, ppm/258): a project dependency, a yarn global folder or a pnpm
/// store has the same `lib/node_modules/<package>` shape, and installing with npm there would write launchers into a
/// folder npm does not own. Such a copy is refused like any other place PPM cannot update itself.
fn npm_install_for_with(
    exe: &Path,
    package: &str,
    platform: &str,
    windows: bool,
    exists: impl Fn(&Path) -> bool,
) -> Option<NpmInstall> {
    let platform_package = format!("{package}-{platform}");
    let pkg_dir = exe.parent()?;
    if !pkg_dir.ends_with(&platform_package) {
        return None;
    }
    let up = |dir: &Path, n: usize| dir.ancestors().nth(n).map(Path::to_path_buf);
    let modules = up(pkg_dir, Path::new(&platform_package).components().count())?;
    if modules.file_name()? != "node_modules" {
        return None;
    }
    let holder = modules.parent()?;
    if holder.ends_with("install/global") {
        return Some(NpmInstall::Bun { root: up(holder, 2)? });
    }
    if holder.ends_with(package) {
        let global = up(holder, Path::new(package).components().count())?;
        if !windows && global.ends_with("lib/node_modules") {
            let prefix = up(&global, 2)?;
            return exists(&npm_launcher(&prefix)).then_some(NpmInstall::Npm { prefix });
        }
        // Windows npm: `<prefix>\node_modules`, and only a prefix holding npm's `ppm.cmd` launcher is a global one.
        let prefix = up(&global, 1)?;
        if windows && global.file_name()? == "node_modules" && prefix.join("ppm.cmd").is_file() {
            return Some(NpmInstall::Npm { prefix });
        }
    }
    None
}

/// The install this running binary belongs to.
fn this_npm_install(package: &str) -> Option<(NpmInstall, PathBuf)> {
    let exe = EXEC_PATH.get().cloned().or_else(|| std::env::current_exe().ok())?;
    let install = npm_install_for(&exe, package, npm_platform().ok()?)?;
    Some((install, exe))
}

/// The version in the platform package's `package.json` beside `exe`.
pub(crate) fn installed_platform_version(exe: &Path) -> Option<String> {
    let raw = fs::read(exe.parent()?.join("package.json")).ok()?;
    let manifest: Value = serde_json::from_slice(&raw).ok()?;
    manifest["version"].as_str().map(str::to_owned)
}

/// `upgrade_npm_install` for the Windows helper (`pm_upgrade`), which runs it once PPM has stopped.
pub(crate) async fn install_with(install: &NpmInstall, exe: &Path, package: &str, version: &str) -> Result<(), String> {
    upgrade_npm_install(install, exe, package, version).await
}

/// Installs `package@version` over `install` with its own package manager, then checks that the platform package
/// beside `exe` is that version: `bun install -g` exits 0 when it skips a package whose `os` leaves this system out
/// (tests/packaging/npm-main-os-refusal.sh), which would otherwise read as a success that restarts into the same
/// release.
async fn upgrade_npm_install(install: &NpmInstall, exe: &Path, package: &str, version: &str) -> Result<(), String> {
    upgrade_npm_install_within(install, exe, package, version, NPM_INSTALL_TIMEOUT).await
}

async fn upgrade_npm_install_within(
    install: &NpmInstall,
    exe: &Path,
    package: &str,
    version: &str,
    timeout: Duration,
) -> Result<(), String> {
    let spec = format!("{package}@{version}");
    let (program, args, env) = install.command(&spec);
    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&args)
        .envs(env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // A group of its own, so a stop reaches what the package manager started (a lifecycle script) as well, which
    // would otherwise go on writing the install while the person runs the command again.
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd
        .spawn()
        .map_err(|e| {
            log_warn!("upgrade", "Upgrade install via {} could not start {}: {e}", install.method(), program.display());
            format!("Install failed: could not run {}: {e}", program.display())
        })?;
    #[cfg(unix)]
    let group = child.id().and_then(|id| rustix::process::Pid::from_raw(id as i32));
    let out = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        // The whole group is killed, possibly in the middle of writing the install: running the same command again
        // by hand is what puts it right.
        Err(_) => {
            #[cfg(unix)]
            if let Some(group) = group {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            let took = match timeout.as_secs() {
                s if s >= 60 && s % 60 == 0 => format!("{} minutes", s / 60),
                _ => format!("{} ms", timeout.as_millis()),
            };
            return Err(format!(
                "Install failed: {} did not finish in {took} and was stopped, which can leave the install half \
                 written. Run it again by hand: `{}`",
                install.method(),
                install.shown(&spec)
            ));
        }
        Ok(Err(e)) => return Err(format!("Install failed: {e}")),
        Ok(Ok(out)) => out,
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let code = out.status.code().map_or_else(|| "signal".to_owned(), |c| c.to_string());
        // The log gets the whole output (the screen only its end) and the command that ran, so a failure on a
        // machine nobody can look at is still readable afterwards (TS ppm/258).
        log_warn!(
            "upgrade",
            "Upgrade install via {} failed (exit {code}): {} {}\n{}",
            install.method(),
            program.display(),
            args.join(" "),
            stderr.trim_end()
        );
        return Err(describe_install_failure(&code, &stderr, install, &spec));
    }
    match installed_platform_version(exe) {
        Some(found) if found == version => {
            log_info!(
                "upgrade",
                "Upgrade installed via {}: v{VERSION} → v{version} in {}ms",
                install.method(),
                started.elapsed().as_millis()
            );
            Ok(())
        }
        found => Err(format!(
            "{} install exited 0 but {} is {} — nothing was upgraded",
            install.method(),
            exe.parent().unwrap_or(exe).display(),
            found.map_or_else(|| "missing".to_owned(), |v| format!("still v{v}"))
        )),
    }
}

/// What the person is told when the install fails (TS `describeInstallFailure`): the end of the package manager's
/// output (warnings come first and push the error out of the head), and for a permission refusal what to run instead.
fn describe_install_failure(code: &str, stderr: &str, install: &NpmInstall, spec: &str) -> String {
    let stderr_trimmed = stderr.trim();
    // The end of npm's output names the error; its start is progress and warnings.
    let tail: String = stderr_trimmed.chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
    let denied = ["EACCES", "EPERM"].iter().any(|w| {
        stderr.match_indices(w).any(|(i, _)| {
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            !word(stderr[..i].chars().next_back()) && !word(stderr[i + w.len()..].chars().next())
        })
    });
    let hint = if denied {
        let place = match install {
            NpmInstall::Npm { prefix } => prefix,
            NpmInstall::Bun { root } => root,
        };
        format!(
            " — PPM cannot write to {}. Upgrade by hand with `{}`, as the user (or with the rights) that first \
             installed PPM, then restart it.",
            place.display(),
            install.shown(spec)
        )
    } else {
        String::new()
    };
    format!("Install failed (exit {code}): {tail}{hint}")
}

/// The package updates come from, or none while the name is not the project's (`NPM_PACKAGE_OWNED`).
fn update_package() -> Option<String> {
    update_package_from(NPM_PACKAGE_OWNED, test_package())
}

#[cfg(feature = "contract-tests")]
fn test_package() -> Option<String> {
    std::env::var(TEST_PACKAGE_ENV).ok()
}

#[cfg(not(feature = "contract-tests"))]
fn test_package() -> Option<String> {
    None
}

fn update_package_from(owned: bool, test_package: Option<String>) -> Option<String> {
    if owned {
        return Some(NPM_PACKAGE.to_owned());
    }
    test_package.filter(|name| !name.is_empty())
}

pub async fn check_for_update(channel: UpdateChannel) -> UpdateCheck {
    let Some(package) = update_package() else {
        return UpdateCheck {
            available: false,
            current: VERSION,
            latest: None,
            channel,
            not_offered: None,
        };
    };
    let mut check = check_for_update_at(channel, &dist_tags_url(&package)).await;
    // A newer version is offered only when this machine can install it (`upgrade_offer`).
    if let Some(version) = check.latest.clone().filter(|_| check.available) {
        if let Err(why) = super::upgrade_offer::installable_here(NPM_REGISTRY, &package, &version).await {
            super::upgrade_offer::note_not_offered(&version, &why);
            check.available = false;
            check.latest = None;
            check.not_offered = Some(why.sentence(&version));
        }
    }
    check
}

/// The registry's dist-tags of `package`; a scoped name's `/` is escaped as npm escapes it (`@hienlh%2fppm`).
fn dist_tags_url(package: &str) -> String {
    format!("{NPM_REGISTRY}/-/package/{}/dist-tags", package.replace('/', "%2f"))
}

async fn get_latest_published_version(force: bool, channel: UpdateChannel) -> Option<String> {
    let cache = VERSION_CACHE.get_or_init(LatestVersionCache::default);
    cache
        .get_with(force, channel, LATEST_VERSION_CACHE_TTL, |ch| async move {
            check_for_update(ch).await.latest
        })
        .await
}

fn resolve_available_from(
    current: &str,
    channel: UpdateChannel,
    latest: Option<String>,
    recorded_raw: Option<String>,
) -> Option<String> {
    // The supervisor's record was taken for whichever channel was set at the time, so a machine
    // just moved back to stable may still hold a beta there: never let that through.
    let recorded = recorded_raw.filter(|v| channel_allows(channel, v));
    let candidate = newer_of(latest, recorded);
    candidate.filter(|c| channel_allows(channel, c) && compare_semver(current, c) < 0)
}

async fn status(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let force = q.get("refresh").is_some_and(|v| v == "1");
    let channel = api::db(s.clone(), |db| Ok(read_update_channel_from_db(db)))
        .await
        .unwrap_or(UpdateChannel::Stable);
    let latest = get_latest_published_version(force, channel).await;
    let recorded = read_recorded_version(&s.home);
    let available = resolve_available_from(VERSION, channel, latest, recorded);
    ok(json!({
        "currentVersion": VERSION,
        "availableVersion": available,
        "installMethod": this_npm_install(NPM_PACKAGE).map_or("binary", |(install, _)| install.method()),
        "channel": channel.as_str(),
        // Set only on a build installed by `ppm upgrade --from-local`: which commit runs.
        "devBuild": RUNNING_DEV_BUILD.get().cloned().flatten(),
    }))
}

async fn set_channel_with<F, Fut>(s: Server, raw: Bytes, fetch_latest: F) -> Response
where
    F: FnOnce(UpdateChannel) -> Fut,
    Fut: Future<Output = Option<String>>,
{
    let body = serde_json::from_slice::<Value>(&raw).unwrap_or_else(|_| json!({}));
    let Some(channel) = body.get("channel").and_then(UpdateChannel::parse_strict) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("channel must be one of: {}", UPDATE_CHANNELS.join(", ")),
            })),
        )
            .into_response();
    };
    if let Err(e) = api::db(s.clone(), move |db| {
        settings_store::put(db, "update_channel", &json!(channel.as_str()))?;
        Ok(())
    })
    .await
    {
        return e.into_response();
    }
    log_info!("upgrade", "Update channel set to {}", channel.as_str());
    let latest = fetch_latest(channel).await;
    let recorded = read_recorded_version(&s.home);
    let available = resolve_available_from(VERSION, channel, latest, recorded);
    ok(json!({
        "channel": channel.as_str(),
        "availableVersion": available,
    }))
    .into_response()
}

pub(crate) async fn set_channel(State(s): State<Server>, raw: Bytes) -> Response {
    set_channel_with(s, raw, |ch| get_latest_published_version(true, ch)).await
}

/// npm's name for this machine (`process.platform`-`process.arch`), the suffix of its platform package.
pub(crate) fn npm_platform() -> Result<&'static str, String> {
    npm_platform_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn npm_platform_for(os: &str, arch: &str) -> Result<&'static str, String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("linux-x64"),
        ("linux", "aarch64") => Ok("linux-arm64"),
        ("macos", "aarch64") => Ok("darwin-arm64"),
        ("macos", "x86_64") => Ok("darwin-x64"),
        ("windows", "x86_64") => Ok("win32-x64"),
        _ => Err(format!("Unsupported platform for binary upgrade: {os}/{arch}")),
    }
}

/// Checks a downloaded tarball against the registry's `dist.integrity` (Subresource Integrity, `sha512-<base64>`;
/// npm may list several hashes, separated by spaces, and the sha512 one must be there).
pub(crate) fn verify_integrity(file_path: &Path, integrity: &str) -> Result<(), String> {
    use base64::Engine;
    let Some(expected) = integrity.split_whitespace().find_map(|h| h.strip_prefix("sha512-")) else {
        return Err("npm metadata has no sha512 integrity for the release — refusing to upgrade".into());
    };
    let bytes = fs::read(file_path).map_err(|e| e.to_string())?;
    let actual = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&bytes));
    if actual != expected {
        return Err(format!("checksum mismatch: expected sha512-{expected}, got sha512-{actual}"));
    }
    Ok(())
}

pub(crate) fn locate_payload_root(extract_root: &Path, bin_name: &str) -> Result<PathBuf, String> {
    if extract_root.join(bin_name).exists() {
        return Ok(extract_root.to_path_buf());
    }
    if let Ok(entries) = fs::read_dir(extract_root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) && entry.path().join(bin_name).exists() {
                return Ok(entry.path());
            }
        }
    }
    Err(format!(
        "incomplete extract: {bin_name} not found under {}",
        extract_root.display()
    ))
}

pub(crate) fn remove_path_any_checked(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() {
                fs::remove_dir_all(path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))
            } else {
                fs::remove_file(path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed to inspect {}: {e}", path.display())),
    }
}

fn remove_path_any(path: &Path) {
    let _ = remove_path_any_checked(path);
}

fn cleanup_stale_stage_dirs(dir: &Path, keep: Option<&Path>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if keep.is_some_and(|k| k == path) {
                continue;
            }
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".ppm-upgrade-stage-"))
            {
                remove_path_any(&path);
            }
        }
    }
}

/// Create a same-volume backup of `live` at `backup` WITHOUT moving or removing `live`.
/// Uses a hardlink so the existing executable remains live at `live` until a single atomic
/// rename-over; falls back to copying bytes + permissions if hardlinks are unsupported.
fn backup_live_file(live: &Path, backup: &Path) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(live) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to inspect {}: {e}", live.display())),
    };
    if !meta.is_file() {
        return Err(format!(
            "live target is not a regular file: {}",
            live.display()
        ));
    }
    if fs::hard_link(live, backup).is_ok() {
        return Ok(true);
    }
    fs::copy(live, backup).map_err(|e| format!("failed to back up {}: {e}", live.display()))?;
    fs::set_permissions(backup, meta.permissions()).map_err(|e| {
        format!(
            "failed to preserve backup permissions for {}: {e}",
            live.display()
        )
    })?;
    Ok(true)
}

fn stage_executable(src: &Path, dst: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("payload {label} unavailable: {e}"))?;
    if !meta.is_file() {
        return Err(format!("payload {label} must be a regular file"));
    }
    if meta.len() == 0 {
        return Err(format!("payload {label} is empty"));
    }
    fs::copy(src, dst).map_err(|e| format!("failed to stage {label}: {e}"))?;
    crate::platform::set_path_mode_unix_or_writable(dst, 0o755)
        .map_err(|e| format!("failed to stage {label} permissions: {e}"))?;
    Ok(())
}

fn copy_dir_staged(src: &Path, dst: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("payload web directory unavailable: {e}"))?;
    if !meta.is_dir() {
        return Err("payload web entry must be a directory".into());
    }
    fs::create_dir_all(dst)
        .map_err(|e| format!("failed to create staged web dir {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src)
        .map_err(|e| format!("failed to read payload web dir {}: {e}", src.display()))?
    {
        let entry = entry.map_err(|e| format!("failed to list payload web dir: {e}"))?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        let child_meta = fs::symlink_metadata(&child_src)
            .map_err(|e| format!("failed to inspect {}: {e}", child_src.display()))?;
        let ft = child_meta.file_type();
        if ft.is_symlink() {
            return Err(format!(
                "payload web entry must not contain symlinks: {}",
                child_src.display()
            ));
        } else if ft.is_dir() {
            copy_dir_staged(&child_src, &child_dst)?;
        } else if ft.is_file() {
            fs::copy(&child_src, &child_dst)
                .map_err(|e| format!("failed to stage web file {}: {e}", child_src.display()))?;
            crate::platform::stage_path_mode_with_min(&child_meta, &child_dst, 0o600).map_err(
                |e| {
                    format!(
                        "failed to stage web file permissions {}: {e}",
                        child_dst.display()
                    )
                },
            )?;
        } else {
            return Err(format!(
                "payload web entry has unsupported file type: {}",
                child_src.display()
            ));
        }
    }
    crate::platform::stage_path_mode_with_min(&meta, dst, 0o700)
        .map_err(|e| format!("failed to stage web dir permissions {}: {e}", dst.display()))?;
    Ok(())
}

fn payload_bin_name(is_windows: bool) -> &'static str {
    if is_windows {
        "ppm.exe"
    } else {
        "ppm"
    }
}

fn payload_walk_name(is_windows: bool) -> &'static str {
    if is_windows {
        "ppm-walk.exe"
    } else {
        "ppm-walk"
    }
}

/// Best-effort recovery and removal of `*.old` artifacts a prior Windows upgrade left beside the
/// binary. Runs at startup; locked or missing files never block boot. No-op off Windows.
///
/// If a prior upgrade died mid-swap after renaming `web/` or `ppm-walk.exe` to `*.old` (before
/// moving the staged replacement into place), the missing live path is restored from its `*.old`
/// backup before removing leftover backups or pruning stale stage directories. Any non-`NotFound`
/// inspection error on either backup or live path (or a failed restore) leaves backups and stage
/// directories intact.
fn cleanup_stale_binary_upgrade_artifacts_with<MetaFn, RenameFn, RemoveFn>(
    exec_path: &Path,
    is_windows: bool,
    mut inspect: MetaFn,
    mut rename_path: RenameFn,
    mut remove_path: RemoveFn,
) where
    MetaFn: FnMut(&Path) -> std::io::Result<()>,
    RenameFn: FnMut(&Path, &Path) -> std::io::Result<()>,
    RemoveFn: FnMut(&Path),
{
    if !is_windows {
        return;
    }
    let mut recover_or_remove = |live: &Path, backup: &Path| -> bool {
        match inspect(backup) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
        match inspect(live) {
            Ok(()) => {
                remove_path(backup);
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => rename_path(backup, live).is_ok(),
            Err(_) => false,
        }
    };

    let old_exec = PathBuf::from(format!("{}{OLD_SUFFIX}", exec_path.display()));
    let mut recovered_all = recover_or_remove(exec_path, &old_exec);
    if let Some(bin_dir) = exec_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        recovered_all &= recover_or_remove(
            &bin_dir.join("ppm.exe"),
            &bin_dir.join(format!("ppm.exe{OLD_SUFFIX}")),
        );
        recovered_all &= recover_or_remove(
            &bin_dir.join("ppm-walk.exe"),
            &bin_dir.join(format!("ppm-walk.exe{OLD_SUFFIX}")),
        );
        recovered_all &= recover_or_remove(
            &bin_dir.join("web"),
            &bin_dir.join(format!("web{OLD_SUFFIX}")),
        );
        if recovered_all {
            cleanup_stale_stage_dirs(bin_dir, None);
        }
    }
}

pub(crate) fn cleanup_stale_binary_upgrade_artifacts(exec_path: &Path, is_windows: bool) {
    cleanup_stale_binary_upgrade_artifacts_with(
        exec_path,
        is_windows,
        |p| fs::symlink_metadata(p).map(|_| ()),
        |from, to| fs::rename(from, to),
        remove_path_any,
    );
}

/// Unpacks an npm tarball (`.tgz`) with the system `tar` (bsdtar on Windows 10 and later).
pub(crate) async fn extract_archive(archive_path: &Path, extract_root: &Path) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new("tar");
    cmd.args(["-xzf"])
        .arg(archive_path)
        .args(["-C"])
        .arg(extract_root)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("extract failed (tar): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let snippet: String = stderr.chars().take(200).collect();
        return Err(format!(
            "extract failed (tar exit {}): {snippet}",
            out.status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

pub(crate) fn swap_binary_and_web(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
) -> Result<(), String> {
    swap_binary_and_web_with(payload_root, exec_path, web_dir, |_| Ok(()))
}

/// Stage and validate every payload file and its permissions on the target volume before touching
/// live files, retain `.old` backups until all replacements succeed, and roll back every step on
/// failure.
pub(crate) fn swap_binary_and_web_with<F>(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
    on_step: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    swap_binary_and_web_for(payload_root, exec_path, web_dir, cfg!(windows), on_step)
}

/// Platform-parameterized implementation of `swap_binary_and_web_with` so cross-platform tests
/// exercise both the Unix atomic-rename-over path and the Windows `.exe` rename-aside path.
pub(crate) fn swap_binary_and_web_for<F>(
    payload_root: &Path,
    exec_path: &Path,
    web_dir: &Path,
    is_windows: bool,
    mut on_step: F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    // 1. Validate target directories and stage all payload files + permissions before touching live files.
    let bin_dir = exec_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "invalid executable path".to_string())?;
    if !bin_dir.is_dir() {
        return Err(format!(
            "target binary directory does not exist: {}",
            bin_dir.display()
        ));
    }
    let web_parent = web_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "invalid web directory path".to_string())?;
    if !web_parent.is_dir() {
        return Err(format!(
            "target web parent directory does not exist: {}",
            web_parent.display()
        ));
    }

    let stage_id = &uuid::Uuid::new_v4().to_string()[..8];
    let bin_stage_dir = bin_dir.join(format!(".ppm-upgrade-stage-{stage_id}"));
    fs::create_dir(&bin_stage_dir)
        .map_err(|e| format!("failed to create binary staging dir: {e}"))?;
    let _bin_stage_cleanup = RemoveDir(bin_stage_dir.clone());

    let (web_stage_root, _web_stage_cleanup) = if web_parent == bin_dir {
        (bin_stage_dir.clone(), None)
    } else {
        let dir = web_parent.join(format!(".ppm-upgrade-stage-{stage_id}"));
        fs::create_dir(&dir).map_err(|e| format!("failed to create web staging dir: {e}"))?;
        (dir.clone(), Some(RemoveDir(dir)))
    };

    let bin_name = payload_bin_name(is_windows);
    let walk_name = payload_walk_name(is_windows);

    let staged_binary = bin_stage_dir.join(bin_name);
    stage_executable(&payload_root.join(bin_name), &staged_binary, "binary")?;

    let staged_web = web_stage_root.join("web");
    copy_dir_staged(&payload_root.join("web"), &staged_web)?;
    let staged_index = staged_web.join("index.html");
    let index_meta = fs::symlink_metadata(&staged_index)
        .map_err(|_| "incomplete extract: web/index.html missing from payload".to_string())?;
    if !index_meta.is_file() {
        return Err("payload web/index.html must be a regular file".into());
    }
    if index_meta.len() == 0 {
        return Err("payload web/index.html is empty".into());
    }

    let src_walk = payload_root.join(walk_name);
    let staged_walk = bin_stage_dir.join(walk_name);
    let has_new_walk = match fs::symlink_metadata(&src_walk) {
        Ok(_) => {
            stage_executable(&src_walk, &staged_walk, walk_name)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("payload {walk_name} check failed: {e}")),
    };

    let walk_path = bin_dir.join(walk_name);
    let old_web = PathBuf::from(format!("{}{OLD_SUFFIX}", web_dir.display()));
    let old_walk = PathBuf::from(format!("{}{OLD_SUFFIX}", walk_path.display()));
    let old_bin = PathBuf::from(format!("{}{OLD_SUFFIX}", exec_path.display()));
    remove_path_any_checked(&old_web)?;
    if has_new_walk {
        remove_path_any_checked(&old_walk)?;
    }
    remove_path_any_checked(&old_bin)?;

    let mut had_web = false;
    let mut web_moved_in = false;
    let mut had_walk = false;
    let mut walk_moved_in = false;
    let mut had_bin = false;
    let mut bin_moved_in = false;

    let rollback = |had_web: bool,
                    web_moved_in: bool,
                    had_walk: bool,
                    walk_moved_in: bool,
                    had_bin: bool,
                    bin_moved_in: bool| {
        if is_windows {
            // Windows renames running `.exe` files aside to `.old` before moving the new file in,
            // so rollback must clear any newly moved-in binary and restore `.old` back to live path.
            if bin_moved_in && fs::rename(exec_path, &staged_binary).is_err() {
                remove_path_any(exec_path);
            }
            if had_bin
                && fs::symlink_metadata(&old_bin).is_ok()
                && fs::symlink_metadata(exec_path).is_err()
            {
                let _ = fs::rename(&old_bin, exec_path);
            }

            if walk_moved_in && fs::rename(&walk_path, &staged_walk).is_err() {
                remove_path_any(&walk_path);
            }
            if had_walk
                && fs::symlink_metadata(&old_walk).is_ok()
                && fs::symlink_metadata(&walk_path).is_err()
            {
                let _ = fs::rename(&old_walk, &walk_path);
            }
        } else {
            if bin_moved_in {
                if had_bin && fs::symlink_metadata(&old_bin).is_ok() {
                    // Single atomic rename-over restores original inode with zero absent window.
                    let _ = fs::rename(&old_bin, exec_path);
                } else {
                    remove_path_any(exec_path);
                }
            } else if had_bin {
                remove_path_any(&old_bin);
            }

            if walk_moved_in {
                if had_walk && fs::symlink_metadata(&old_walk).is_ok() {
                    let _ = fs::rename(&old_walk, &walk_path);
                } else {
                    remove_path_any(&walk_path);
                }
            } else if had_walk {
                remove_path_any(&old_walk);
            }
        }

        if web_moved_in && fs::rename(web_dir, &staged_web).is_err() {
            remove_path_any(web_dir);
        }
        if had_web
            && fs::symlink_metadata(&old_web).is_ok()
            && fs::symlink_metadata(web_dir).is_err()
        {
            let _ = fs::rename(&old_web, web_dir);
        }
    };

    if is_windows {
        // Validate live executables before touching any live path.
        if let Ok(meta) = fs::symlink_metadata(exec_path) {
            if !meta.is_file() {
                return Err(format!(
                    "live target is not a regular file: {}",
                    exec_path.display()
                ));
            }
        }
        if has_new_walk {
            if let Ok(meta) = fs::symlink_metadata(&walk_path) {
                if !meta.is_file() {
                    return Err(format!(
                        "live target is not a regular file: {}",
                        walk_path.display()
                    ));
                }
            }
        }
    } else {
        // Create same-volume hardlink backups of live executables while keeping both at their live
        // paths; process death before atomic rename-over leaves the existing executable intact.
        had_bin = backup_live_file(exec_path, &old_bin)?;
        if has_new_walk {
            match backup_live_file(&walk_path, &old_walk) {
                Ok(existed) => had_walk = existed,
                Err(e) => {
                    rollback(
                        had_web,
                        web_moved_in,
                        had_walk,
                        walk_moved_in,
                        had_bin,
                        bin_moved_in,
                    );
                    return Err(e);
                }
            }
        }
    }

    if let Err(e) = on_step("stage") {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }

    // 2. Swap web/, keeping old_web backup until commit.
    if fs::symlink_metadata(web_dir).is_ok() {
        if let Err(e) = fs::rename(web_dir, &old_web) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(format!("failed to back up web/: {e}"));
        }
        had_web = true;
    }
    if let Err(e) = on_step("web").and_then(|()| {
        fs::rename(&staged_web, web_dir).map_err(|e| format!("failed to replace web/: {e}"))
    }) {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }
    web_moved_in = true;

    // 3. Swap optional ppm-walk[.exe]. On Windows a running `.exe` cannot be overwritten in place,
    //    so rename the live helper aside to `.old` first and restore it if move-in fails.
    if has_new_walk {
        if is_windows && fs::symlink_metadata(&walk_path).is_ok() {
            if let Err(e) = fs::rename(&walk_path, &old_walk) {
                rollback(
                    had_web,
                    web_moved_in,
                    had_walk,
                    walk_moved_in,
                    had_bin,
                    bin_moved_in,
                );
                return Err(format!("failed to move aside {walk_name}: {e}"));
            }
            had_walk = true;
        }
        if let Err(e) = on_step("walk").and_then(|()| {
            fs::rename(&staged_walk, &walk_path)
                .map_err(|e| format!("failed to replace {walk_name}: {e}"))
        }) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(e);
        }
        walk_moved_in = true;
    }

    // 4. Swap main binary. On Unix, single atomic rename-over keeps exec_path live throughout.
    //    On Windows, rename the running `.exe` aside to `.old` first, then move the staged `.exe`
    //    into place (restoring `.old` on failure so the install is never left without a binary).
    if is_windows && fs::symlink_metadata(exec_path).is_ok() {
        if let Err(e) = fs::rename(exec_path, &old_bin) {
            rollback(
                had_web,
                web_moved_in,
                had_walk,
                walk_moved_in,
                had_bin,
                bin_moved_in,
            );
            return Err(format!("failed to move aside binary: {e}"));
        }
        had_bin = true;
    }
    if let Err(e) = on_step("binary").and_then(|()| {
        fs::rename(&staged_binary, exec_path)
            .map_err(|e| format!("failed to replace binary: {e}"))
    }) {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }
    bin_moved_in = true;

    if let Err(e) = on_step("commit") {
        rollback(
            had_web,
            web_moved_in,
            had_walk,
            walk_moved_in,
            had_bin,
            bin_moved_in,
        );
        return Err(e);
    }

    // 5. Commit succeeded: remove retained backups and stale stage dirs.
    //    On Windows, `old_bin` and `old_walk` may still be locked by the running process, so they
    //    stay in place and are cleaned on next boot by `cleanup_stale_binary_upgrade_artifacts`.
    if !is_windows {
        remove_path_any(&old_bin);
        if has_new_walk {
            remove_path_any(&old_walk);
        }
    }
    remove_path_any(&old_web);
    cleanup_stale_stage_dirs(bin_dir, Some(&bin_stage_dir));
    if web_parent != bin_dir {
        cleanup_stale_stage_dirs(web_parent, Some(&web_stage_root));
    }
    Ok(())
}

struct ResetFlag;
impl Drop for ResetFlag {
    fn drop(&mut self) {
        UPGRADE_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

struct RemoveDir(PathBuf);
impl Drop for RemoveDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) async fn apply_binary_upgrade(home: &Path, channel: UpdateChannel) -> Result<String, String> {
    let Some(package) = update_package() else {
        return Err(UPDATES_OFF.into());
    };
    let check = check_for_update(channel).await;
    let Some(new_version) = check.latest.filter(|_| check.available) else {
        return Err(check.not_offered.unwrap_or_else(|| "Already on latest version".into()));
    };
    // npm owns an npm install: swapping the binary and web/ here would leave its app/ (the extension host and the
    // converters) on the old version, so the package manager that made it installs the release, as TS does.
    if crate::app_files::installed_app_dir().is_some() {
        let Some((install, exe)) = this_npm_install(&package) else {
            let exe = EXEC_PATH.get().cloned().or_else(|| std::env::current_exe().ok());
            // A release folder of its own (a 0.27 binary install after its upgrade, HIEN-PC's ppm-rs): the release is
            // staged beside it here and swapped in by the supervisor once the server has stopped (`release_upgrade`).
            if let Some(dir) = exe.as_deref().and_then(super::release_upgrade::release_folder) {
                let platform_package = format!("{package}-{}", npm_platform()?);
                super::release_upgrade::stage(&dir, home, &platform_package, &new_version).await?;
                return Ok(new_version);
            }
            return Err(upgrade_refusal(exe.as_deref(), &package, &new_version));
        };
        // Windows: the package manager cannot replace the running `ppm.exe`'s folder; the supervisor hands the install to
        // a helper once PPM has stopped (`pm_upgrade`).
        if cfg!(windows) {
            super::pm_upgrade::write_pending(home, &install, &exe, &package, VERSION, &new_version)?;
            return Ok(new_version);
        }
        upgrade_npm_install(&install, &exe, &package, &new_version).await?;
        // A release installed over a dev build leaves the dev channel: its record and laid-out builds are stale.
        super::dev_build::leave_dev_channel(home);
        return Ok(new_version);
    }
    // The platform package's metadata names its tarball and the tarball's integrity.
    let platform_package = format!("{package}-{}", npm_platform()?);
    let meta_url = format!("{NPM_REGISTRY}/{}/{new_version}", platform_package.replace('/', "%2f"));
    let meta_reply = http::send("GET", &meta_url, &[], None, FETCH_TIMEOUT_SECS, true).await?;
    if meta_reply.status == 404 {
        return Err(format!(
            "Release {platform_package}@{new_version} not yet available on npm — try again shortly"
        ));
    }
    if !(200..300).contains(&meta_reply.status) {
        return Err(format!("npm metadata for {platform_package}@{new_version}: HTTP {}", meta_reply.status));
    }
    let meta: Value = serde_json::from_slice(&meta_reply.body)
        .map_err(|e| format!("npm metadata for {platform_package}@{new_version}: {e}"))?;
    if meta["name"].as_str() != Some(platform_package.as_str()) || meta["version"].as_str() != Some(new_version.as_str()) {
        return Err(format!("npm metadata does not describe {platform_package}@{new_version} — refusing to upgrade"));
    }
    let Some(tarball_url) = meta["dist"]["tarball"].as_str() else {
        return Err("npm metadata has no tarball for the release — refusing to upgrade".into());
    };
    if !tarball_url.starts_with(&format!("{NPM_REGISTRY}/")) {
        return Err(format!("npm tarball is outside {NPM_REGISTRY} — refusing to upgrade"));
    }
    let integrity = meta["dist"]["integrity"].as_str().unwrap_or_default().to_owned();

    let tmp_dir = home.join(format!(".upgrade-tmp-{}", &uuid::Uuid::new_v4().to_string()[..8]));
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let _cleanup = RemoveDir(tmp_dir.clone());

    let archive_path = tmp_dir.join("package.tgz");
    let archive_reply = http::send_capped(
        "GET",
        tarball_url,
        &[],
        None,
        ARCHIVE_TIMEOUT_SECS,
        true,
        ARCHIVE_MAX_BYTES,
    )
    .await?;
    if !(200..300).contains(&archive_reply.status) {
        return Err(format!("download failed: HTTP {}", archive_reply.status));
    }
    fs::write(&archive_path, &archive_reply.body).map_err(|e| e.to_string())?;
    verify_integrity(&archive_path, &integrity)?;

    let extract_root = tmp_dir.join("x");
    fs::create_dir_all(&extract_root).map_err(|e| e.to_string())?;
    extract_archive(&archive_path, &extract_root).await?;

    // An npm tarball holds everything under `package/`, which `locate_payload_root` looks into.
    let payload_root = locate_payload_root(&extract_root, payload_bin_name(cfg!(windows)))?;
    if !payload_root.join("web").exists() {
        return Err("incomplete extract: web/ missing from payload".into());
    }

    let exec_path = match EXEC_PATH.get() {
        Some(p) => p.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let web_dir = exec_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("web");
    swap_binary_and_web(&payload_root, &exec_path, &web_dir)?;
    Ok(new_version)
}

pub(crate) fn parse_supervisor_pid(data: &Value) -> Result<crate::platform::ProcessId, String> {
    match data.get("supervisorPid") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Err("No supervisor PID".into()),
        Some(Value::String(s)) if s.is_empty() => Err("No supervisor PID".into()),
        Some(Value::Number(n)) if n.as_i64() == Some(0) || n.as_u64() == Some(0) => {
            Err("No supervisor PID".into())
        }
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(crate::platform::ProcessId::from_i64)
            .ok_or_else(|| "Invalid supervisor PID".to_string()),
        _ => Err("Invalid supervisor PID".into()),
    }
}

pub(crate) fn signal_supervisor_upgrade(home: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(home.join("status.json")).map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let pid = parse_supervisor_pid(&data)?;
    if !crate::platform::pid_is_alive(pid) {
        return Err("No such process".into());
    }
    #[cfg(unix)]
    {
        crate::platform::signal_usr1(pid).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    {
        // Windows supervisor polls `.supervisor-cmd` every 1 s (matching TS `upgrade.service.ts`).
        if !crate::network::supervisor_state::write_cmd(home, "upgrade") {
            return Err("Supervisor is busy with another command".into());
        }
    }
    Ok(())
}

async fn apply(State(s): State<Server>) -> Response {
    if UPGRADE_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": "Upgrade already in progress"})),
        )
            .into_response();
    }
    let _reset = ResetFlag;
    let channel = api::db(s.clone(), |db| Ok(read_update_channel_from_db(db)))
        .await
        .unwrap_or(UpdateChannel::Stable);
    let new_version = match apply_binary_upgrade(&s.home, channel).await {
        Ok(v) => v,
        Err(msg) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": msg})),
            )
                .into_response();
        }
    };
    match signal_supervisor_upgrade(&s.home) {
        Ok(()) => ok(json!({
            "success": true,
            "newVersion": new_version,
            "restart": true,
        }))
        .into_response(),
        // Only the supervisor applies a staged release folder or a pending Windows install: with no supervisor told,
        // nothing changed, and a stage left behind would be applied by some later restart instead.
        Err(err) if undo_pending_upgrade(&s.home) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("The supervisor could not be told ({err}); nothing was changed") })),
        )
            .into_response(),
        Err(err) => ok(json!({
            "success": true,
            "newVersion": new_version,
            "restart": false,
            "message": format!("Upgraded to v{new_version}. Restart manually: ppm restart (signal failed: {err})"),
        }))
        .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_crate_version_and_package_json_says_the_same() {
        let package: Value =
            serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../package.json"))).unwrap();
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(package["version"], VERSION);
    }

    /// TS stays on 0.27.x (bug fixes only) and the Rust build is 0.28, both under `@hienlh/ppm`: no TS release on
    /// either dist-tag (latest 0.26.52 when the line was set, the 0.27.x still to come, `next` on 0.27.0-beta.N) is
    /// offered over this build, while a later Rust beta is offered on beta only and 0.28.0 on both.
    #[test]
    fn neither_channel_offers_a_ts_release() {
        assert!(VERSION.starts_with("0.28."), "the Rust build is the 0.28 line, got {VERSION}");
        let ts_tags = [("0.26.52", "0.27.0-beta.2"), ("0.27.0", "0.27.1-beta.3"), ("0.27.99", "0.27.100-beta.9")];
        for (latest, next) in ts_tags {
            for channel in [UpdateChannel::Stable, UpdateChannel::Beta] {
                let target = channel_target(channel, Some(latest), Some(next)).unwrap();
                assert!(compare_semver(&target, VERSION) < 0, "{channel:?} offered {target} over {VERSION}");
            }
        }
        // A beta past whatever this build is: the test must not depend on the version being a beta itself.
        let later_beta = "99.0.0-beta.1";
        assert!(compare_semver(later_beta, VERSION) > 0);
        assert_eq!(channel_target(UpdateChannel::Beta, Some("0.27.5"), Some(later_beta)).as_deref(), Some(later_beta));
        assert_eq!(channel_target(UpdateChannel::Stable, Some("0.27.5"), Some(later_beta)).as_deref(), Some("0.27.5"));
        let target = channel_target(UpdateChannel::Beta, Some("0.28.0"), Some(later_beta)).unwrap();
        assert!(compare_semver(&target, VERSION) > 0);
    }

    #[test]
    fn semver_prerelease_precedence_and_channel_rules_match_ts_76b70b9d1() {
        assert_eq!(compare_semver("0.26.48", "0.26.48"), 0);
        assert_eq!(compare_semver("v0.26.48+build.9", "0.26.48"), 0);
        assert_eq!(compare_semver("0.26.48-beta.1", "0.26.48"), -1);
        assert_eq!(compare_semver("0.26.48", "0.26.48-beta.1"), 1);
        assert_eq!(compare_semver("0.27.0-beta.1", "0.27.0-beta.2"), -1);
        assert_eq!(compare_semver("0.27.0-beta.2", "0.27.0-beta.10"), -1);
        assert_eq!(compare_semver("0.27.0-beta.10", "0.27.0"), -1);
        assert_eq!(compare_semver("0.27.0-1", "0.27.0-alpha"), -1);
        assert_eq!(compare_semver("0.27.0-beta", "0.27.0-beta.1"), -1);
        assert_eq!(compare_semver("0.26.48", "0.26.49"), -1);
        assert_eq!(compare_semver("0.26.48", "0.27.0-beta.1"), -1);
        assert_eq!(compare_semver("0.26.48", "0.26.47"), 1);
        assert_eq!(compare_semver("1.0.0", "0.99.99"), 1);
        // Numbers past 2^53 compare as JS Numbers do (pinned `compareSemver` in 76b70b9d1 answers 0 here).
        assert_eq!(
            compare_semver("1.0.0-beta.9007199254740993", "1.0.0-beta.9007199254740992"),
            0
        );
        assert_eq!(
            compare_semver("1.0.0-beta.9007199254740994", "1.0.0-beta.9007199254740992"),
            1
        );
        // Two identifiers beyond f64's range subtract to NaN, which TS ranks as greater (`d < 0 ? -1 : 1`).
        let huge = "9".repeat(400);
        assert_eq!(compare_semver(&format!("1.0.0-{huge}"), &format!("1.0.0-{huge}")), 1);
        // A core part past i64::MAX is a real number in JS, not 0; one past f64's range is 0.
        assert_eq!(compare_semver("99999999999999999999.0.0", "1.0.0"), 1);
        assert_eq!(compare_semver("99999999999999999999.0.0", "99999999999999999998.0.0"), 0);
        assert_eq!(compare_semver(&format!("{huge}.0.0"), "0.0.0"), 0);
        assert_eq!(compare_semver("\u{feff}v1.2.3\u{a0}", "1.2.3"), 0);
        // Non-numeric identifiers order by UTF-16 units: U+1F600 (a surrogate pair) is below U+E000.
        assert_eq!(compare_semver("1.0.0-\u{1F600}", "1.0.0-\u{E000}"), -1);
        assert_eq!(compare_semver("1.0.0-\u{E000}", "1.0.0-\u{1F600}"), 1);
        assert!(is_prerelease("0.27.0-beta.1"));
        assert!(!is_prerelease("0.27.0"));
        assert!(!is_prerelease("0.27.0+20261203"));

        // Stable never accepts prereleases even if dist-tag `latest` holds one.
        assert!(!channel_allows(UpdateChannel::Stable, "0.27.0-beta.1"));
        assert!(channel_allows(UpdateChannel::Stable, "0.27.0"));
        assert!(channel_allows(UpdateChannel::Beta, "0.27.0-beta.1"));
        assert_eq!(
            channel_target(UpdateChannel::Stable, Some("0.26.51"), Some("0.27.0-beta.2")).as_deref(),
            Some("0.26.51")
        );
        assert_eq!(
            channel_target(UpdateChannel::Stable, Some("0.27.0-beta.1"), Some("0.27.0-beta.2")),
            None
        );
        // Beta prefers `next` while newer than `latest`, else `latest` once stable catches up.
        assert_eq!(
            channel_target(UpdateChannel::Beta, Some("0.26.51"), Some("0.27.0-beta.2")).as_deref(),
            Some("0.27.0-beta.2")
        );
        assert_eq!(
            channel_target(UpdateChannel::Beta, Some("0.27.0"), Some("0.27.0-beta.4")).as_deref(),
            Some("0.27.0")
        );

        // Switching back to stable filters out a stale beta recorded in status.json.
        assert_eq!(
            resolve_available_from(
                "0.26.48",
                UpdateChannel::Stable,
                Some("0.26.48".into()),
                Some("0.27.0-beta.3".into()),
            ),
            None
        );
        assert_eq!(
            resolve_available_from(
                "0.26.48",
                UpdateChannel::Beta,
                Some("0.26.48".into()),
                Some("0.27.0-beta.3".into()),
            )
            .as_deref(),
            Some("0.27.0-beta.3")
        );
    }

    #[tokio::test]
    async fn channel_cache_dist_tags_fetch_and_put_channel_route() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1. Per-channel cache isolation + failure fallback within the same channel only.
        let cache = LatestVersionCache::default();
        let ttl = Duration::from_secs(60);
        assert_eq!(
            cache
                .get_with(false, UpdateChannel::Stable, ttl, |_| async {
                    Some("0.26.51".into())
                })
                .await
                .as_deref(),
            Some("0.26.51")
        );
        // Switching to beta does NOT reuse the cached stable version.
        assert_eq!(
            cache
                .get_with(false, UpdateChannel::Beta, ttl, |_| async {
                    Some("0.27.0-beta.2".into())
                })
                .await
                .as_deref(),
            Some("0.27.0-beta.2")
        );
        // A forced failure on beta keeps the last good beta version; switching back to stable
        // with a failure does NOT inherit beta's version.
        assert_eq!(
            cache
                .get_with(true, UpdateChannel::Beta, ttl, |_| async { None })
                .await
                .as_deref(),
            Some("0.27.0-beta.2")
        );
        assert_eq!(
            cache
                .get_with(true, UpdateChannel::Stable, ttl, |_| async { None })
                .await,
            None
        );

        // 2. Loopback dist-tags registry fetch for both channels.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"latest":"0.26.52","next":"0.27.0-beta.3"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let url = format!("http://{addr}/dist-tags");
        let st_check = check_for_update_at(UpdateChannel::Stable, &url).await;
        assert_eq!(st_check.channel, UpdateChannel::Stable);
        assert_eq!(st_check.latest.as_deref(), Some("0.26.52"));
        assert!(!st_check.available, "the rc ({VERSION}) sorts above npm's dist-tags: {st_check:?}");
        let beta_check = check_for_update_at(UpdateChannel::Beta, &url).await;
        assert_eq!(beta_check.channel, UpdateChannel::Beta);
        assert_eq!(beta_check.latest.as_deref(), Some("0.27.0-beta.3"));
        assert!(!beta_check.available, "the rc ({VERSION}) sorts above npm's dist-tags: {beta_check:?}");
        srv.await.unwrap();

        // 3. PUT /api/upgrade/channel validates, persists, and resolves per channel.
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        // Seed a beta (newer than the rc) in status.json to verify stable filters it out.
        fs::write(
            server.home.join("status.json"),
            r#"{"availableVersion":"0.29.0-beta.9"}"#,
        )
        .unwrap();

        let bad_resp = set_channel_with(
            server.clone(),
            Bytes::from_static(br#"{"channel":"nightly"}"#),
            |_| async { None },
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        let bad_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(bad_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(bad_json["error"], "channel must be one of: stable, beta");

        let ok_beta = set_channel_with(
            server.clone(),
            Bytes::from_static(br#"{"channel":"beta"}"#),
            |_| async { Some("0.29.0-beta.4".into()) },
        )
        .await;
        assert_eq!(ok_beta.status(), StatusCode::OK);
        let ok_beta_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(ok_beta.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ok_beta_json["data"]["channel"], "beta");
        assert_eq!(ok_beta_json["data"]["availableVersion"], "0.29.0-beta.9");
        assert_eq!(read_update_channel_for_home(&server.home), UpdateChannel::Beta);

        let ok_stable = set_channel_with(
            server.clone(),
            Bytes::from_static(br#"{"channel":"stable"}"#),
            |_| async { Some("0.28.1".into()) },
        )
        .await;
        assert_eq!(ok_stable.status(), StatusCode::OK);
        let ok_stable_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(ok_stable.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ok_stable_json["data"]["channel"], "stable");
        assert_eq!(ok_stable_json["data"]["availableVersion"], "0.28.1");
        assert_eq!(read_update_channel_for_home(&server.home), UpdateChannel::Stable);
    }

    #[test]
    fn npm_platform_names_follow_process_platform_and_arch() {
        assert_eq!(npm_platform_for("linux", "x86_64"), Ok("linux-x64"));
        assert_eq!(npm_platform_for("linux", "aarch64"), Ok("linux-arm64"));
        assert_eq!(npm_platform_for("macos", "aarch64"), Ok("darwin-arm64"));
        assert_eq!(npm_platform_for("macos", "x86_64"), Ok("darwin-x64"));
        assert_eq!(npm_platform_for("windows", "x86_64"), Ok("win32-x64"));
        assert!(npm_platform_for("freebsd", "x86_64")
            .unwrap_err()
            .contains("Unsupported platform for binary upgrade: freebsd/x86_64"));
        assert!(npm_platform_for("windows", "aarch64").is_err());
        assert!(npm_platform().is_ok(), "the platforms this build runs on all have a package");
    }

    #[test]
    fn npm_integrity_is_checked_as_sha512_base64() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("package.tgz");
        fs::write(&f, b"hello archive").unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(b"hello archive"));
        let good = format!("sha512-{b64}");
        assert!(verify_integrity(&f, &good).is_ok());
        // npm may list more than one hash; the sha512 one is the one checked.
        assert!(verify_integrity(&f, &format!("sha1-AAAA {good}")).is_ok());
        assert!(verify_integrity(&f, "sha1-AAAA")
            .unwrap_err()
            .contains("no sha512 integrity"));
        assert!(verify_integrity(&f, "")
            .unwrap_err()
            .contains("no sha512 integrity"));
        let other = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(b"other"));
        assert!(verify_integrity(&f, &format!("sha512-{other}"))
            .unwrap_err()
            .contains("checksum mismatch"));
    }

    #[tokio::test]
    async fn a_package_with_no_release_yet_is_no_update_and_no_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"error":"Not found"}"#;
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let url = format!("http://{addr}/-/package/{NPM_PACKAGE}/dist-tags");
        for channel in [UpdateChannel::Stable, UpdateChannel::Beta] {
            let check = check_for_update_at(channel, &url).await;
            assert_eq!(check.channel, channel);
            assert_eq!(check.latest, None);
            assert!(!check.available);
            assert_eq!(check.current, VERSION);
        }
        srv.await.unwrap();
    }

    #[test]
    fn updates_read_the_project_package_once_it_is_published() {
        assert!(NPM_PACKAGE_OWNED, "the publish workflow releases the Rust build under the name (ppm/95 T9)");
        assert_eq!(update_package().as_deref(), Some(NPM_PACKAGE));
        // Before the first release, nothing was read but a contract-test build's fake package.
        assert_eq!(update_package_from(false, None), None);
        assert_eq!(update_package_from(false, Some(String::new())), None);
        assert_eq!(update_package_from(false, Some("fake".into())).as_deref(), Some("fake"));
        // Once the name is owned, the test override can no longer redirect an install.
        assert_eq!(update_package_from(true, Some("fake".into())).as_deref(), Some(NPM_PACKAGE));
        assert_eq!(update_package_from(true, None).as_deref(), Some(NPM_PACKAGE));
    }

    #[test]
    fn an_npm_install_is_updated_by_npm() {
        // A package manager's install PPM cannot update itself (here a project-local one).
        let local = Path::new("/srv/app/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm");
        let by_package_manager = "This PPM was installed by a package manager in a place it cannot update itself: \
             update it with the one that installed it, e.g. `npm install -g @hienlh/ppm@0.28.1`, \
             `pnpm add -g @hienlh/ppm@0.28.1` or `bun install -g @hienlh/ppm@0.28.1`";
        assert_eq!(upgrade_refusal(Some(local), NPM_PACKAGE, "0.28.1"), by_package_manager);
        // pnpm's global store, which is no npm install: the same answer, naming no one package manager.
        let pnpm = Path::new(
            "/home/u/.local/share/pnpm/global/5/.pnpm/@hienlh+ppm-linux-x64@0.28.0/node_modules/@hienlh/ppm-linux-x64/ppm",
        );
        assert_eq!(upgrade_refusal(Some(pnpm), NPM_PACKAGE, "0.28.1"), by_package_manager);
        // A release folder laid out by hand (the live ppm-rs) is not one: it is told so, and how to upgrade it.
        let folder = Path::new("/home/u/.local/share/ppm-rs-release/5fdcdf5f/ppm");
        assert_eq!(
            upgrade_refusal(Some(folder), NPM_PACKAGE, "0.28.1"),
            "This PPM runs from a release folder (/home/u/.local/share/ppm-rs-release/5fdcdf5f), not from an npm \
             install, so it cannot upgrade itself: replace the whole release folder with the v0.28.1 release and \
             restart PPM, or install it with `npm install -g @hienlh/ppm@0.28.1` and run that `ppm` instead"
        );
        // A folder merely named like a package is not under node_modules.
        let named = Path::new("/opt/ppm/@hienlh/ppm-linux-x64/ppm");
        assert!(upgrade_refusal(Some(named), NPM_PACKAGE, "0.28.1").starts_with("This PPM runs from a release folder"));
        // The test binary has no app/ beside it, so the in-place upgrade stays available to a release folder.
        assert!(crate::app_files::installed_app_dir().is_none());
    }

    /// The layouts npm 11 and bun 1.3.11 produced for a global install (tests/packaging/npm-upgrade-in-app.sh).
    #[cfg(unix)]
    #[test]
    fn a_global_npm_or_bun_install_is_recognised_by_where_its_binary_sits() {
        let p = "@hienlh/ppm";
        // `npm install -g` leaves its `ppm` launcher in `<prefix>/bin`; here every one exists.
        let npm_install_for = |exe: &Path, package: &str, platform: &str| npm_install_for_with(exe, package, platform, false, |_| true);
        let npm = Path::new("/usr/local/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm");
        assert_eq!(npm_install_for(npm, p, "linux-x64"), Some(NpmInstall::Npm { prefix: "/usr/local".into() }));
        let nvm = Path::new("/home/u/.nvm/versions/node/v22.1.0/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-darwin-arm64/ppm");
        assert_eq!(
            npm_install_for(nvm, p, "darwin-arm64"),
            Some(NpmInstall::Npm { prefix: "/home/u/.nvm/versions/node/v22.1.0".into() })
        );
        let bun = Path::new("/home/u/.bun/install/global/node_modules/@hienlh/ppm-linux-x64/ppm");
        assert_eq!(npm_install_for(bun, p, "linux-x64"), Some(NpmInstall::Bun { root: "/home/u/.bun".into() }));
        // Unscoped names (the old working name) nest one folder less.
        let plain = Path::new("/opt/n/lib/node_modules/ppm-rs/node_modules/ppm-rs-linux-arm64/ppm");
        assert_eq!(npm_install_for(plain, "ppm-rs", "linux-arm64"), Some(NpmInstall::Npm { prefix: "/opt/n".into() }));

        for other in [
            // another platform's package, a project-local install, a release folder, a checkout
            "/usr/local/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-arm64/ppm",
            "/home/u/app/node_modules/@hienlh/ppm-linux-x64/ppm",
            "/home/u/app/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm",
            "/home/u/.local/share/ppm-rs-release/abc/ppm",
            "/home/u/ppm-rs/target/release/ppm-server",
            "/ppm",
        ] {
            assert_eq!(npm_install_for(Path::new(other), p, "linux-x64"), None, "{other}");
        }
    }

    #[test]
    fn windows_npm_is_the_prefixs_own_else_the_one_beside_node_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (prefix, nodejs) = (tmp.path().join("npm"), tmp.path().join("nodejs"));
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(&nodejs).unwrap();
        let path = std::env::join_paths([tmp.path().join("empty"), nodejs.clone()]).unwrap();
        assert_eq!(windows_npm_cmd(&prefix, Some(&path)), None);
        fs::write(nodejs.join("npm.cmd"), "").unwrap();
        assert_eq!(windows_npm_cmd(&prefix, Some(&path)), Some(nodejs.join("npm.cmd")));
        fs::write(prefix.join("npm.cmd"), "").unwrap();
        assert_eq!(windows_npm_cmd(&prefix, Some(&path)), Some(prefix.join("npm.cmd")));
    }

    /// Windows: npm keeps no `lib` and its `ppm.cmd` sits in the prefix, which is what tells a global install from a
    /// project's `node_modules`; bun's global folder is laid out as elsewhere.
    #[test]
    fn a_windows_npm_or_bun_install_is_recognised_by_its_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("AppData").join("Roaming").join("npm");
        let exe = prefix.join("node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-win32-x64/ppm.exe");
        assert_eq!(npm_install_for_os(&exe, "@hienlh/ppm", "win32-x64", true), None, "no ppm.cmd: not a global prefix");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("ppm.cmd"), "").unwrap();
        assert_eq!(npm_install_for_os(&exe, "@hienlh/ppm", "win32-x64", true), Some(NpmInstall::Npm { prefix: prefix.clone() }));
        assert_eq!(npm_install_for_os(&exe, "@hienlh/ppm", "win32-x64", false), None, "Unix npm needs lib/node_modules");

        let bun_root = tmp.path().join(".bun");
        let bun = bun_root.join("install/global/node_modules/@hienlh/ppm-win32-x64/ppm.exe");
        assert_eq!(npm_install_for_os(&bun, "@hienlh/ppm", "win32-x64", true), Some(NpmInstall::Bun { root: bun_root }));
    }

    /// ppm/258: a prefix is npm's only when its `ppm` launcher is there. A yarn global folder, a pnpm store or a
    /// project dependency has the same `lib/node_modules/<package>` shape but no `<prefix>/bin/ppm` from npm.
    #[cfg(unix)]
    #[test]
    fn a_prefix_is_npms_only_when_the_ppm_launcher_sits_in_it() {
        let exe = Path::new("/home/u/.config/yarn/global/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm");
        let launcher = Path::new("/home/u/.config/yarn/global/bin/ppm");
        assert_eq!(npm_launcher(Path::new("/home/u/.config/yarn/global")), launcher);
        assert_eq!(npm_install_for_with(exe, NPM_PACKAGE, "linux-x64", false, |p| p == launcher), Some(NpmInstall::Npm { prefix: "/home/u/.config/yarn/global".into() }));
        assert_eq!(npm_install_for_with(exe, NPM_PACKAGE, "linux-x64", false, |p| p != launcher), None);
        // A refused one is told it is a package manager's install PPM cannot update itself.
        assert!(upgrade_refusal(Some(exe), NPM_PACKAGE, "0.28.1").starts_with("This PPM was installed by a package manager"));
        // Bun's global folder has no npm prefix and needs no launcher.
        let bun = Path::new("/home/u/.bun/install/global/node_modules/@hienlh/ppm-linux-x64/ppm");
        assert_eq!(npm_install_for_with(bun, NPM_PACKAGE, "linux-x64", false, |_| false), Some(NpmInstall::Bun { root: "/home/u/.bun".into() }));
        // On disk: no launcher, no install; with it, one.
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("prefix");
        let exe = prefix.join("lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64/ppm");
        assert_eq!(npm_install_for(&exe, NPM_PACKAGE, "linux-x64"), None);
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::write(prefix.join("bin/ppm"), "").unwrap();
        assert_eq!(npm_install_for(&exe, NPM_PACKAGE, "linux-x64"), Some(NpmInstall::Npm { prefix }));
    }

    /// ppm/258: the person sees the end of the output, and a permission refusal says what to run instead.
    #[test]
    fn an_install_failure_shows_the_tail_and_for_a_refusal_the_command() {
        // A prefix of our own with no npm in it, so the command shown does not depend on this machine's npm.
        let dir = tempfile::tempdir().unwrap();
        let place = dir.path().to_string_lossy().into_owned();
        let npm = NpmInstall::Npm { prefix: dir.path().into() };
        let spec = "@hienlh/ppm@0.28.1";
        let noisy = format!("{}npm error code E404", "npm warn deprecated something\n".repeat(40));
        let said = describe_install_failure("1", &noisy, &npm, spec);
        assert!(said.starts_with("Install failed (exit 1): ") && said.ends_with("npm error code E404"), "{said}");
        assert_eq!(said.chars().count(), "Install failed (exit 1): ".len() + 300);
        let denied = describe_install_failure("243", "npm error code EACCES\nnpm error syscall mkdir", &npm, spec);
        assert!(denied.starts_with("Install failed (exit 243): npm error code EACCES"), "{denied}");
        assert!(
            denied.ends_with(&format!(
                " — PPM cannot write to {place}. Upgrade by hand with `npm install -g --prefix {place} --no-audit \
                 --no-fund @hienlh/ppm@0.28.1`, as the user (or with the rights) that first installed PPM, then restart it."
            )),
            "{denied}"
        );
        assert!(describe_install_failure("1", "operation not permitted: EPERM", &npm, spec).contains("PPM cannot write to"));
        // Only the whole word counts.
        assert!(!describe_install_failure("1", "EACCESS_DENIED_BY_PROXY", &npm, spec).contains("PPM cannot write"));
        let bun = NpmInstall::Bun { root: "/home/u/.bun".into() };
        assert!(describe_install_failure("1", "EACCES", &bun, spec).contains("PPM cannot write to /home/u/.bun. Upgrade by hand with `BUN_INSTALL=/home/u/.bun bun install -g --no-cache @hienlh/ppm@0.28.1`"));
    }

    #[cfg(unix)]
    #[test]
    fn the_install_command_stays_on_the_same_install() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("prefix");
        let (program, args, env) = NpmInstall::Npm { prefix: prefix.clone() }.command("@hienlh/ppm@0.28.1");
        // No npm beside the install: the one on PATH, still told where to install.
        assert_eq!(program, PathBuf::from("npm"));
        let prefix_s = prefix.to_string_lossy().into_owned();
        assert_eq!(args, ["install", "-g", "--prefix", prefix_s.as_str(), "--no-audit", "--no-fund", "@hienlh/ppm@0.28.1"]);
        assert_eq!(env[0].0, "PATH");
        assert!(env[0].1.starts_with(&format!("{}:", prefix.join("bin").display())), "{}", env[0].1);
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::write(prefix.join("bin/npm"), "").unwrap();
        assert_eq!(NpmInstall::Npm { prefix: prefix.clone() }.command("x").0, prefix.join("bin/npm"));

        let root = dir.path().join(".bun");
        let (program, args, env) = NpmInstall::Bun { root: root.clone() }.command("@hienlh/ppm@0.28.1");
        assert_eq!(program, PathBuf::from("bun"));
        assert_eq!(args, ["install", "-g", "--no-cache", "@hienlh/ppm@0.28.1"]);
        assert_eq!(env, [("BUN_INSTALL".to_owned(), root.to_string_lossy().into_owned())]);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/bun"), "").unwrap();
        assert_eq!(NpmInstall::Bun { root: root.clone() }.command("x").0, root.join("bin/bun"));
    }

    /// A stand-in npm in `<prefix>/bin` that runs `script` (sh) after recording its arguments. It is written through
    /// [`crate::test_fakes::write_fake`], which runs it once untimed: under a full test run macOS's first-run check of a
    /// fresh executable alone outlasted the install limit below, which then stopped the fake before its script started.
    #[cfg(unix)]
    fn fake_npm_install(dir: &Path, script: &str) -> (NpmInstall, PathBuf) {
        let prefix = dir.join("prefix");
        let pkg = prefix.join("lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-linux-x64");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("package.json"), r#"{"name":"@hienlh/ppm-linux-x64","version":"0.28.0"}"#).unwrap();
        fs::write(pkg.join("ppm"), "").unwrap();
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::write(prefix.join("bin/ppm"), "").unwrap();
        let npm = prefix.join("bin/npm");
        let manifest = pkg.join("package.json");
        crate::test_fakes::write_fake(&npm, &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nM='{}'\n{script}\n",
                dir.join("args").display(),
                manifest.display()
            ));
        let exe = pkg.join("ppm");
        assert_eq!(npm_install_for(&exe, "@hienlh/ppm", "linux-x64"), Some(NpmInstall::Npm { prefix: prefix.clone() }));
        (NpmInstall::Npm { prefix }, exe)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_npm_install_upgrades_itself_with_its_own_npm() {
        let dir = tempfile::tempdir().unwrap();
        let (install, exe) = fake_npm_install(
            dir.path(),
            r#"printf '{"name":"@hienlh/ppm-linux-x64","version":"0.28.1"}' > "$M""#,
        );
        upgrade_npm_install(&install, &exe, "@hienlh/ppm", "0.28.1").await.unwrap();
        let args = fs::read_to_string(dir.path().join("args")).unwrap();
        let prefix = dir.path().join("prefix");
        assert_eq!(args, format!("install\n-g\n--prefix\n{}\n--no-audit\n--no-fund\n@hienlh/ppm@0.28.1\n", prefix.display()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_or_skipped_install_is_reported_not_restarted() {
        let dir = tempfile::tempdir().unwrap();
        let (install, exe) = fake_npm_install(dir.path(), "echo 'npm error code EBADPLATFORM' >&2; exit 1");
        let err = upgrade_npm_install(&install, &exe, "@hienlh/ppm", "0.28.1").await.unwrap_err();
        assert_eq!(err, "Install failed (exit 1): npm error code EBADPLATFORM");

        // bun skips a package whose `os` leaves this system out and still exits 0: the version on disk decides.
        let dir = tempfile::tempdir().unwrap();
        let (install, exe) = fake_npm_install(dir.path(), "exit 0");
        let err = upgrade_npm_install(&install, &exe, "@hienlh/ppm", "0.28.1").await.unwrap_err();
        assert_eq!(
            err,
            format!("npm install exited 0 but {} is still v0.28.0 — nothing was upgraded", exe.parent().unwrap().display())
        );
    }

    /// A package manager that runs past the limit is stopped, possibly half-way through writing the install: the
    /// error gives the exact command to run again by hand, pinned to the same install.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_install_that_runs_too_long_is_stopped_with_the_command_to_run_again() {
        let dir = tempfile::tempdir().unwrap();
        // A lifecycle script still running under the package manager: it must not outlive the stop.
        let (install, exe) = fake_npm_install(dir.path(), "sleep 30 & echo $! > \"$M.child\"; wait");
        let started = Instant::now();
        // Long enough for the fake npm to start: macOS checks a freshly written executable on its first run, which
        // measured 300-420 ms on the build Mac (40 ms on the second run), so a 300 ms limit stopped it unstarted.
        let err = upgrade_npm_install_within(&install, &exe, "@hienlh/ppm", "0.28.1", Duration::from_millis(3000))
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(10), "the limit was not kept");
        let prefix = dir.path().join("prefix");
        assert_eq!(
            err,
            format!(
                "Install failed: npm did not finish in 3000 ms and was stopped, which can leave the install half \
                 written. Run it again by hand: `{} install -g --prefix {} --no-audit --no-fund @hienlh/ppm@0.28.1`",
                shell_word(&prefix.join("bin/npm").to_string_lossy()),
                shell_word(&prefix.to_string_lossy())
            )
        );
        assert_eq!(installed_platform_version(&exe).as_deref(), Some("0.28.0"));
        let child = fs::read_to_string(exe.parent().unwrap().join("package.json.child")).unwrap();
        let child = child.trim();
        // Gone, or a zombie waiting for init to reap it: either way no longer running.
        let running = || {
            let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", child]).output().unwrap();
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            !stat.is_empty() && !stat.starts_with('Z')
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!running(), "the package manager's child {child} outlived the stop");
        // The ten-minute limit reads as minutes.
        assert_eq!(NPM_INSTALL_TIMEOUT.as_secs(), 600);
    }

    #[test]
    fn the_command_to_run_again_is_one_a_shell_takes_as_it_is() {
        let bun = NpmInstall::Bun { root: PathBuf::from("/home/u/my bun") };
        assert_eq!(bun.shown("@hienlh/ppm@0.28.1"), "BUN_INSTALL='/home/u/my bun' bun install -g --no-cache @hienlh/ppm@0.28.1");
        let npm = NpmInstall::Npm { prefix: PathBuf::from("/opt/it's") };
        assert_eq!(
            npm.shown("@hienlh/ppm@0.28.1"),
            r"npm install -g --prefix '/opt/it'\''s' --no-audit --no-fund @hienlh/ppm@0.28.1"
        );
    }

    /// The Rust build is released as the package the TS build was (Victor, 2026-12-09): a TS install upgrades onto
    /// it, and the command it installs stays `ppm` (`BIN_NAME` in scripts/npm-packages.ts).
    #[test]
    fn the_updater_reads_the_hienlh_ppm_package() {
        assert_eq!(NPM_PACKAGE, "@hienlh/ppm");
        // The packaging script reads the name from the constant's line in this file.
        let src = include_str!("upgrade.rs");
        assert!(src.contains(&format!("pub const NPM_PACKAGE: &str = \"{NPM_PACKAGE}\";")));
        // The registry wants a scoped name's `/` escaped, in both the dist-tags and the platform package's metadata.
        assert_eq!(dist_tags_url(NPM_PACKAGE), "https://registry.npmjs.org/-/package/@hienlh%2fppm/dist-tags");
        assert_eq!(format!("{NPM_PACKAGE}-{}", npm_platform_for("linux", "x86_64").unwrap()), "@hienlh/ppm-linux-x64");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_npm_tarball_unpacks_to_a_payload_under_package() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("package/web")).unwrap();
        fs::write(src.join("package/ppm"), b"new-ppm").unwrap();
        fs::write(src.join("package/ppm-walk"), b"new-walk").unwrap();
        fs::write(src.join("package/web/index.html"), b"<html>npm</html>").unwrap();
        fs::write(src.join("package/package.json"), b"{}").unwrap();
        let tgz = dir.path().join("package.tgz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&tgz)
            .arg("-C")
            .arg(&src)
            .arg("package")
            .status()
            .unwrap();
        assert!(status.success());

        let extract_root = dir.path().join("x");
        fs::create_dir_all(&extract_root).unwrap();
        extract_archive(&tgz, &extract_root).await.unwrap();
        let payload_root = locate_payload_root(&extract_root, payload_bin_name(false)).unwrap();
        assert_eq!(payload_root, extract_root.join("package"));
        assert_eq!(fs::read(payload_root.join("ppm")).unwrap(), b"new-ppm");
        assert_eq!(fs::read(payload_root.join("web/index.html")).unwrap(), b"<html>npm</html>");

        let not_tar = dir.path().join("bad.tgz");
        fs::write(&not_tar, b"not a tarball").unwrap();
        assert!(extract_archive(&not_tar, &dir.path().join("y-missing"))
            .await
            .unwrap_err()
            .contains("extract failed"));
    }

    fn set_test_mode(path: &Path, mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = (path, mode);
    }

    fn assert_test_mode(path: &Path, expected: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                expected
            );
        }
        #[cfg(not(unix))]
        let _ = (path, expected);
    }

    fn file_id(path: &Path) -> (u64, u64) {
        crate::platform::file_identity_from_path(path).unwrap()
    }

    fn swap_unix(payload: &Path, exec_path: &Path, web_dir: &Path) -> Result<(), String> {
        swap_binary_and_web_for(payload, exec_path, web_dir, false, |_| Ok(()))
    }

    fn swap_unix_with<F>(
        payload: &Path,
        exec_path: &Path,
        web_dir: &Path,
        on_step: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        swap_binary_and_web_for(payload, exec_path, web_dir, false, on_step)
    }

    #[test]
    fn atomic_swap_replaces_binary_web_and_optional_walk() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"old-bin").unwrap();
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"old-web").unwrap();

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin").unwrap();
        fs::write(payload.join("web/index.html"), b"new-web").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk").unwrap();

        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"new-web");
        assert_eq!(fs::read(dir.path().join("ppm-walk")).unwrap(), b"new-walk");
        assert_test_mode(&dir.path().join("ppm-walk"), 0o755);
        assert!(!dir.path().join("web.old").exists());
        assert!(!dir.path().join("ppm-server.old").exists());
        assert!(!dir.path().join("ppm-walk.old").exists());
    }

    #[test]
    fn swap_rolls_back_on_injected_late_failures_preserving_bytes_permissions_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        let live_assets = live_web.join("assets");

        fs::write(&live_bin, b"orig-bin-v1").unwrap();
        set_test_mode(&live_bin, 0o750);
        fs::write(&live_walk, b"orig-walk-v1").unwrap();
        set_test_mode(&live_walk, 0o751);
        fs::create_dir_all(&live_assets).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-v1</html>").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);
        fs::write(live_assets.join("app.js"), b"console.log(1)").unwrap();
        set_test_mode(&live_assets.join("app.js"), 0o644);
        set_test_mode(&live_web, 0o750);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web/assets")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin-v2").unwrap();
        set_test_mode(&payload.join("ppm"), 0o644);
        fs::write(payload.join("ppm-walk"), b"new-walk-v2").unwrap();
        set_test_mode(&payload.join("ppm-walk"), 0o600);
        fs::write(payload.join("web/index.html"), b"<html>new-v2</html>").unwrap();
        fs::write(payload.join("web/assets/app.js"), b"console.log(2)").unwrap();

        let assert_no_leftovers = || {
            for entry in fs::read_dir(dir.path()).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.ends_with(OLD_SUFFIX) && !name.starts_with(".ppm-upgrade-stage-"),
                    "unexpected leftover entry: {name}"
                );
            }
        };

        for fail_step in ["stage", "web", "walk", "binary", "commit"] {
            let err = swap_unix_with(&payload, &live_bin, &live_web, |step| {
                if step == fail_step {
                    Err(format!("injected {fail_step} failure"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert!(
                err.contains(&format!("injected {fail_step} failure")),
                "unexpected error for {fail_step}: {err}"
            );

            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin-v1");
            assert_test_mode(&live_bin, 0o750);
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-walk-v1");
            assert_test_mode(&live_walk, 0o751);
            assert_test_mode(&live_web, 0o750);
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>orig-v1</html>"
            );
            assert_test_mode(&live_web.join("index.html"), 0o640);
            assert_eq!(
                fs::read(live_assets.join("app.js")).unwrap(),
                b"console.log(1)"
            );
            assert_test_mode(&live_assets.join("app.js"), 0o644);
            assert_no_leftovers();
        }

        // Retry with the exact same payload succeeds cleanly after rollbacks.
        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin-v2");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk-v2");
        assert_test_mode(&live_walk, 0o755);
        assert_eq!(
            fs::read(live_web.join("index.html")).unwrap(),
            b"<html>new-v2</html>"
        );
        assert_eq!(
            fs::read(live_assets.join("app.js")).unwrap(),
            b"console.log(2)"
        );
        assert_no_leftovers();
    }

    #[test]
    fn swap_rolls_back_cleanly_when_live_walk_was_initially_absent() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"orig-bin").unwrap();
        set_test_mode(&live_bin, 0o750);
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"orig-web").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"new-bin").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk").unwrap();
        fs::write(payload.join("web/index.html"), b"new-web").unwrap();

        let err = swap_unix_with(&payload, &live_bin, &live_web, |step| {
            if step == "binary" {
                Err("injected binary failure".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(err.contains("injected binary failure"));
        assert!(!live_walk.exists());
        assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin");
        assert_test_mode(&live_bin, 0o750);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"orig-web");
        assert_test_mode(&live_web.join("index.html"), 0o640);

        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"new-web");
    }

    #[test]
    fn swap_preserves_live_executable_across_interruption_at_binary_boundary_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_walk = dir.path().join("ppm-walk");
        let live_web = dir.path().join("web");
        let old_bin = PathBuf::from(format!("{}{OLD_SUFFIX}", live_bin.display()));

        fs::write(&live_bin, b"#!/bin/sh\necho orig-bin-v1\n").unwrap();
        set_test_mode(&live_bin, 0o750);
        let orig_bin_id = file_id(&live_bin);

        fs::write(&live_walk, b"orig-walk-v1").unwrap();
        set_test_mode(&live_walk, 0o751);

        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-v1</html>").unwrap();
        set_test_mode(&live_web.join("index.html"), 0o640);

        let payload = dir.path().join("payload");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm"), b"#!/bin/sh\necho new-bin-v2\n").unwrap();
        fs::write(payload.join("ppm-walk"), b"new-walk-v2").unwrap();
        fs::write(payload.join("web/index.html"), b"<html>new-v2</html>").unwrap();

        // 1. Abrupt interruption (simulated process death — rollback never runs) right before
        //    the single atomic rename-over of the main executable.
        let crashed_before = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = swap_unix_with(&payload, &live_bin, &live_web, |step| {
                if step == "binary" {
                    // Existing executable must remain live at its startup path and share identity with backup hardlink.
                    assert!(live_bin.exists());
                    assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho orig-bin-v1\n");
                    assert_eq!(file_id(&live_bin), orig_bin_id);
                    assert_test_mode(&live_bin, 0o750);
                    assert!(old_bin.exists());
                    assert_eq!(file_id(&old_bin), orig_bin_id);
                    panic!("simulated process death at binary boundary");
                }
                Ok(())
            });
        }));
        assert!(crashed_before.is_err());

        // Even with zero in-process rollback, the live executable is intact at the supervisor path.
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho orig-bin-v1\n");
        assert_eq!(file_id(&live_bin), orig_bin_id);
        assert_test_mode(&live_bin, 0o750);

        // A stale leftover stage dir from a hard crash (SIGKILL) is also cleaned on retry.
        let stale_stage = dir.path().join(".ppm-upgrade-stage-deadbeef");
        fs::create_dir_all(&stale_stage).unwrap();
        fs::write(stale_stage.join("leftover"), b"stale").unwrap();

        // Retry after interruption completes cleanly and cleans all backups + stale stage dirs.
        swap_unix(&payload, &live_bin, &live_web).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v2\n");
        assert_test_mode(&live_bin, 0o755);
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-walk-v2");
        assert_test_mode(&live_walk, 0o755);
        assert_eq!(
            fs::read(live_web.join("index.html")).unwrap(),
            b"<html>new-v2</html>"
        );
        for entry in fs::read_dir(dir.path()).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(OLD_SUFFIX) && !name.starts_with(".ppm-upgrade-stage-"),
                "unexpected leftover after retry: {name}"
            );
        }

        // 2. Abrupt interruption right AFTER atomic rename-over (before backup cleanup): live path
        //    already holds the complete new executable, never absent.
        let payload_v3 = dir.path().join("payload-v3");
        fs::create_dir_all(payload_v3.join("web")).unwrap();
        fs::write(payload_v3.join("ppm"), b"#!/bin/sh\necho new-bin-v3\n").unwrap();
        fs::write(payload_v3.join("ppm-walk"), b"new-walk-v3").unwrap();
        fs::write(payload_v3.join("web/index.html"), b"<html>new-v3</html>").unwrap();

        let v2_id = file_id(&live_bin);
        let crashed_after = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = swap_unix_with(&payload_v3, &live_bin, &live_web, |step| {
                if step == "commit" {
                    assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v3\n");
                    assert_test_mode(&live_bin, 0o755);
                    assert_eq!(file_id(&old_bin), v2_id);
                    panic!("simulated process death after atomic rename");
                }
                Ok(())
            });
        }));
        assert!(crashed_after.is_err());
        assert_eq!(fs::read(&live_bin).unwrap(), b"#!/bin/sh\necho new-bin-v3\n");
        assert_test_mode(&live_bin, 0o755);
        swap_unix(&payload_v3, &live_bin, &live_web).unwrap();
        assert!(!old_bin.exists());
    }

    #[test]
    fn swap_rejects_invalid_payload_before_touching_live_files() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm-server");
        let live_web = dir.path().join("web");
        fs::write(&live_bin, b"orig-bin").unwrap();
        set_test_mode(&live_bin, 0o750);
        let orig_bin_id = file_id(&live_bin);
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"orig-web").unwrap();
        let orig_web_id = file_id(&live_web);

        // 1. ppm-walk is a directory instead of regular file.
        let bad_walk_dir = dir.path().join("p-walk-dir");
        fs::create_dir_all(bad_walk_dir.join("web")).unwrap();
        fs::write(bad_walk_dir.join("web/index.html"), b"<html>ok</html>").unwrap();
        fs::create_dir_all(bad_walk_dir.join("ppm-walk")).unwrap();
        fs::write(bad_walk_dir.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_walk_dir, &live_bin, &live_web)
            .unwrap_err()
            .contains("ppm-walk must be a regular file"));

        // 2. ppm-walk is a symlink.
        #[cfg(unix)]
        {
            let bad_walk_link = dir.path().join("p-walk-link");
            fs::create_dir_all(bad_walk_link.join("web")).unwrap();
            fs::write(bad_walk_link.join("web/index.html"), b"<html>ok</html>").unwrap();
            fs::write(bad_walk_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_walk_link.join("ppm-walk")).unwrap();
            assert!(swap_unix(&bad_walk_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("ppm-walk must be a regular file"));
        }

        // 3. web contains a symlink.
        #[cfg(unix)]
        {
            let bad_web_link = dir.path().join("p-web-link");
            fs::create_dir_all(bad_web_link.join("web")).unwrap();
            fs::write(bad_web_link.join("web/index.html"), b"<html>ok</html>").unwrap();
            fs::write(bad_web_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_web_link.join("web/leak")).unwrap();
            assert!(swap_unix(&bad_web_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("must not contain symlinks"));
        }

        // 4. empty binary.
        let bad_empty = dir.path().join("p-empty-bin");
        fs::create_dir_all(bad_empty.join("web")).unwrap();
        fs::write(bad_empty.join("web/index.html"), b"<html>ok</html>").unwrap();
        fs::write(bad_empty.join("ppm"), b"").unwrap();
        assert!(swap_unix(&bad_empty, &live_bin, &live_web)
            .unwrap_err()
            .contains("is empty"));

        // 5. empty web directory (missing web/index.html).
        let bad_empty_web = dir.path().join("p-empty-web");
        fs::create_dir_all(bad_empty_web.join("web")).unwrap();
        fs::write(bad_empty_web.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_empty_web, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html missing"));

        // 6. web/index.html is a directory instead of a regular file.
        let bad_index_dir = dir.path().join("p-index-dir");
        fs::create_dir_all(bad_index_dir.join("web/index.html")).unwrap();
        fs::write(bad_index_dir.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_index_dir, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html must be a regular file"));

        // 7. web/index.html is empty (0 bytes).
        let bad_index_empty = dir.path().join("p-index-empty");
        fs::create_dir_all(bad_index_empty.join("web")).unwrap();
        fs::write(bad_index_empty.join("web/index.html"), b"").unwrap();
        fs::write(bad_index_empty.join("ppm"), b"new-bin").unwrap();
        assert!(swap_unix(&bad_index_empty, &live_bin, &live_web)
            .unwrap_err()
            .contains("web/index.html is empty"));

        // 8. web/index.html is a symlink.
        #[cfg(unix)]
        {
            let bad_index_link = dir.path().join("p-index-link");
            fs::create_dir_all(bad_index_link.join("web")).unwrap();
            fs::write(bad_index_link.join("ppm"), b"new-bin").unwrap();
            std::os::unix::fs::symlink(&live_bin, bad_index_link.join("web/index.html")).unwrap();
            assert!(swap_unix(&bad_index_link, &live_bin, &live_web)
                .unwrap_err()
                .contains("must not contain symlinks"));
        }

        assert_eq!(fs::read(&live_bin).unwrap(), b"orig-bin");
        assert_eq!(file_id(&live_bin), orig_bin_id);
        assert_test_mode(&live_bin, 0o750);
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"orig-web");
        assert_eq!(file_id(&live_web), orig_web_id);
    }

    #[test]
    fn windows_swap_renames_running_exes_to_old_first_rolls_back_and_cleans_on_boot() {
        let dir = tempfile::tempdir().unwrap();
        let live_bin = dir.path().join("ppm.exe");
        let live_walk = dir.path().join("ppm-walk.exe");
        let live_web = dir.path().join("web");
        let old_bin = dir.path().join("ppm.exe.old");
        let old_walk = dir.path().join("ppm-walk.exe.old");
        let old_web = dir.path().join("web.old");

        fs::write(&live_bin, b"orig-win-bin").unwrap();
        fs::write(&live_walk, b"orig-win-walk").unwrap();
        fs::create_dir_all(&live_web).unwrap();
        fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

        let payload = dir.path().join("payload-win");
        fs::create_dir_all(payload.join("web")).unwrap();
        fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
        fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
        fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

        // Rollback at every step — including verifying that `live_bin` / `live_walk` were moved aside
        // to `.old` BEFORE move-in, and restored back cleanly when move-in fails.
        for fail_step in ["stage", "web", "walk", "binary", "commit"] {
            let mut saw_aside = false;
            let err = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                if step == "walk" {
                    assert!(!live_walk.exists(), "Windows must rename live ppm-walk.exe aside first");
                    assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
                    saw_aside = true;
                }
                if step == "binary" {
                    assert!(!live_bin.exists(), "Windows must rename live ppm.exe aside first");
                    assert_eq!(fs::read(&old_bin).unwrap(), b"orig-win-bin");
                    saw_aside = true;
                }
                if step == fail_step {
                    Err(format!("injected win {fail_step} failure"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert!(err.contains(&format!("injected win {fail_step} failure")));
            if matches!(fail_step, "walk" | "binary" | "commit") {
                assert!(saw_aside);
            }
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
            assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>orig-win-web</html>");
            assert!(!old_bin.exists());
            assert!(!old_walk.exists());
            assert!(!old_web.exists());
        }

        // Successful Windows swap moves new `.exe`s in, removes `web.old`, and leaves `*.exe.old`
        // in place (because Windows locks running `.exe` files until process exit).
        swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |_| Ok(())).unwrap();
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-win-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-win-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>new-win-web</html>");
        assert_eq!(fs::read(&old_bin).unwrap(), b"orig-win-bin");
        assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
        assert!(!old_web.exists());

        // Startup cleanup is a no-op off Windows, and removes all `.old` artifacts + stale stage dirs on Windows.
        fs::create_dir_all(&old_web).unwrap();
        fs::write(old_web.join("stale.html"), b"stale").unwrap();
        let stale_stage = dir.path().join(".ppm-upgrade-stage-abcdef12");
        fs::create_dir_all(&stale_stage).unwrap();

        cleanup_stale_binary_upgrade_artifacts(&live_bin, false);
        assert!(old_bin.exists());
        assert!(old_walk.exists());
        assert!(old_web.exists());
        assert!(stale_stage.exists());

        cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
        assert!(!old_bin.exists());
        assert!(!old_walk.exists());
        assert!(!old_web.exists());
        assert!(!stale_stage.exists());
        // Live files remain intact.
        assert_eq!(fs::read(&live_bin).unwrap(), b"new-win-bin");
        assert_eq!(fs::read(&live_walk).unwrap(), b"new-win-walk");
        assert_eq!(fs::read(live_web.join("index.html")).unwrap(), b"<html>new-win-web</html>");
    }

    #[test]
    fn windows_startup_recovers_missing_web_and_helper_after_interrupted_swap() {
        // 1. Simulated hard process death (panic unwind skips swap's in-process rollback) right
        //    after `web -> web.old` and before `staged_web -> web`.
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_walk = dir.path().join("ppm-walk.exe");
            let live_web = dir.path().join("web");
            let old_web = dir.path().join("web.old");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::write(&live_walk, b"orig-win-walk").unwrap();
            fs::create_dir_all(&live_web).unwrap();
            fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

            let payload = dir.path().join("payload-win");
            fs::create_dir_all(payload.join("web")).unwrap();
            fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
            fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
            fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                    if step == "web" {
                        panic!("simulated process death after web -> web.old");
                    }
                    Ok(())
                });
            }));
            assert!(crashed.is_err());
            assert!(!live_web.exists(), "live web/ must be absent right after mid-web death");
            assert_eq!(
                fs::read(old_web.join("index.html")).unwrap(),
                b"<html>orig-win-web</html>"
            );

            // Model hard TerminateProcess leaving the staging dir behind too.
            let stale_stage = dir.path().join(".ppm-upgrade-stage-deadbeef");
            fs::create_dir_all(stale_stage.join("web")).unwrap();
            fs::write(stale_stage.join("web/index.html"), b"<html>staged</html>").unwrap();

            // Restarting the untouched previous `ppm.exe` recovers `web/` from `web.old` before pruning stage dirs.
            cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>orig-win-web</html>"
            );
            assert!(!old_web.exists());
            assert!(!stale_stage.exists());
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
        }

        // 2. Simulated hard process death right after `ppm-walk.exe -> ppm-walk.exe.old` and
        //    before `staged_walk -> ppm-walk.exe` (live web/ already holds new web, helper absent).
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_walk = dir.path().join("ppm-walk.exe");
            let live_web = dir.path().join("web");
            let old_walk = dir.path().join("ppm-walk.exe.old");
            let old_web = dir.path().join("web.old");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::write(&live_walk, b"orig-win-walk").unwrap();
            fs::create_dir_all(&live_web).unwrap();
            fs::write(live_web.join("index.html"), b"<html>orig-win-web</html>").unwrap();

            let payload = dir.path().join("payload-win");
            fs::create_dir_all(payload.join("web")).unwrap();
            fs::write(payload.join("ppm.exe"), b"new-win-bin").unwrap();
            fs::write(payload.join("ppm-walk.exe"), b"new-win-walk").unwrap();
            fs::write(payload.join("web/index.html"), b"<html>new-win-web</html>").unwrap();

            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = swap_binary_and_web_for(&payload, &live_bin, &live_web, true, |step| {
                    if step == "walk" {
                        panic!("simulated process death after ppm-walk.exe -> ppm-walk.exe.old");
                    }
                    Ok(())
                });
            }));
            assert!(crashed.is_err());
            assert!(!live_walk.exists(), "live ppm-walk.exe must be absent right after mid-walk death");
            assert_eq!(fs::read(&old_walk).unwrap(), b"orig-win-walk");
            assert!(live_web.exists());
            assert!(old_web.exists());

            let stale_stage = dir.path().join(".ppm-upgrade-stage-cafebabe");
            fs::create_dir_all(&stale_stage).unwrap();
            fs::write(stale_stage.join("ppm-walk.exe"), b"new-win-walk").unwrap();

            // Restart recovers `ppm-walk.exe` from `.old`, cleans now-redundant `web.old` (since
            // live `web/` is present), and prunes the stale stage dir.
            cleanup_stale_binary_upgrade_artifacts(&live_bin, true);
            assert_eq!(fs::read(&live_walk).unwrap(), b"orig-win-walk");
            assert!(!old_walk.exists());
            assert_eq!(
                fs::read(live_web.join("index.html")).unwrap(),
                b"<html>new-win-web</html>"
            );
            assert!(!old_web.exists());
            assert!(!stale_stage.exists());
            assert_eq!(fs::read(&live_bin).unwrap(), b"orig-win-bin");
        }

        // 3. Deterministic inspect-error cases (PermissionDenied on backup, PermissionDenied on
        //    live path, and failed rename restore): staging dir and backup must survive untouched.
        {
            let dir = tempfile::tempdir().unwrap();
            let live_bin = dir.path().join("ppm.exe");
            let live_web = dir.path().join("web");
            let old_web = dir.path().join("web.old");
            let stale_stage = dir.path().join(".ppm-upgrade-stage-keepme01");

            fs::write(&live_bin, b"orig-win-bin").unwrap();
            fs::create_dir_all(&old_web).unwrap();
            fs::write(old_web.join("index.html"), b"<html>backup-web</html>").unwrap();
            fs::create_dir_all(stale_stage.join("web")).unwrap();
            fs::write(stale_stage.join("web/index.html"), b"<html>staged-web</html>").unwrap();

            // 3a. Non-NotFound error inspecting backup (`web.old` -> PermissionDenied) must NOT
            //     count as recovered and must preserve `.ppm-upgrade-stage-*`.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| {
                    if p == old_web {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated sharing/ACL error on web.old",
                        ))
                    } else {
                        fs::symlink_metadata(p).map(|_| ())
                    }
                },
                |from, to| fs::rename(from, to),
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive backup inspect error");
            assert!(old_web.exists(), "backup must survive inspect error");

            // 3b. Non-NotFound error inspecting live path (`web` -> PermissionDenied) preserves both.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| {
                    if p == live_web {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated sharing/ACL error on live web",
                        ))
                    } else {
                        fs::symlink_metadata(p).map(|_| ())
                    }
                },
                |from, to| fs::rename(from, to),
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive live inspect error");
            assert!(old_web.exists(), "backup must survive live inspect error");

            // 3c. Failed restore rename (`web.old` -> `web`) preserves both backup and stage dir.
            cleanup_stale_binary_upgrade_artifacts_with(
                &live_bin,
                true,
                |p| fs::symlink_metadata(p).map(|_| ()),
                |_from, _to| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated sharing error during restore",
                    ))
                },
                remove_path_any,
            );
            assert!(stale_stage.exists(), "stage dir must survive failed restore");
            assert!(old_web.exists(), "backup must survive failed restore");
        }
    }

    #[test]
    fn parse_supervisor_pid_rejects_out_of_range_and_non_integer_without_signaling() {
        for missing in [
            json!({}),
            json!({"supervisorPid": null}),
            json!({"supervisorPid": false}),
            json!({"supervisorPid": ""}),
            json!({"supervisorPid": 0}),
        ] {
            assert_eq!(
                parse_supervisor_pid(&missing).unwrap_err(),
                "No supervisor PID",
                "for {missing}"
            );
        }

        let invalid_cases = [
            json!({"supervisorPid": -1}),
            json!({"supervisorPid": -42}),
            json!({"supervisorPid": i32::MIN}),
            json!({"supervisorPid": i64::MIN}),
            json!({"supervisorPid": i64::from(i32::MAX) + 1}),
            json!({"supervisorPid": 4_294_967_295_u64}),
            json!({"supervisorPid": 4_294_967_296_u64}),
            json!({"supervisorPid": i64::MAX}),
            json!({"supervisorPid": u64::MAX}),
            json!({"supervisorPid": 123.5}),
            json!({"supervisorPid": "123"}),
            json!({"supervisorPid": true}),
            json!({"supervisorPid": []}),
            json!({"supervisorPid": {}}),
        ];
        for case in &invalid_cases {
            assert_eq!(
                parse_supervisor_pid(case).unwrap_err(),
                "Invalid supervisor PID",
                "for {case}"
            );
        }

        // Valid positive i32 values parse cleanly without signaling.
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": 1}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            1
        );
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": 4242}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            4242
        );
        assert_eq!(
            parse_supervisor_pid(&json!({"supervisorPid": i32::MAX}))
                .unwrap()
                .as_raw_nonzero()
                .get(),
            i32::MAX
        );

        // signal_supervisor_upgrade fails at parse time for out-of-range PIDs before any kill syscall.
        let dir = tempfile::tempdir().unwrap();
        for raw in [
            r#"{"supervisorPid": -1}"#,
            r#"{"supervisorPid": 2147483648}"#,
            r#"{"supervisorPid": 4294967295}"#,
            r#"{"supervisorPid": 4294967296}"#,
            r#"{"supervisorPid": 18446744073709551615}"#,
            r#"{"supervisorPid": 123.5}"#,
        ] {
            fs::write(dir.path().join("status.json"), raw).unwrap();
            assert_eq!(
                signal_supervisor_upgrade(dir.path()).unwrap_err(),
                "Invalid supervisor PID",
                "for {raw}"
            );
        }
    }

    #[test]
    fn signal_supervisor_handles_missing_status_and_pid() {
        let dir = tempfile::tempdir().unwrap();
        assert!(signal_supervisor_upgrade(dir.path()).is_err());
        fs::write(dir.path().join("status.json"), r#"{"availableVersion":"1.0.0"}"#).unwrap();
        assert_eq!(
            signal_supervisor_upgrade(dir.path()).unwrap_err(),
            "No supervisor PID"
        );
    }
}
