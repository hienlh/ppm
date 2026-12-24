//! Cross-platform autostart unit generation and service-manager registration
//! (`b22b8718:src/services/autostart-generator.ts`, `autostart-register.ts`,
//! and `src/cli/commands/autostart.ts`).
//!
//! Supports Linux (systemd user unit), macOS (launchd LaunchAgent plist), and Windows
//! (hidden VBScript wrapper + UTF-16LE Task Scheduler XML at Priority 5 with 2-minute watchdog
//! repetition). Always refuses to modify the service manager when the data folder (`PPM_RS_HOME`, or `PPM_HOME` for
//! a build that runs in `~/.ppm`) is isolated.
use crate::storage;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
};

pub const PLIST_LABEL: &str = "com.hienlh.ppm";
pub const TASK_NAME: &str = "PPM";
pub const WIN_REG_KEY: &str = "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Bumped whenever the Windows task XML definition changes; older tasks are re-registered on startup.
/// 3: the task runs a JScript launcher (`run-ppm.js`, `//B //E:JScript`) instead of `run-ppm.vbs`, and stops a run after
/// 5 minutes (TS 0.27 writes 2).
pub const WINDOWS_TASK_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoStartPlatform {
    Linux,
    Darwin,
    Win32,
}

impl AutoStartPlatform {
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "macos") {
            Some(Self::Darwin)
        } else if cfg!(target_os = "windows") {
            Some(Self::Win32)
        } else {
            None
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "linux" => Some(Self::Linux),
            "darwin" | "macos" => Some(Self::Darwin),
            "win32" | "windows" => Some(Self::Win32),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Darwin => "darwin",
            Self::Win32 => "win32",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartConfig {
    pub port: u16,
    pub host: String,
    #[serde(default)]
    pub share: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub minimal: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartStatus {
    pub enabled: bool,
    pub running: bool,
    pub platform: String,
    #[serde(rename = "servicePath")]
    pub service_path: Option<String>,
    pub details: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoStartMetadata {
    pub enabled: bool,
    pub platform: String,
    #[serde(rename = "servicePath")]
    pub service_path: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub config: AutoStartConfig,
    #[serde(rename = "taskVersion", skip_serializing_if = "Option::is_none")]
    pub task_version: Option<u32>,
}

// ─── Paths & isolation guard ─────────────────────────────────────────────────

pub fn user_home_dir() -> storage::Result<PathBuf> {
    #[cfg(unix)]
    let home = env::var_os("HOME").filter(|v| !v.is_empty());
    // Windows: the same folder the data folder hangs from (`storage::windows_user_home`), so `run-ppm.vbs` and
    // `autostart.json` sit in the data folder PPM uses.
    #[cfg(windows)]
    let home = storage::windows_user_home().map(PathBuf::into_os_string);
    home.map(PathBuf::from)
        .ok_or_else(|| "HOME or USERPROFILE is required".into())
}

/// `~/.ppm-rs` for a build kept apart from TS (`PPM_RS_HOME`), `~/.ppm` for one that took over TS's folder.
pub fn default_data_dir(user_home: &Path) -> PathBuf {
    user_home.join(home_dir_name())
}

/// Dedicated empty working directory under an active PPM data home (`<home>/work`).
/// Matches [`default_work_dir`] for the user's default data directory while respecting `PPM_HOME`/`PPM_RS_HOME`.
pub fn work_dir_for_home(home: &Path) -> PathBuf {
    home.join("work")
}

/// Dedicated empty working directory for service-managed runs (`<data_dir>/work`), keeping the server's
/// `process.cwd()` (an extension allowed root, `docs/gaps.md` G19) outside both any release folder and the
/// data root (`ppm-rs.db`, keys, vault).
pub fn default_work_dir(user_home: &Path) -> PathBuf {
    work_dir_for_home(&default_data_dir(user_home))
}

/// Ensure `<home>/work` exists with owner-only permissions (`0o700` on Unix, owner-only DACL on Windows).
pub fn ensure_work_dir(home: &Path) -> std::io::Result<PathBuf> {
    let dir = work_dir_for_home(home);
    storage::platform_win::create_private_dir_all(&dir)?;
    Ok(dir)
}

/// True when the supervisor/watchdog should switch `cwd` into `<home>/work`: always for self-contained
/// binaries/installs, and whenever the inherited `cwd` does not itself hold checkout app files (preserving
/// bare-binary `bwrap` contract sandboxes whose `cwd` is `/oracle`).
pub fn should_enter_work_dir(self_contained: bool, cwd: Option<&Path>) -> bool {
    self_contained || !cwd.is_some_and(crate::app_files::cwd_provides_app_files)
}

fn home_dir_name() -> &'static str {
    match storage::home_kind() {
        storage::HomeKind::RsHome => ".ppm-rs",
        storage::HomeKind::TsHome => ".ppm",
    }
}

fn home_var() -> &'static str {
    match storage::home_kind() {
        storage::HomeKind::RsHome => "PPM_RS_HOME",
        storage::HomeKind::TsHome => "PPM_HOME",
    }
}

pub fn metadata_path(user_home: &Path) -> PathBuf {
    default_data_dir(user_home).join("autostart.json")
}

pub fn get_plist_path(user_home: &Path) -> PathBuf {
    user_home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{PLIST_LABEL}.plist"))
}

pub fn get_service_path(user_home: &Path) -> PathBuf {
    user_home
        .join(".config")
        .join("systemd")
        .join("user")
        .join("ppm.service")
}

/// TS 0.27's task wrapper (`wscript run-ppm.vbs`). This build no longer writes it: it is read to recognise 0.27's
/// entry, matched to end a run stuck on it, and removed when this build registers its own task.
pub fn get_vbs_path(user_home: &Path) -> PathBuf {
    default_data_dir(user_home).join("run-ppm.vbs")
}

/// This build's task launcher, run by `wscript //E:JScript` (`generate_js_launcher`).
pub fn get_launcher_path(user_home: &Path) -> PathBuf {
    default_data_dir(user_home).join("run-ppm.js")
}

pub fn get_task_xml_path(user_home: &Path) -> PathBuf {
    default_data_dir(user_home).join("ppm-task.xml")
}

fn normalize_path_for_compare(p: &Path) -> String {
    let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = resolved.to_string_lossy().to_string();
    let trimmed = s.trim_end_matches(['/', '\\']);
    #[cfg(windows)]
    {
        trimmed
            .strip_prefix(r"\\?\")
            .unwrap_or(trimmed)
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

/// Returns `Some(override_value)` when the data folder's variable (`PPM_RS_HOME`, or `PPM_HOME` in `~/.ppm`) points
/// somewhere other than its default folder under `user_home`.
/// Service-manager files live under `$HOME` and are machine-global, so isolated runs refuse to modify them.
pub fn isolated_home_override(user_home: &Path) -> Option<String> {
    let raw = env::var(home_var()).ok().filter(|raw| !raw.trim().is_empty());
    // Windows: the `\PPM` task is one per account, wherever `HOME` points. A run is only allowed to touch it when its
    // data folder is the account's own (`<profile>\.ppm`), the profile read from Windows rather than from `HOME` or
    // `USERPROFILE`, which a scratch run sets to its own folder (ppm/285).
    #[cfg(windows)]
    {
        let data_dir = raw.as_ref().map_or_else(|| default_data_dir(user_home), PathBuf::from);
        if let Some(why) = not_the_accounts_folder(&data_dir, account_profile_dir().as_deref(), home_dir_name()) {
            return Some(why);
        }
    }
    let raw = raw?;
    let override_path = PathBuf::from(&raw);
    let default_dir = default_data_dir(user_home);
    if normalize_path_for_compare(&override_path) != normalize_path_for_compare(&default_dir) {
        Some(raw)
    } else {
        None
    }
}

/// Why `data_dir` is not the account's own data folder (`<profile>/<dir_name>`), or `None` when it is. An unknown
/// profile counts as not the account's: refusing to touch the task is safe, rewriting the wrong one is not.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn not_the_accounts_folder(data_dir: &Path, profile: Option<&Path>, dir_name: &str) -> Option<String> {
    let Some(profile) = profile else {
        return Some("the account's profile folder cannot be read".into());
    };
    let own = profile.join(dir_name);
    (normalize_path_for_compare(data_dir) != normalize_path_for_compare(&own))
        .then(|| format!("{} is not this account's {}", data_dir.display(), own.display()))
}

/// The account's profile folder as Windows records it (`SHGetKnownFolderPath(FOLDERID_Profile)`), which neither `HOME`
/// nor `USERPROFILE` changes.
#[cfg(windows)]
pub(crate) fn account_profile_dir() -> Option<PathBuf> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    // FOLDERID_Profile {5E6C858F-0E22-4760-9AFE-EA3317B67173}
    const FOLDERID_PROFILE: Guid = Guid(0x5E6C_858F, 0x0E22, 0x4760, [0x9A, 0xFE, 0xEA, 0x33, 0x17, 0xB6, 0x71, 0x73]);
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid, flags: u32, token: *mut c_void, path: *mut *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(p: *mut c_void);
    }
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: the out pointer is written by the call and freed with CoTaskMemFree, as the API requires, even on failure.
    unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_PROFILE, 0, std::ptr::null_mut(), &mut raw);
        let path = (hr >= 0 && !raw.is_null()).then(|| {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len)))
        });
        if !raw.is_null() {
            CoTaskMemFree(raw.cast());
        }
        path
    }
}

pub fn is_isolated_home(user_home: &Path) -> bool {
    isolated_home_override(user_home).is_some()
}

fn skip_isolated(action: &str, override_val: &str) -> String {
    let msg = if override_val.contains(" is not this account's ") || override_val.contains("profile folder") {
        format!("Auto-start {action} skipped: {override_val} — only the account's own data folder registers the PPM task")
    } else {
        format!(
            "Auto-start {action} skipped: {} is isolated ({override_val}) — refusing to modify the real service manager",
            home_var()
        )
    };
    eprintln!("  {msg}");
    msg
}

// ─── Generators ──────────────────────────────────────────────────────────────

/// Build the supervisor command array for the compiled `ppm-server` binary.
pub fn build_exec_command(exe_path: &Path, config: &AutoStartConfig) -> Vec<String> {
    let mut args = vec![
        exe_path.to_string_lossy().into_owned(),
        "__supervise__".into(),
        config.port.to_string(),
        config.host.clone(),
    ];
    if let Some(ref profile) = config.profile {
        if !profile.is_empty() {
            args.push(profile.clone());
        }
    }
    if config.share {
        args.push("--share".into());
    }
    if config.minimal {
        args.push("--minimal".into());
    }
    args
}

/// Build the Windows Task Scheduler watchdog command array (`__ensure_supervisor__`).
pub fn build_watchdog_command(exe_path: &Path) -> Vec<String> {
    vec![
        exe_path.to_string_lossy().into_owned(),
        "__ensure_supervisor__".into(),
    ]
}

/// Locate the directory holding `bun` (for systemd units where extension install runs `bun add`).
pub fn resolve_bun_dir(user_home: &Path, path_env: Option<&str>) -> Option<PathBuf> {
    let bun_names: &[&str] = if cfg!(windows) {
        &["bun.exe", "bun"]
    } else {
        &["bun"]
    };
    let bun_home_dir = user_home.join(".bun").join("bin");
    for name in bun_names {
        if bun_home_dir.join(name).is_file() {
            return Some(bun_home_dir);
        }
    }
    if let Some(path_str) = path_env {
        for dir in env::split_paths(path_str) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for name in bun_names {
                if dir.join(name).is_file() {
                    return Some(dir);
                }
            }
        }
    }
    None
}

/// PATH for the launchd job: invoking shell's PATH followed by standard macOS directories,
/// deduplicated with order preserved.
pub fn build_launchd_path(shell_path: Option<&str>) -> String {
    let defaults = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ];
    join_unique_path(shell_path.unwrap_or_default().split(':').chain(defaults))
}

/// `dirs` as one `PATH` value: empty entries dropped, the first of each kept.
fn join_unique_path<'a>(dirs: impl Iterator<Item = &'a str>) -> String {
    let mut seen = HashSet::new();
    dirs.filter(|d| !d.is_empty() && seen.insert(*d)).collect::<Vec<_>>().join(":")
}

/// The `PATH` of a new `ppm.service`, so the CLIs this server looks up by name are found (ppm/274): bun's folder,
/// `~/.local/bin` (where Claude Code installs itself), the system folders, then whatever else the `PATH` it is generated
/// under has. That last part comes after the system folders, so it cannot shadow a system command.
fn build_systemd_path(user_home: &Path, path_env: Option<&str>) -> String {
    const SYSTEM: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];
    let bun_dir = resolve_bun_dir(user_home, path_env)
        .filter(|d| d.is_absolute())
        .map(|d| d.to_string_lossy().into_owned())
        // A system folder keeps its own place: moved to the front it would outrank `~/.local/bin`.
        .filter(|d| !SYSTEM.contains(&d.as_str()));
    let local_bin = user_home.join(".local").join("bin").to_string_lossy().into_owned();
    let others = path_env.unwrap_or_default().split(':').filter(|d| outlives_the_shell(d));
    join_unique_path(
        bun_dir
            .as_deref()
            .into_iter()
            .chain([local_bin.as_str()])
            .chain(SYSTEM)
            .chain(others)
            // A `:` would split one folder in two, and a line break would end the unit's line.
            .filter(|d| !(cfg!(unix) && d.contains(':')) && !d.chars().any(char::is_control)),
    )
}

/// True for a `PATH` entry of the generating shell that a service may keep: absolute, not in a temporary folder (gone
/// after a reboot, when anyone could create it again) and not the shim PPM puts on a chat's `PATH`.
fn outlives_the_shell(dir: &str) -> bool {
    let path = Path::new(dir);
    let within = |roots: &[&str]| roots.iter().any(|root| path.starts_with(root));
    // NixOS keeps the system's own commands under `/run`.
    let temporary = within(&["/tmp", "/var/tmp", "/dev/shm", "/run"]) && !within(&["/run/current-system", "/run/wrappers"]);
    dir.starts_with('/') && !temporary && !crate::chat_session_processes::is_ours(&format!("{dir}/"))
}

/// Generate macOS launchd plist XML content (`com.hienlh.ppm`).
pub fn generate_plist(
    config: &AutoStartConfig,
    user_home: &Path,
    exe_path: &Path,
    shell_path: Option<&str>,
) -> String {
    let cmd = build_exec_command(exe_path, config);
    let data_dir = default_data_dir(user_home);
    let log_path = data_dir.join("ppm-launchd.log");
    let program_args = cmd
        .iter()
        .map(|arg| format!("        <string>{}</string>", escape_xml(arg)))
        .collect::<Vec<_>>()
        .join("\n");
    let path_val = escape_xml(&build_launchd_path(shell_path));
    let log_str = escape_xml(&log_path.to_string_lossy());
    // launchd.plist(5) has no StateDirectory or non-fatal WorkingDirectory fallback: pointing it at
    // `<data_dir>/work` makes launchd fail chdir before our binary runs if `work/` is deleted.
    // Keep `<data_dir>` (already required by launchd for `ppm-launchd.log`) here; `run_supervisor`
    // immediately recreates `<home>/work` (`0700`) and chdirs into it before spawning `__serve__`.
    let work_str = escape_xml(&data_dir.to_string_lossy());

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{PLIST_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{program_args}
    </array>
    <!-- launchd's GUI domain PATH is /usr/bin:/bin:/usr/sbin:/sbin. Every
         `ppm start` on macOS now runs here, so carry the invoking shell's PATH
         (bun, homebrew, node) or chat Bash tools and the tunnel binary lookup
         lose what the user has in their terminal. -->
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>{path_val}</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <!-- No AbandonProcessGroup: upgrades exit and let KeepAlive restart us, so
         there is no replacement to protect. Letting launchd tear down the
         process group is what reaps the server and its Claude SDK children —
         abandoning it orphaned them holding the listening socket, which forced
         the next supervisor onto a fallback port and left a duplicate behind. -->
    <key>StandardOutPath</key>
    <string>{log_str}</string>
    <key>StandardErrorPath</key>
    <string>{log_str}</string>
    <key>WorkingDirectory</key>
    <string>{work_str}</string>
    <key>ThrottleInterval</key>
    <integer>10</integer>
</dict>
</plist>
"#
    )
}

/// Generate Linux systemd user unit content (`ppm.service`).
pub fn generate_systemd_service(
    config: &AutoStartConfig,
    user_home: &Path,
    exe_path: &Path,
    path_env: Option<&str>,
) -> String {
    let cmd = build_exec_command(exe_path, config);
    let exec_start = cmd
        .iter()
        .map(|s| shell_escape(s))
        .collect::<Vec<_>>()
        .join(" ");
    // Inside `Environment="…"` systemd reads `\` and `"` as escapes and `%` as a specifier.
    let path = build_systemd_path(user_home, path_env).replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    let env_path = format!("Environment=\"PATH={path}\"");
    let work_dir = default_work_dir(user_home);
    let work_str = work_dir.to_string_lossy();

    format!(
        "[Unit]\n\
Description=PPM - Personal Project Manager\n\
Documentation=https://github.com/hienlh/ppm\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=notify\n\
NotifyAccess=all\n\
ExecStart={exec_start}\n\
Restart=always\n\
RestartSec=3\n\
TimeoutStartSec=60\n\
TimeoutStopSec=10\n\
KillMode=mixed\n\
{env_path}\n\
WorkingDirectory=-{work_str}\n\
\n\
[Install]\n\
WantedBy=default.target\n"
    )
}

/// The Windows task's launcher: JScript that starts the watchdog check (`__ensure_supervisor__`) hidden, without
/// waiting, and exits. The task runs it as `wscript.exe //B //Nologo //E:JScript "<file>"` (`generate_task_xml`).
///
/// Not VBScript, as TS 0.27 wrote (`run-ppm.vbs`): VBScript is a Windows feature that new Windows 11 installs no longer
/// have, and there wscript stops on "There is no script engine for file extension .vbs" before the first line, so the
/// task never started PPM. `//E:JScript` names the engine, so the file's extension and its association (on many
/// machines `.js` opens an editor) do not matter. wscript has no console window, so nothing flashes every 2 minutes
/// (the exe itself, a console program, would). `try` and `//B` keep a failed start from leaving an error box behind.
pub fn generate_js_launcher(cmd: &[String]) -> String {
    let exe = cmd.first().map(String::as_str).unwrap_or("");
    let line = if cmd.len() > 1 { format!("\"{exe}\" {}", cmd[1..].join(" ")) } else { format!("\"{exe}\"") };
    let js = line.replace('\\', "\\\\").replace('"', "\\\"");
    format!("try {{\n  new ActiveXObject(\"WScript.Shell\").Run(\"{js}\", 0, false);\n}} catch (e) {{}}\n")
}

/// The task's principal: the account Windows names for this process's token, else the environment's guess.
///
/// The environment cannot be trusted for it. Over SSH on a machine in a workgroup, `USERDOMAIN` holds the workgroup
/// ("WORKGROUP") rather than the computer name, and schtasks refuses `WORKGROUP\user` ("No mapping between account
/// names and security IDs"): the account is `<COMPUTERNAME>\user` (TS `windows-account-name.ts`, ppm/236).
pub fn get_current_windows_user_id() -> String {
    windows_account_name().unwrap_or_else(env_windows_user_id)
}

/// `GetUserNameExW(NameSamCompatible)`: `MACHINE\user` or `DOMAIN\user`, the same at the console and over SSH. `None`
/// off Windows and whenever the call fails.
#[cfg(windows)]
fn windows_account_name() -> Option<String> {
    const NAME_SAM_COMPATIBLE: i32 = 2;
    #[link(name = "secur32")]
    extern "system" {
        fn GetUserNameExW(name_format: i32, name_buffer: *mut u16, size: *mut u32) -> u8;
    }
    // A SAM-compatible name is at most 15 (NetBIOS) + 1 + 256 characters.
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    if unsafe { GetUserNameExW(NAME_SAM_COMPATIBLE, buf.as_mut_ptr(), &mut size) } == 0 {
        return None;
    }
    // On success `size` is the length without the terminating null.
    let name = String::from_utf16(buf.get(..size as usize)?).ok()?;
    name.contains('\\').then_some(name)
}

#[cfg(not(windows))]
fn windows_account_name() -> Option<String> {
    None
}

fn env_windows_user_id() -> String {
    let user = env::var("USERNAME").ok();
    let domain = env::var("USERDOMAIN").ok();
    let computer = env::var("COMPUTERNAME").ok();
    get_windows_user_id_from(user.as_deref(), domain.as_deref(), computer.as_deref())
}

pub fn get_windows_user_id_from(
    username: Option<&str>,
    userdomain: Option<&str>,
    computername: Option<&str>,
) -> String {
    let user = username.unwrap_or("");
    let domain = userdomain
        .filter(|s| !s.is_empty())
        .or_else(|| computername.filter(|s| !s.is_empty()))
        .unwrap_or("");
    if !domain.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user.to_string()
    }
}

/// Generate Windows Task Scheduler XML (At-logon scoped to user + PT2M watchdog repetition,
/// ExecutionTimeLimit=PT5M, Priority=5).
///
/// A run only starts wscript, which starts the watchdog without waiting and exits, so a run still going after 5
/// minutes is stuck (a dialog in wscript): Task Scheduler stops it and the next check runs. TS 0.27 writes PT0S (no
/// limit), under which one stuck run blocked every later check for good. The action runs the JScript launcher
/// (`generate_js_launcher`) with the engine named and errors kept quiet: `wscript.exe //B //Nologo //E:JScript`.
///
/// Intentionally omits `<Exec><WorkingDirectory>`: Task Scheduler passes it straight to Win32 `CreateProcessW` with no
/// missing-folder fallback, failing with `0x8007010B` (`ERROR_DIRECTORY`) before wscript or `ppm __ensure_supervisor__`
/// can run if `<data_dir>\work` was deleted. Instead `__ensure_supervisor__` and `run_supervisor` recreate
/// `<home>\work` with an owner-only DACL and start `__supervise__` / `__serve__` inside it (`docs/gaps.md` G19).
pub fn generate_task_xml(launcher_path: &str, user_id: &str) -> String {
    let user = escape_xml(user_id);
    let launcher = escape_xml(launcher_path);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>PPM - starts PPM at logon, and again within 2 minutes if it went down</Description>
    <URI>\{TASK_NAME}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
    <TimeTrigger>
      <Repetition>
        <Interval>PT2M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>wscript.exe</Command>
      <Arguments>//B //Nologo //E:JScript "{launcher}"</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Encode UTF-8 string as UTF-16LE with leading BOM (`0xFF 0xFE`), as Windows Task Scheduler requires.
pub fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.push(0xFF);
    bytes.push(0xFE);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

pub fn build_schtasks_create_command(xml_path: &str) -> Vec<String> {
    vec![
        "schtasks".into(),
        "/Create".into(),
        "/TN".into(),
        TASK_NAME.into(),
        "/XML".into(),
        xml_path.into(),
        "/F".into(),
    ]
}

pub fn build_schtasks_delete_command() -> Vec<String> {
    vec![
        "schtasks".into(),
        "/Delete".into(),
        "/TN".into(),
        TASK_NAME.into(),
        "/F".into(),
    ]
}

pub fn build_schtasks_query_command() -> Vec<String> {
    vec![
        "schtasks".into(),
        "/Query".into(),
        "/TN".into(),
        TASK_NAME.into(),
    ]
}

pub fn build_reg_delete_command() -> Vec<String> {
    vec![
        "reg".into(),
        "delete".into(),
        WIN_REG_KEY.into(),
        "/v".into(),
        TASK_NAME.into(),
        "/f".into(),
    ]
}

// ─── Pure status/decision helpers ────────────────────────────────────────────

/// Split registration (`file_exists`) and running state (`is_loaded`) on macOS launchd.
pub fn map_mac_status(file_exists: bool, is_loaded: bool, plist_path: &Path) -> AutoStartStatus {
    AutoStartStatus {
        enabled: file_exists,
        running: is_loaded,
        platform: "darwin (launchd)".into(),
        service_path: file_exists.then(|| plist_path.to_string_lossy().into_owned()),
        details: if !file_exists {
            "Not configured".into()
        } else if is_loaded {
            "Loaded and running".into()
        } else {
            "Plist exists but not loaded".into()
        },
    }
}

/// Decide whether `ppm start` should hand off to the OS service manager instead of spawning directly.
#[allow(dead_code)]
pub fn should_start_via_service(
    platform: AutoStartPlatform,
    enabled: bool,
    running: bool,
    isolated: bool,
) -> bool {
    if isolated {
        return false;
    }
    match platform {
        AutoStartPlatform::Darwin => true,
        AutoStartPlatform::Linux => enabled && !running,
        AutoStartPlatform::Win32 => false,
    }
}

// ─── Metadata helpers ────────────────────────────────────────────────────────

fn save_metadata(user_home: &Path, meta: &AutoStartMetadata) -> storage::Result<()> {
    let path = metadata_path(user_home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(meta)?;
    fs::write(path, body)?;
    Ok(())
}

pub fn load_metadata(user_home: &Path) -> Option<AutoStartMetadata> {
    let raw = fs::read_to_string(metadata_path(user_home)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn remove_metadata(user_home: &Path) {
    let path = metadata_path(user_home);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
}

// ─── Subprocess helpers ──────────────────────────────────────────────────────

struct CmdOut {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

fn run_sync(cmd: &[String]) -> Option<CmdOut> {
    let (prog, rest) = cmd.split_first()?;
    let out = crate::hidden_spawn::command(prog)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    Some(CmdOut {
        exit_code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn run_quiet(cmd: &[String]) {
    if let Some((prog, rest)) = cmd.split_first() {
        let _ = crate::hidden_spawn::command(prog)
            .args(rest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn probe(cmd: &[String]) -> Option<(i32, String)> {
    let (prog, rest) = cmd.split_first()?;
    let out = crate::hidden_spawn::command(prog)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

fn current_unix_uid() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::getuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

// ─── Platform registration ───────────────────────────────────────────────────

fn enable_macos(
    user_home: &Path,
    exe_path: &Path,
    config: &AutoStartConfig,
    skip_start: bool,
) -> storage::Result<String> {
    let plist_path = get_plist_path(user_home);
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent)?;
    }
    storage::platform_win::create_private_dir_all(&default_work_dir(user_home))?;
    let shell_path = env::var("PATH").ok();
    fs::write(
        &plist_path,
        generate_plist(config, user_home, exe_path, shell_path.as_deref()),
    )?;

    let plist_str = plist_path.to_string_lossy().into_owned();
    if !skip_start {
        let domain = format!("gui/{}", current_unix_uid());
        run_quiet(&[
            "launchctl".into(),
            "bootout".into(),
            domain.clone(),
            plist_str.clone(),
        ]);

        let bootstrap = run_sync(&[
            "launchctl".into(),
            "bootstrap".into(),
            domain,
            plist_str.clone(),
        ]);
        let bootstrap_ok = bootstrap.as_ref().is_some_and(|r| r.exit_code == 0);
        if !bootstrap_ok {
            let legacy = run_sync(&["launchctl".into(), "load".into(), plist_str.clone()]);
            let legacy_ok = legacy.as_ref().is_some_and(|r| r.exit_code == 0);
            if !legacy_ok {
                // Leave nothing registered: a plist that never loaded would still fire RunAtLoad.
                let _ = fs::remove_file(&plist_path);
                let err = legacy
                    .as_ref()
                    .map(|r| r.stderr.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        bootstrap
                            .as_ref()
                            .map(|r| r.stderr.trim())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("launchctl not available");
                return Err(format!("launchctl bootstrap failed: {err}").into());
            }
        }
    }

    save_metadata(
        user_home,
        &AutoStartMetadata {
            enabled: true,
            platform: AutoStartPlatform::Darwin.as_str().into(),
            service_path: plist_str.clone(),
            created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            config: config.clone(),
            task_version: None,
        },
    )?;

    Ok(plist_str)
}

fn disable_macos(user_home: &Path) {
    let plist_path = get_plist_path(user_home);
    let plist_str = plist_path.to_string_lossy().into_owned();
    let domain = format!("gui/{}", current_unix_uid());
    run_quiet(&[
        "launchctl".into(),
        "bootout".into(),
        domain,
        plist_str.clone(),
    ]);
    run_quiet(&["launchctl".into(), "unload".into(), plist_str]);
    if plist_path.exists() {
        let _ = fs::remove_file(&plist_path);
    }
    remove_metadata(user_home);
}

fn status_macos(user_home: &Path) -> AutoStartStatus {
    let plist_path = get_plist_path(user_home);
    let file_exists = plist_path.exists();
    let is_loaded = probe(&["launchctl".into(), "list".into()])
        .is_some_and(|(_, stdout)| stdout.contains(PLIST_LABEL));
    map_mac_status(file_exists, is_loaded, &plist_path)
}

fn enable_linux(
    user_home: &Path,
    exe_path: &Path,
    config: &AutoStartConfig,
    skip_start: bool,
) -> storage::Result<String> {
    let service_path = get_service_path(user_home);
    if let Some(parent) = service_path.parent() {
        fs::create_dir_all(parent)?;
    }
    storage::platform_win::create_private_dir_all(&default_work_dir(user_home))?;
    let path_env = env::var("PATH").ok();
    fs::write(
        &service_path,
        generate_systemd_service(config, user_home, exe_path, path_env.as_deref()),
    )?;

    let reload = run_sync(&[
        "systemctl".into(),
        "--user".into(),
        "daemon-reload".into(),
    ]);
    if reload.as_ref().is_none_or(|r| r.exit_code != 0) {
        let err = reload
            .as_ref()
            .map(|r| r.stderr.trim().to_string())
            .unwrap_or_else(|| "systemctl not found".into());
        return Err(format!("systemctl daemon-reload failed: {err}").into());
    }

    let enable = run_sync(&[
        "systemctl".into(),
        "--user".into(),
        "enable".into(),
        "ppm.service".into(),
    ]);
    if enable.as_ref().is_none_or(|r| r.exit_code != 0) {
        let err = enable
            .as_ref()
            .map(|r| r.stderr.trim().to_string())
            .unwrap_or_else(|| "systemctl not found".into());
        return Err(format!("systemctl enable failed: {err}").into());
    }

    if !skip_start {
        let start = run_sync(&[
            "systemctl".into(),
            "--user".into(),
            "start".into(),
            "ppm.service".into(),
        ]);
        if let Some(r) = start {
            if r.exit_code != 0 {
                log_error!("autostart", "systemctl --user start ppm.service failed (exit {}): {}",
                    r.exit_code,
                    r.stderr.trim()
                );
            }
        }
    }

    let user = env::var("USER").unwrap_or_default();
    let linger = run_sync(&["loginctl".into(), "enable-linger".into(), user.clone()]);
    if let Some(r) = linger {
        if r.exit_code != 0 {
            let reason = r.stderr.trim();
            let who = if user.is_empty() { "this user" } else { &user };
            log_warn!("autostart", "loginctl enable-linger failed (exit {}) — PPM will not start until {who} logs in{}",
                r.exit_code,
                if reason.is_empty() {
                    String::new()
                } else {
                    format!(": {reason}")
                }
            );
        }
    }

    let service_str = service_path.to_string_lossy().into_owned();
    save_metadata(
        user_home,
        &AutoStartMetadata {
            enabled: true,
            platform: AutoStartPlatform::Linux.as_str().into(),
            service_path: service_str.clone(),
            created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            config: config.clone(),
            task_version: None,
        },
    )?;
    Ok(service_str)
}

fn disable_linux(user_home: &Path) {
    run_quiet(&[
        "systemctl".into(),
        "--user".into(),
        "stop".into(),
        "ppm.service".into(),
    ]);
    run_quiet(&[
        "systemctl".into(),
        "--user".into(),
        "disable".into(),
        "ppm.service".into(),
    ]);
    let service_path = get_service_path(user_home);
    if service_path.exists() {
        let _ = fs::remove_file(&service_path);
    }
    run_quiet(&[
        "systemctl".into(),
        "--user".into(),
        "daemon-reload".into(),
    ]);
    remove_metadata(user_home);
}

fn status_linux(user_home: &Path) -> AutoStartStatus {
    let service_path = get_service_path(user_home);
    let file_exists = service_path.exists();
    let is_enabled = probe(&[
        "systemctl".into(),
        "--user".into(),
        "is-enabled".into(),
        "ppm.service".into(),
    ])
    .is_some_and(|(_, stdout)| stdout.trim() == "enabled");
    let is_active = probe(&[
        "systemctl".into(),
        "--user".into(),
        "is-active".into(),
        "ppm.service".into(),
    ])
    .is_some_and(|(_, stdout)| stdout.trim() == "active");

    let details = if !file_exists {
        "Not configured"
    } else if is_enabled && is_active {
        "Enabled and running"
    } else if is_enabled {
        "Enabled but not running"
    } else {
        "Service file exists but not enabled"
    };

    AutoStartStatus {
        enabled: is_enabled,
        running: is_active,
        platform: "linux (systemd)".into(),
        service_path: file_exists.then(|| service_path.to_string_lossy().into_owned()),
        details: details.into(),
    }
}

fn enable_windows(
    user_home: &Path,
    exe_path: &Path,
    config: &AutoStartConfig,
) -> storage::Result<String> {
    let launcher_path = get_launcher_path(user_home);
    let xml_path = get_task_xml_path(user_home);
    if let Some(parent) = launcher_path.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_work_dir(&default_data_dir(user_home))?;
    let launcher_str = launcher_path.to_string_lossy().into_owned();
    let xml_str = xml_path.to_string_lossy().into_owned();

    // Windows Script Host reads a file without a BOM in the ANSI code page: a path with a character outside it
    // (`C:\Users\Hiền`, `O’Brien`) reached wscript mangled and the task never started PPM, silently (TS ppm/236).
    fs::write(&launcher_path, encode_utf16le_bom(&generate_js_launcher(&build_watchdog_command(exe_path))))?;
    // Task Scheduler requires UTF-16LE with BOM (0xFF 0xFE).
    let xml = generate_task_xml(&launcher_str, &get_current_windows_user_id());
    fs::write(&xml_path, encode_utf16le_bom(&xml))?;

    let create_cmd = build_schtasks_create_command(&xml_str);
    let result = run_sync(&create_cmd);
    if result.as_ref().is_none_or(|r| r.exit_code != 0) {
        // Rollback both files so nothing half-registered remains on disk.
        let _ = fs::remove_file(&launcher_path);
        let _ = fs::remove_file(&xml_path);
        let err = result
            .as_ref()
            .map(|r| {
                let s = r.stderr.trim();
                if s.is_empty() {
                    r.stdout.trim()
                } else {
                    s
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or("schtasks not available");
        return Err(format!("schtasks create failed: {err}").into());
    }

    // Remove any legacy HKCU\...\Run entry, and the VBScript wrapper the task ran before (TS 0.27's, or an older one
    // of this build's): the task no longer names it.
    run_quiet(&build_reg_delete_command());
    let _ = fs::remove_file(get_vbs_path(user_home));

    save_metadata(
        user_home,
        &AutoStartMetadata {
            enabled: true,
            platform: AutoStartPlatform::Win32.as_str().into(),
            service_path: launcher_str.clone(),
            created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            config: config.clone(),
            task_version: Some(WINDOWS_TASK_VERSION),
        },
    )?;
    Ok(launcher_str)
}

fn disable_windows(user_home: &Path) {
    run_quiet(&build_schtasks_delete_command());
    run_quiet(&build_reg_delete_command());
    for path in [get_launcher_path(user_home), get_vbs_path(user_home)] {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
    }
    let xml_path = get_task_xml_path(user_home);
    if xml_path.exists() {
        let _ = fs::remove_file(&xml_path);
    }
    remove_metadata(user_home);
}

fn status_windows(user_home: &Path) -> AutoStartStatus {
    // This build's launcher, else the VBScript wrapper of a task registered before it (TS 0.27's).
    let service_path = [get_launcher_path(user_home), get_vbs_path(user_home)].into_iter().find(|p| p.exists());
    let task_exists = probe(&build_schtasks_query_command())
        .is_some_and(|(code, stdout)| code == 0 && stdout.contains(TASK_NAME));

    AutoStartStatus {
        enabled: task_exists,
        running: false,
        platform: "windows (Task Scheduler)".into(),
        service_path: service_path.map(|p| p.to_string_lossy().into_owned()),
        details: if task_exists {
            "Registered (will run at next logon)".into()
        } else {
            "Not configured".into()
        },
    }
}

// ─── Public API ──────────────────────────────────────────────────────────────

pub fn enable_autostart(
    user_home: &Path,
    exe_path: &Path,
    platform: AutoStartPlatform,
    config: &AutoStartConfig,
    skip_start: bool,
) -> storage::Result<String> {
    if let Some(ov) = isolated_home_override(user_home) {
        return Ok(skip_isolated("enable", &ov));
    }
    match platform {
        AutoStartPlatform::Darwin => enable_macos(user_home, exe_path, config, skip_start),
        AutoStartPlatform::Linux => enable_linux(user_home, exe_path, config, skip_start),
        AutoStartPlatform::Win32 => enable_windows(user_home, exe_path, config),
    }
}

pub fn disable_autostart(
    user_home: &Path,
    platform: AutoStartPlatform,
) -> storage::Result<String> {
    if let Some(ov) = isolated_home_override(user_home) {
        return Ok(skip_isolated("disable", &ov));
    }
    match platform {
        AutoStartPlatform::Darwin => disable_macos(user_home),
        AutoStartPlatform::Linux => disable_linux(user_home),
        AutoStartPlatform::Win32 => disable_windows(user_home),
    }
    Ok("Auto-start disabled. PPM will no longer start on boot.".into())
}

pub fn get_autostart_status(
    user_home: &Path,
    platform: AutoStartPlatform,
) -> AutoStartStatus {
    match platform {
        AutoStartPlatform::Darwin => status_macos(user_home),
        AutoStartPlatform::Linux => status_linux(user_home),
        AutoStartPlatform::Win32 => status_windows(user_home),
    }
}

/// Detect an outdated Linux systemd unit (missing `Type=notify` or still using `Restart=on-failure`).
pub fn is_autostart_unit_stale(user_home: &Path, platform: AutoStartPlatform) -> bool {
    if platform != AutoStartPlatform::Linux {
        return false;
    }
    let path = get_service_path(user_home);
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    !content.contains("Type=notify") || content.contains("Restart=on-failure")
}

/// The files a TS 0.27 autostart entry runs with bun (`autostart-generator.ts`): systemd and launchd run the
/// supervisor, the Windows task the CLI entry. In the npm package of this build both are the launcher that starts
/// this binary (`scripts/npm-packages.ts`).
const TS_ENTRY_SUFFIXES: [&str; 2] = ["/src/services/supervisor.ts", "/src/index.ts"];

/// True when a unit or plist runs one of TS 0.27's entry files rather than this binary.
pub fn runs_ts_entry(content: &str) -> bool {
    content
        .split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
        .any(|tok| TS_ENTRY_SUFFIXES.iter().any(|s| tok.replace('\\', "/").ends_with(s)))
}

/// True when this machine's autostart entry for `platform` was written by TS 0.27 (`runs_ts_entry`).
pub fn autostart_runs_ts_entry(user_home: &Path, platform: AutoStartPlatform) -> bool {
    let path = match platform {
        AutoStartPlatform::Linux => get_service_path(user_home),
        AutoStartPlatform::Darwin => get_plist_path(user_home),
        AutoStartPlatform::Win32 => get_vbs_path(user_home),
    };
    fs::read(path).is_ok_and(|raw| runs_ts_entry(&decode_text_file(&raw)))
}

/// A text file as Windows tools write it: UTF-16LE after a `FF FE` mark (the `run-ppm.vbs` both builds write since TS
/// ppm/236), else UTF-8.
fn decode_text_file(raw: &[u8]) -> String {
    match raw {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(raw).into_owned(),
    }
}

/// Return the config of a Windows task registered with an older `taskVersion`, or `None`.
pub fn stale_windows_task_config(user_home: &Path) -> Option<AutoStartConfig> {
    let meta = load_metadata(user_home)?;
    if !meta.enabled || meta.platform != "win32" {
        return None;
    }
    (meta.task_version.unwrap_or(1) < WINDOWS_TASK_VERSION).then_some(meta.config)
}

// ─── CLI dispatch (`ppm-server autostart ...`) ───────────────────────────────

/// Commander's spellings of an option's value: `--port=8080`, `--profile=dev`, `-p8080`. A token
/// that is itself the value of the option before it is left alone.
fn expand_inline_option_values(rest: &[String]) -> Vec<String> {
    const VALUE_FLAGS: [&str; 4] = ["--port", "--host", "--profile", "--platform"];
    let mut out = Vec::with_capacity(rest.len());
    let mut it = rest.iter();
    while let Some(tok) = it.next() {
        if let Some((flag, value)) = tok.split_once('=') {
            if VALUE_FLAGS.contains(&flag) {
                out.push(flag.to_owned());
                out.push(value.to_owned());
                continue;
            }
        }
        if let Some(value) = tok.strip_prefix("-p").filter(|v| !v.is_empty() && !v.starts_with('-')) {
            out.push("-p".to_owned());
            out.push(value.to_owned());
            continue;
        }
        out.push(tok.clone());
        if VALUE_FLAGS.contains(&tok.as_str()) || tok == "-p" {
            if let Some(value) = it.next() {
                out.push(value.clone());
            }
        }
    }
    out
}

/// `ppm [--profile x] autostart <enable|disable|status|check-stale>`; `chosen_profile` is the
/// profile picked before the command (`--profile`/`PPM_PROFILE`), which `enable --profile` must
/// agree with (TS `commandProfile(options.profile, getDbProfile())`).
pub fn run_autostart_cli(args: &[String], chosen_profile: Option<&str>) -> storage::Result<()> {
    let sub = args.get(2).map(String::as_str).unwrap_or("");
    let expanded = expand_inline_option_values(args.get(3..).unwrap_or(&[]));
    let rest = expanded.as_slice();

    let mut platform_override: Option<AutoStartPlatform> = None;
    let mut port: Option<u16> = None;
    let mut host: Option<String> = None;
    let mut share = false;
    let mut profile: Option<String> = None;
    let mut minimal = false;
    let mut skip_start = false;
    let mut as_json = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-p" | "--port" => {
                i += 1;
                let v = rest.get(i).ok_or("--port requires a value")?;
                port = Some(v.parse::<u16>().map_err(|_| format!("Invalid port: {v}"))?);
            }
            "--host" => {
                i += 1;
                host = Some(rest.get(i).ok_or("--host requires a value")?.clone());
            }
            "-s" | "--share" => share = true,
            "--profile" => {
                i += 1;
                profile = Some(rest.get(i).ok_or("--profile requires a value")?.clone());
            }
            "--minimal" => minimal = true,
            "--skip-start" => skip_start = true,
            "--json" => as_json = true,
            "--platform" => {
                i += 1;
                let v = rest.get(i).ok_or("--platform requires a value")?;
                platform_override = Some(
                    AutoStartPlatform::parse(v)
                        .ok_or_else(|| format!("Unsupported platform: {v}"))?,
                );
            }
            other => return Err(format!("Unknown autostart flag: {other}").into()),
        }
        i += 1;
    }

    let platform = platform_override
        .or_else(AutoStartPlatform::current)
        .ok_or("Auto-start not supported on this platform")?;
    let user_home = user_home_dir()?;

    // TS prints `  PPM v<version>` before every command's action unless it asked for `--json` (Commander's
    // `preAction` hook); `check-stale` is this build's own and prints JSON only.
    if !as_json && matches!(sub, "enable" | "disable" | "status") {
        crate::cli::print_banner();
    }

    match sub {
        "enable" => {
            let profile = match crate::cli::profile_argv::command_profile(profile.as_deref(), chosen_profile) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("  ✗  {e}");
                    std::process::exit(1);
                }
            };
            let ctx = crate::cli::client::CliContext::from_profile(profile.clone(), None)?;
            let (port, host) = match enable_port_and_host(port, host, &ctx) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("  ✗  {e}");
                    std::process::exit(1);
                }
            };
            let exe_path = env::current_exe()?;
            let cfg = AutoStartConfig {
                port,
                host,
                share,
                profile,
                minimal,
            };
            if !as_json {
                println!("  Registering auto-start...\n");
            }
            let result = match enable_autostart(&user_home, &exe_path, platform, &cfg, skip_start) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("  ✗  Failed to enable auto-start: {e}\n");
                    std::process::exit(1);
                }
            };
            if as_json {
                println!("{}", json!({ "ok": true, "result": result }));
            } else {
                print!("{}", enabled_text(&result, cfg.port, cfg.share, platform));
            }
            Ok(())
        }
        "disable" => {
            let msg = match disable_autostart(&user_home, platform) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("  ✗  Failed to disable auto-start: {e}\n");
                    std::process::exit(1);
                }
            };
            if as_json {
                println!("{}", json!({ "ok": true, "result": msg }));
            } else {
                println!("  ✓  {msg}\n");
            }
            Ok(())
        }
        "status" => {
            let st = get_autostart_status(&user_home, platform);
            if as_json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print!("{}", status_text(&st));
            }
            Ok(())
        }
        "check-stale" => {
            let linux_stale = is_autostart_unit_stale(&user_home, platform);
            let win_stale = if platform == AutoStartPlatform::Win32 {
                stale_windows_task_config(&user_home)
            } else {
                None
            };
            println!(
                "{}",
                json!({
                    "linuxStale": linux_stale,
                    "staleWindowsConfig": win_stale,
                })
            );
            Ok(())
        }
        other => Err(format!("Unknown autostart subcommand: {other}").into()),
    }
}

/// What `ppm autostart enable` prints once registered, as TS 0.27's `autostart.ts` does (the "Registering" line and
/// the banner come before). `service` is what the registration answered: the unit/plist/task path, or why an
/// isolated home was skipped.
fn enabled_text(service: &str, port: u16, share: bool, platform: AutoStartPlatform) -> String {
    let mut out = format!("  ✓  Auto-start enabled\n     Service: {service}\n     Port: {port}\n");
    if share {
        out.push_str("     Tunnel: enabled\n");
    }
    out.push_str("\n  PPM will start automatically on boot.\n");
    match platform {
        AutoStartPlatform::Darwin => out.push_str(
            "\n  Note: On macOS Ventura+, you may need to allow PPM in\n  System Settings > General > Login Items.\n",
        ),
        AutoStartPlatform::Linux => out.push_str(
            "\n  Note: 'loginctl enable-linger' was called to allow\n  boot-time start without login.\n",
        ),
        AutoStartPlatform::Win32 => {}
    }
    out.push('\n');
    out
}

/// What `ppm autostart status` prints without `--json`, as TS 0.27 does.
fn status_text(st: &AutoStartStatus) -> String {
    let yes = |b: bool| if b { "yes" } else { "no" };
    let mut out = format!(
        "\n  Auto-start status\n\n  Platform:  {}\n  Enabled:   {}\n  Running:   {}\n",
        st.platform,
        yes(st.enabled),
        yes(st.running)
    );
    if let Some(p) = &st.service_path {
        out.push_str(&format!("  Service:   {p}\n"));
    }
    out.push_str(&format!("  Details:   {}\n\n", st.details));
    out
}

/// The port and host `autostart enable` registers: the flags, else what the chosen profile's database is configured
/// with, as TS reads them (`configService.get("port")`, `configService.get("host") ?? "0.0.0.0"`). A database not
/// made yet gives TS's defaults, 8080 and 0.0.0.0. Read-only: enabling autostart never creates or migrates it.
fn enable_port_and_host(
    port: Option<u16>,
    host: Option<String>,
    ctx: &crate::cli::client::CliContext,
) -> Result<(u16, String), String> {
    let port = match port {
        Some(p) => p,
        None => ctx.read_db_auth_and_port()?.2,
    };
    let host = match host {
        Some(h) => h,
        None => crate::cli::lifecycle::read_db_host(&ctx.home, &ctx.db_file)?,
    };
    Ok((port, host))
}

// ─── Escaping helpers ────────────────────────────────────────────────────────

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn shell_escape(s: &str) -> String {
    if s.chars().any(|c| c == '"' || c.is_whitespace()) {
        format!("\"{}\"", s.replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch run (its own `HOME`, `USERPROFILE` and `PPM_HOME`) may never touch the account's `\PPM` task: only the
    /// account's own `<profile>\.ppm` may, and an unreadable profile refuses (ppm/285).
    #[test]
    fn only_the_accounts_own_data_folder_may_touch_the_windows_task() {
        let profile = Path::new("/Users/pc");
        assert_eq!(not_the_accounts_folder(&profile.join(".ppm"), Some(profile), ".ppm"), None);
        let scratch = Path::new("/scratch/ppm285/.ppm");
        assert!(not_the_accounts_folder(scratch, Some(profile), ".ppm").unwrap().contains("not this account's"));
        assert!(not_the_accounts_folder(&profile.join(".ppm-rs"), Some(profile), ".ppm").is_some());
        assert!(not_the_accounts_folder(&profile.join(".ppm"), None, ".ppm").is_some());
    }

    /// On Windows the profile comes from Windows itself, so a scratch `HOME`/`USERPROFILE` cannot move it, and a
    /// scratch data folder is refused whatever those variables say.
    #[cfg(windows)]
    #[test]
    fn the_windows_profile_is_read_from_windows_and_a_scratch_folder_is_refused() {
        let profile = account_profile_dir().expect("Windows names the account's profile");
        assert!(profile.join("NTUSER.DAT").exists() || profile.is_dir(), "{}", profile.display());
        let scratch = tempfile::tempdir().unwrap();
        assert!(not_the_accounts_folder(&scratch.path().join(".ppm"), Some(&profile), ".ppm").is_some());
    }

    /// A unit or plist TS 0.27 wrote (the generator's own output, with an npm global path) is told apart from one
    /// this binary wrote, so the supervisor rewrites the first and leaves the second alone (ppm/95 T3).
    #[test]
    fn a_ts_autostart_entry_is_told_apart_from_one_this_binary_wrote() {
        let pkg = "/home/u/.bun/install/global/node_modules/@hienlh/ppm";
        let ts_unit = format!(
            "[Service]\nType=notify\nNotifyAccess=all\nExecStart=/home/u/.bun/bin/bun run {pkg}/src/services/supervisor.ts \
             __supervise__ 8080 0.0.0.0 --share\nRestart=always\n"
        );
        assert!(runs_ts_entry(&ts_unit));
        let ts_plist = format!(
            "<key>ProgramArguments</key>\n    <array>\n        <string>/opt/homebrew/bin/bun</string>\n        \
             <string>run</string>\n        <string>{pkg}/src/services/supervisor.ts</string>\n        \
             <string>__supervise__</string>\n    </array>"
        );
        assert!(runs_ts_entry(&ts_plist));
        assert!(runs_ts_entry("ExecStart=\"/home/my user/.bun/bin/bun\" run \"/home/my user/lib/node_modules/@hienlh/ppm/src/index.ts\" __ensure_supervisor__"));
        assert!(runs_ts_entry(r"C:\Users\u\.bun\bin\bun.exe run C:\Users\u\node_modules\@hienlh\ppm\src\index.ts"));

        let home = Path::new("/home/u");
        let cfg = AutoStartConfig { port: 8080, host: "0.0.0.0".into(), share: true, profile: None, minimal: false };
        let exe = Path::new("/home/u/.bun/install/global/node_modules/@hienlh/ppm-linux-x64/ppm");
        assert!(!runs_ts_entry(&generate_systemd_service(&cfg, home, exe, Some("/usr/bin"))));
        assert!(!runs_ts_entry(&generate_plist(&cfg, home, exe, Some("/usr/bin"))));
        // A project of the user's own named like the file is not an entry: the whole path must end with it.
        assert!(!runs_ts_entry("ExecStart=/usr/bin/ppm __supervise__ 8080 0.0.0.0\n# see /src/services/supervisor.ts.bak"));

        let dir = tempfile::tempdir().unwrap();
        assert!(!autostart_runs_ts_entry(dir.path(), AutoStartPlatform::Linux));
        let unit = get_service_path(dir.path());
        fs::create_dir_all(unit.parent().unwrap()).unwrap();
        fs::write(&unit, &ts_unit).unwrap();
        assert!(autostart_runs_ts_entry(dir.path(), AutoStartPlatform::Linux));
        assert!(!autostart_runs_ts_entry(dir.path(), AutoStartPlatform::Darwin));
        let plist = get_plist_path(dir.path());
        fs::create_dir_all(plist.parent().unwrap()).unwrap();
        fs::write(&plist, &ts_plist).unwrap();
        assert!(autostart_runs_ts_entry(dir.path(), AutoStartPlatform::Darwin));
        assert!(!autostart_runs_ts_entry(dir.path(), AutoStartPlatform::Win32));
    }

    /// What `autostart enable` and `status` print, as TS 0.27's `autostart.ts` writes it on each platform (ppm/95 C3;
    /// the Linux text is also compared byte for byte with TS's own CLI in tests/contracts/p15-autostart.mjs).
    #[test]
    fn enable_and_status_print_what_ts_prints() {
        assert_eq!(
            enabled_text("/h/Library/LaunchAgents/com.hienlh.ppm.plist", 8413, false, AutoStartPlatform::Darwin),
            "  ✓  Auto-start enabled\n     Service: /h/Library/LaunchAgents/com.hienlh.ppm.plist\n     Port: 8413\n\
             \n  PPM will start automatically on boot.\n\
             \n  Note: On macOS Ventura+, you may need to allow PPM in\n  System Settings > General > Login Items.\n\n"
        );
        assert_eq!(
            enabled_text("C:\\x\\run-ppm.vbs", 8080, true, AutoStartPlatform::Win32),
            "  ✓  Auto-start enabled\n     Service: C:\\x\\run-ppm.vbs\n     Port: 8080\n     Tunnel: enabled\n\
             \n  PPM will start automatically on boot.\n\n"
        );
        assert!(enabled_text("/u", 1, false, AutoStartPlatform::Linux)
            .ends_with("\n  Note: 'loginctl enable-linger' was called to allow\n  boot-time start without login.\n\n"));
        let st = AutoStartStatus {
            enabled: true,
            running: false,
            platform: "darwin (launchd)".into(),
            service_path: None,
            details: "Plist exists but not loaded".into(),
        };
        assert_eq!(
            status_text(&st),
            "\n  Auto-start status\n\n  Platform:  darwin (launchd)\n  Enabled:   yes\n  Running:   no\n\
             \x20 Details:   Plist exists but not loaded\n\n"
        );
    }

    /// `autostart enable` without `--port` registers the port the server is configured with, as TS does, never 8080
    /// (ppm/95 C2): a unit on the wrong port starts a PPM nobody can reach at its usual address.
    #[test]
    fn enable_takes_port_and_host_from_the_profile_config_unless_given() {
        use crate::{basic::settings_store, cli::client::CliContext};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-rs");
        let ctx = |db_file: &str| CliContext {
            home: home.clone(),
            profile: None,
            db_file: db_file.into(),
            db_path: home.join(db_file),
            strict_instance: None,
        };
        // No database yet: TS's defaults, and nothing is created.
        assert_eq!(enable_port_and_host(None, None, &ctx("ppm-rs.db")).unwrap(), (8080, "0.0.0.0".into()));
        assert!(!home.join("ppm-rs.db").exists());

        storage::platform_win::create_private_dir_all(&home).unwrap();
        {
            let db = storage::open_db_file(&home, "ppm-rs.db", None).unwrap();
            settings_store::put(&db, "port", &json!(8531)).unwrap();
            settings_store::put(&db, "host", &json!("127.0.0.1")).unwrap();
            let dev = storage::open_db_file(&home, "ppm.dev.db", None).unwrap();
            settings_store::put(&dev, "port", &json!(8533)).unwrap();
        }
        assert_eq!(enable_port_and_host(None, None, &ctx("ppm-rs.db")).unwrap(), (8531, "127.0.0.1".into()));
        // Each profile reads its own database; a profile with no host set listens on 0.0.0.0.
        assert_eq!(enable_port_and_host(None, None, &ctx("ppm.dev.db")).unwrap(), (8533, "0.0.0.0".into()));
        // The flags win.
        assert_eq!(
            enable_port_and_host(Some(8541), Some("0.0.0.0".into()), &ctx("ppm-rs.db")).unwrap(),
            (8541, "0.0.0.0".into())
        );
        assert_eq!(enable_port_and_host(Some(8541), None, &ctx("ppm-rs.db")).unwrap(), (8541, "127.0.0.1".into()));
    }

    #[test]
    fn inline_option_values_follow_commander() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            expand_inline_option_values(&v(&["--profile=dev", "--port=8080", "--host=0.0.0.0", "-p9090", "--minimal"])),
            v(&["--profile", "dev", "--port", "8080", "--host", "0.0.0.0", "-p", "9090", "--minimal"])
        );
        // The value of `--host` is left alone even when it looks like an option.
        assert_eq!(
            expand_inline_option_values(&v(&["--host", "--port=1", "--share"])),
            v(&["--host", "--port=1", "--share"])
        );
        // Boolean flags take no `=value`: it stays one (unknown) token.
        assert_eq!(expand_inline_option_values(&v(&["--minimal=1"])), v(&["--minimal=1"]));
    }

    fn sample_cfg() -> AutoStartConfig {
        AutoStartConfig {
            port: 3210,
            host: "0.0.0.0".into(),
            share: false,
            profile: None,
            minimal: false,
        }
    }

    #[test]
    fn build_exec_and_watchdog_commands_match_ts_shape() {
        let exe = Path::new("/opt/ppm/ppm-server");
        assert_eq!(
            build_exec_command(exe, &sample_cfg()),
            vec!["/opt/ppm/ppm-server", "__supervise__", "3210", "0.0.0.0"]
        );
        let full = AutoStartConfig {
            port: 8413,
            host: "127.0.0.1".into(),
            share: true,
            profile: Some("dev".into()),
            minimal: true,
        };
        assert_eq!(
            build_exec_command(exe, &full),
            vec![
                "/opt/ppm/ppm-server",
                "__supervise__",
                "8413",
                "127.0.0.1",
                "dev",
                "--share",
                "--minimal"
            ]
        );
        assert_eq!(
            build_watchdog_command(exe),
            vec!["/opt/ppm/ppm-server", "__ensure_supervisor__"]
        );
    }

    #[test]
    fn generate_systemd_unit_has_notify_restart_always_and_bun_path() {
        let dir = tempfile::tempdir().unwrap();
        let bun_bin = dir.path().join(".bun").join("bin");
        fs::create_dir_all(&bun_bin).unwrap();
        let bun_name = if cfg!(windows) { "bun.exe" } else { "bun" };
        fs::write(bun_bin.join(bun_name), "#!/bin/sh\n").unwrap();

        let unit = generate_systemd_service(
            &sample_cfg(),
            dir.path(),
            Path::new("/opt/ppm/ppm-server"),
            None,
        );
        assert!(unit.contains("Type=notify"));
        assert!(unit.contains("NotifyAccess=all"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("RestartSec=3"));
        assert!(unit.contains("TimeoutStartSec=60"));
        assert!(unit.contains("TimeoutStopSec=10"));
        assert!(unit.contains("KillMode=mixed"));
        assert!(unit.contains("ExecStart=/opt/ppm/ppm-server __supervise__ 3210 0.0.0.0"));
        let local_bin = dir.path().join(".local").join("bin");
        let line = format!("Environment=\"PATH={}:{}:/usr/local/bin:/usr/bin:/bin\"", bun_bin.to_string_lossy(), local_bin.to_string_lossy());
        assert!(unit.contains(&line.replace('\\', "\\\\")), "{unit}");
        assert!(unit.contains("WantedBy=default.target"));
    }

    /// The `PATH=` value of a unit's `Environment=` line, still escaped as systemd reads it.
    #[cfg(unix)]
    fn unit_path(unit: &str) -> &str {
        unit.lines()
            .find_map(|l| l.strip_prefix("Environment=\"PATH=")?.strip_suffix('"'))
            .unwrap_or_else(|| panic!("unit has no PATH line:\n{unit}"))
    }

    #[cfg(unix)]
    fn unit_for(user_home: &str, path_env: Option<&str>) -> String {
        generate_systemd_service(&sample_cfg(), Path::new(user_home), Path::new("/opt/ppm/ppm-server"), path_env)
    }

    /// Claude Code installs itself in `~/.local/bin`, so the service must find it there with or without bun (ppm/274).
    #[cfg(unix)]
    #[test]
    fn systemd_path_has_the_local_bin_without_bun_and_without_a_caller_path() {
        assert_eq!(unit_path(&unit_for("/home/u", None)), "/home/u/.local/bin:/usr/local/bin:/usr/bin:/bin");
    }

    #[cfg(unix)]
    #[test]
    fn systemd_path_keeps_the_callers_other_folders_after_the_system_ones() {
        let caller = "/home/u/.nvm/bin:/home/u/.local/bin:relative/bin::/tmp/x/bin:/var/tmp/y:/dev/shm/z:/run/user/1000/fnm\
                      :/home/u/.ppm/bin/chat-session-shell/path:/usr/bin:/usr/sbin:/home/u/.cargo/bin:/home/u/.nvm/bin\
                      :/run/current-system/sw/bin:/tmpfiles/bin";
        assert_eq!(
            unit_path(&unit_for("/home/u", Some(caller))),
            "/home/u/.local/bin:/usr/local/bin:/usr/bin:/bin:/home/u/.nvm/bin:/usr/sbin:/home/u/.cargo/bin\
             :/run/current-system/sw/bin:/tmpfiles/bin"
        );
    }

    /// The self-heal and the TS takeover generate the unit again from inside the service, with the old unit's `PATH`.
    #[cfg(unix)]
    #[test]
    fn systemd_path_is_the_same_when_generated_again_from_its_own_path() {
        let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let bun_bin = home.path().join(".bun").join("bin");
        fs::create_dir_all(&bun_bin).unwrap();
        fs::write(bun_bin.join("bun"), "#!/bin/sh\n").unwrap();
        let home = home.path().to_str().unwrap();
        let caller = format!("/opt/tools/bin:{home}/.bun/bin:/usr/bin:/home/u/.cargo/bin");

        let first = unit_path(&unit_for(home, Some(&caller))).to_owned();
        assert_eq!(
            first,
            format!("{home}/.bun/bin:{home}/.local/bin:/usr/local/bin:/usr/bin:/bin:/opt/tools/bin:/home/u/.cargo/bin")
        );
        assert_eq!(unit_path(&unit_for(home, Some(&first))), first);
    }

    /// Inside `Environment="…"` systemd reads `%` as a specifier and `\` and `"` as escapes.
    #[cfg(unix)]
    #[test]
    fn systemd_path_escapes_what_systemd_would_read_as_syntax() {
        let unit = unit_for(r#"/home/My "u" 100%"#, Some("/opt/a\\b:/opt/it's here:/opt/bad\x01dir"));
        assert_eq!(
            unit_path(&unit),
            r#"/home/My \"u\" 100%%/.local/bin:/usr/local/bin:/usr/bin:/bin:/opt/a\\b:/opt/it's here"#
        );
    }

    #[test]
    fn generate_plist_and_build_launchd_path_preserve_order_and_omit_abandon() {
        let path = build_launchd_path(Some("/opt/homebrew/bin:/Users/me/.nvm/bin:/usr/bin"));
        let parts: Vec<&str> = path.split(':').collect();
        assert!(
            parts.iter().position(|&p| p == "/opt/homebrew/bin").unwrap()
                < parts.iter().position(|&p| p == "/Users/me/.nvm/bin").unwrap()
        );
        assert_eq!(parts.iter().filter(|&&p| p == "/opt/homebrew/bin").count(), 1);
        assert_eq!(parts.iter().filter(|&&p| p == "/usr/bin").count(), 1);
        assert!(parts.contains(&"/usr/sbin"));
        assert!(!parts.contains(&""));

        let fallback = build_launchd_path(None);
        for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            assert!(fallback.split(':').any(|p| p == d));
        }

        let dir = tempfile::tempdir().unwrap();
        let plist = generate_plist(
            &sample_cfg(),
            dir.path(),
            Path::new("/opt/ppm/ppm-server"),
            Some("/custom/bin:/usr/bin"),
        );
        assert!(plist.starts_with("<?xml version=\"1.0\""));
        assert!(plist.contains("<string>com.hienlh.ppm</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(plist.contains("<key>KeepAlive</key>\n    <true/>"));
        assert!(!plist.contains("<key>AbandonProcessGroup</key>"));
        assert!(!plist.contains("<key>SuccessfulExit</key>"));
        assert!(plist.contains("ppm-launchd.log</string>"));
        assert!(plist.contains("<key>ThrottleInterval</key>\n    <integer>10</integer>"));
    }

    #[test]
    fn generate_js_launcher_and_windows_task_xml_and_utf16le_bom() {
        // JScript, not VBScript (absent on new Windows 11 installs): hidden (0), not waited for (false), and a failed
        // start caught rather than shown. Backslashes and quotes are escaped for a JScript string.
        let js = generate_js_launcher(&[r"C:\b\ppm.exe".into(), "__ensure_supervisor__".into()]);
        assert_eq!(
            js,
            "try {\n  new ActiveXObject(\"WScript.Shell\").Run(\"\\\"C:\\\\b\\\\ppm.exe\\\" __ensure_supervisor__\", 0, false);\n} catch (e) {}\n"
        );
        assert!(!js.contains("__supervise__"));
        // A folder outside the ANSI code page stays whole (the file is written as UTF-16 with a BOM).
        let js = generate_js_launcher(&[r"C:\Users\Hiền\.ppm\bin\ppm.exe".into(), "__ensure_supervisor__".into()]);
        assert!(js.contains(r#"Run("\"C:\\Users\\Hiền\\.ppm\\bin\\ppm.exe\" __ensure_supervisor__", 0, false)"#), "{js}");

        assert_eq!(
            get_windows_user_id_from(Some("alice"), Some("MYPC"), Some("BOX")),
            r"MYPC\alice"
        );
        assert_eq!(
            get_windows_user_id_from(Some("alice"), None, Some("BOX")),
            r"BOX\alice"
        );
        assert_eq!(get_windows_user_id_from(Some("alice"), None, None), "alice");

        let xml = generate_task_xml(r"C:\a&b\run-ppm.js", r"MYPC\alice");
        assert!(xml.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#));
        assert!(xml.contains(r"<UserId>MYPC\alice</UserId>"));
        assert!(xml.contains("<Interval>PT2M</Interval>"));
        // A stuck run is stopped so the next 2-minute check can start (IgnoreNew skips checks while one runs).
        assert!(xml.contains("<ExecutionTimeLimit>PT5M</ExecutionTimeLimit>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<AllowHardTerminate>true</AllowHardTerminate>"));
        assert!(xml.contains("<Priority>5</Priority>"));
        assert!(xml.contains("<Command>wscript.exe</Command>"));
        // The engine is named (the .js association may be an editor) and errors stay quiet (no box left waiting).
        assert!(xml.contains(r#"<Arguments>//B //Nologo //E:JScript "C:\a&amp;b\run-ppm.js"</Arguments>"#));
        assert!(!xml.contains("<WorkingDirectory>"));

        let encoded = encode_utf16le_bom(&xml);
        assert_eq!(&encoded[..2], &[0xFF, 0xFE]);
        let units: Vec<u16> = encoded[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), xml);
    }

    #[test]
    fn mac_status_split_and_should_start_via_service_match_ts() {
        let p = Path::new("/tmp/ppm.plist");
        let unloaded = map_mac_status(true, false, p);
        assert!(unloaded.enabled);
        assert!(!unloaded.running);
        assert_eq!(unloaded.details, "Plist exists but not loaded");

        let absent = map_mac_status(false, false, p);
        assert!(!absent.enabled);
        assert_eq!(absent.service_path, None);

        assert!(should_start_via_service(AutoStartPlatform::Darwin, false, false, false));
        assert!(should_start_via_service(AutoStartPlatform::Darwin, true, true, false));
        assert!(should_start_via_service(AutoStartPlatform::Linux, true, false, false));
        assert!(!should_start_via_service(AutoStartPlatform::Linux, false, false, false));
        assert!(!should_start_via_service(AutoStartPlatform::Linux, true, true, false));
        assert!(!should_start_via_service(AutoStartPlatform::Win32, true, false, false));
        assert!(!should_start_via_service(AutoStartPlatform::Darwin, true, false, true));
        assert!(!should_start_via_service(AutoStartPlatform::Linux, true, false, true));
    }

    #[test]
    fn stale_linux_unit_and_stale_windows_task_detection_work_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_autostart_unit_stale(dir.path(), AutoStartPlatform::Linux));
        let unit = get_service_path(dir.path());
        fs::create_dir_all(unit.parent().unwrap()).unwrap();
        fs::write(&unit, "[Service]\nType=notify\nRestart=always\n").unwrap();
        assert!(!is_autostart_unit_stale(dir.path(), AutoStartPlatform::Linux));
        fs::write(&unit, "[Service]\nType=simple\nRestart=always\n").unwrap();
        assert!(is_autostart_unit_stale(dir.path(), AutoStartPlatform::Linux));
        fs::write(&unit, "[Service]\nType=notify\nRestart=on-failure\n").unwrap();
        assert!(is_autostart_unit_stale(dir.path(), AutoStartPlatform::Linux));
        assert!(!is_autostart_unit_stale(dir.path(), AutoStartPlatform::Darwin));

        // Windows stale task version
        assert_eq!(stale_windows_task_config(dir.path()), None);
        save_metadata(
            dir.path(),
            &AutoStartMetadata {
                enabled: true,
                platform: AutoStartPlatform::Win32.as_str().into(),
                service_path: r"C:\u\.ppm-rs\run-ppm.vbs".into(),
                created_at: "2026-12-03T00:00:00.000Z".into(),
                config: sample_cfg(),
                task_version: Some(1),
            },
        )
        .unwrap();
        assert_eq!(stale_windows_task_config(dir.path()), Some(sample_cfg()));

        // A task TS 0.27 registered (version 2: no `On Error Resume Next`, no run time limit) is re-registered.
        save_metadata(
            dir.path(),
            &AutoStartMetadata {
                enabled: true,
                platform: AutoStartPlatform::Win32.as_str().into(),
                service_path: r"C:\u\.ppm\run-ppm.vbs".into(),
                created_at: "2026-12-03T00:00:00.000Z".into(),
                config: sample_cfg(),
                task_version: Some(2),
            },
        )
        .unwrap();
        assert_eq!(stale_windows_task_config(dir.path()), Some(sample_cfg()));

        save_metadata(
            dir.path(),
            &AutoStartMetadata {
                enabled: true,
                platform: AutoStartPlatform::Win32.as_str().into(),
                service_path: r"C:\u\.ppm-rs\run-ppm.vbs".into(),
                created_at: "2026-12-03T00:00:00.000Z".into(),
                config: sample_cfg(),
                task_version: Some(WINDOWS_TASK_VERSION),
            },
        )
        .unwrap();
        assert_eq!(stale_windows_task_config(dir.path()), None);
    }

    #[test]
    fn service_units_use_a_dedicated_work_directory_outside_release_and_data_root() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = default_data_dir(dir.path());
        let expected_work = data_dir.join("work");
        let exe = Path::new("/opt/ppm/ppm-server");

        // Linux user unit uses systemd's `-` prefix so a deleted `<data_dir>/work` does not
        // abort startup with 200/CHDIR; `run_supervisor` recreates and enters it before `__serve__`.
        let unit = generate_systemd_service(&sample_cfg(), dir.path(), exe, None);
        assert!(
            unit.contains(&format!("WorkingDirectory=-{}\n", expected_work.to_string_lossy())),
            "systemd unit must point WorkingDirectory to -<data_dir>/work:\n{unit}"
        );

        // macOS launchd has no non-fatal WorkingDirectory fallback; keep `<data_dir>` (already
        // required for `ppm-launchd.log`) so launchd always starts `ppm __supervise__`, which
        // recreates and enters `<home>/work` before spawning `__serve__`.
        let plist = generate_plist(&sample_cfg(), dir.path(), exe, Some("/usr/bin"));
        assert!(
            plist.contains(&format!(
                "<key>WorkingDirectory</key>\n    <string>{}</string>",
                escape_xml(&data_dir.to_string_lossy())
            )),
            "launchd plist must keep tolerant WorkingDirectory=<data_dir>:\n{plist}"
        );

        // Windows Task Scheduler fails CreateProcess with 0x8007010B if `<WorkingDirectory>` is
        // missing; omit it so `__ensure_supervisor__` and `run_supervisor` recreate and enter `<home>\\work`.
        let xml = generate_task_xml(&data_dir.join("run-ppm.vbs").to_string_lossy(), r"MYPC\alice");
        assert!(
            !xml.contains("<WorkingDirectory>"),
            "Windows task XML must omit <WorkingDirectory> so missing work\\ never blocks watchdog:\n{xml}"
        );

        let rs_unit = include_str!("../../../scripts/ppm-rs.service");
        let work_line = rs_unit
            .lines()
            .find(|l| l.starts_with("WorkingDirectory="))
            .expect("scripts/ppm-rs.service must declare WorkingDirectory=");
        assert!(!work_line.contains("ppm-rs-release"), "live unit still runs inside release dir: {work_line}");
        assert!(rs_unit.contains("StateDirectory=ppm-rs/work\n"), "live unit must declare StateDirectory=ppm-rs/work");
        assert!(rs_unit.contains("StateDirectoryMode=0700\n"), "live unit must declare StateDirectoryMode=0700");
        assert_eq!(work_line, "WorkingDirectory=%S/ppm-rs/work");
    }
}
