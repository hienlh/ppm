//! Android SDK discovery, AVD listing, system image scanning, and host capabilities
//! (`android-flag.ts`, `sdk-discovery.ts`, `avd-list.ts`, `system-images.ts`, `android-capabilities.ts`).
use crate::media_h264;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

pub fn is_android_enabled_value(raw: Option<&str>) -> bool {
    let v = raw.map(|s| s.trim().to_ascii_lowercase());
    matches!(v.as_deref(), Some("1" | "true"))
}

pub fn is_android_enabled() -> bool {
    is_android_enabled_value(env::var("ANDROID_EMULATOR_ENABLED").ok().as_deref())
}

fn user_home() -> PathBuf {
    crate::platform::user_home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn resolve_path_lexical(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        use std::path::Component;
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

pub fn resolve_avd_home() -> (PathBuf, bool) {
    if let Ok(v) = env::var("ANDROID_AVD_HOME") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return (resolve_path_lexical(Path::new(trimmed)), true);
        }
    }
    (user_home().join(".android").join("avd"), false)
}

pub fn avd_home_env(avd_home: &Path) -> Vec<(String, String)> {
    let mut vars: HashMap<String, String> = env::vars().collect();
    let default_home = user_home().join(".android").join("avd");
    let resolved = resolve_path_lexical(avd_home);
    if !resolved.as_os_str().is_empty() && resolved != default_home {
        vars.insert(
            "ANDROID_AVD_HOME".into(),
            resolved.to_string_lossy().into_owned(),
        );
    }
    vars.into_iter().collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct SdkTool {
    pub path: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidSdk {
    pub root: Option<String>,
    pub source: &'static str,
    pub emulator: SdkTool,
    pub adb: SdkTool,
    pub avdmanager: SdkTool,
    pub sdkmanager: SdkTool,
    pub avd_home: String,
    pub avd_home_from_env: bool,
}

fn looks_like_sdk(dir: &Path) -> bool {
    dir.join("emulator").exists() || dir.join("platform-tools").exists()
}

fn current_sdk_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn default_sdk_locations_for(
    platform: &str,
    home: &Path,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    match platform {
        "darwin" => vec![home.join("Library").join("Android").join("sdk")],
        "win32" => {
            let base = local_app_data
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            vec![base.join("Android").join("Sdk")]
        }
        _ => vec![home.join("Android").join("Sdk"), home.join("android-sdk")],
    }
}

fn default_sdk_locations() -> Vec<PathBuf> {
    let h = user_home();
    let local_app_data = env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    default_sdk_locations_for(current_sdk_platform(), &h, local_app_data.as_deref())
}

fn exe_name(name: &str, platform: &str) -> String {
    if platform == "win32" {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

fn bat_name(name: &str, platform: &str) -> String {
    if platform == "win32" {
        format!("{name}.bat")
    } else {
        name.to_owned()
    }
}

fn sdk_tool_candidates(
    root: Option<&Path>,
    path_adb: Option<PathBuf>,
    platform: &str,
) -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let emulator_path = root.map(|r| r.join("emulator").join(exe_name("emulator", platform)));
    let adb_path = root
        .map(|r| r.join("platform-tools").join(exe_name("adb", platform)))
        .filter(|p| p.exists())
        .or(path_adb);
    let cmdline_bin = root.map(|r| r.join("cmdline-tools").join("latest").join("bin"));
    let avdmanager_path = cmdline_bin
        .as_ref()
        .map(|b| b.join(bat_name("avdmanager", platform)));
    let sdkmanager_path = cmdline_bin
        .as_ref()
        .map(|b| b.join(bat_name("sdkmanager", platform)));
    (emulator_path, adb_path, avdmanager_path, sdkmanager_path)
}

async fn run_probe(path: &Path, args: &[&str]) -> Option<String> {
    let child = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(text)
}

fn first_line(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

async fn describe_tool<F>(candidate: Option<PathBuf>, args: &[&str], pick: F) -> SdkTool
where
    F: Fn(&str) -> Option<String>,
{
    let Some(path) = candidate.filter(|p| p.exists()) else {
        return SdkTool {
            path: None,
            version: None,
        };
    };
    let version = run_probe(&path, args).await.and_then(|o| pick(&o));
    SdkTool {
        path: Some(path.to_string_lossy().into_owned()),
        version,
    }
}

pub async fn discover_sdk(configured_root: Option<&str>) -> AndroidSdk {
    let mut root: Option<PathBuf> = None;
    let mut source = "not-found";

    if let Some(cfg) = configured_root.map(str::trim).filter(|s| !s.is_empty()) {
        let p = resolve_path_lexical(Path::new(cfg));
        if looks_like_sdk(&p) {
            root = Some(p);
            source = "configured";
        }
    }
    if root.is_none() {
        for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            if let Ok(v) = env::var(key) {
                let t = v.trim();
                if !t.is_empty() {
                    let p = resolve_path_lexical(Path::new(t));
                    if looks_like_sdk(&p) {
                        root = Some(p);
                        source = "env";
                        break;
                    }
                }
            }
        }
    }
    if root.is_none() {
        for dir in default_sdk_locations() {
            if looks_like_sdk(&dir) {
                root = Some(dir);
                source = "default-location";
                break;
            }
        }
    }

    let path_adb = media_h264::which_in_path("adb", None).map(PathBuf::from);
    if root.is_none() && path_adb.is_some() {
        source = "path";
    }

    let (emulator_path, adb_path, avdmanager_path, sdkmanager_path) =
        sdk_tool_candidates(root.as_deref(), path_adb, current_sdk_platform());

    let (emulator, adb, avdmanager, sdkmanager) = tokio::join!(
        describe_tool(emulator_path, &["-version"], |o| {
            o.lines()
                .find(|l| l.contains("Android emulator version"))
                .map(|l| l.trim().to_string())
        }),
        describe_tool(adb_path, &["version"], first_line),
        describe_tool(avdmanager_path, &["list", "target"], |_| {
            Some("present".into())
        }),
        describe_tool(sdkmanager_path, &["--version"], first_line),
    );

    let (avd_home, avd_home_from_env) = resolve_avd_home();
    AndroidSdk {
        root: root.map(|r| r.to_string_lossy().into_owned()),
        source,
        emulator,
        adb,
        avdmanager,
        sdkmanager,
        avd_home: avd_home.to_string_lossy().into_owned(),
        avd_home_from_env,
    }
}

pub fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                out.insert(key.to_string(), v.trim().to_string());
            }
        }
    }
    out
}

pub fn avd_id_for(avd_dir: &Path) -> String {
    let resolved = resolve_path_lexical(avd_dir);
    let mut hasher = Sha256::new();
    hasher.update(resolved.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    hex_lower(&digest)[..16].to_string()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

pub fn parse_positive_pid_str(raw: &str) -> Option<crate::platform::ProcessId> {
    let trimmed = raw.trim_start();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let val: i64 = digits.parse().ok()?;
    crate::platform::ProcessId::from_i64(val)
}

pub fn pid_is_alive(pid: crate::platform::ProcessId) -> bool {
    crate::platform::pid_is_alive(pid)
}

fn is_avd_locked(avd_dir: &Path) -> bool {
    for lock in ["hardware-qemu.ini.lock", "userdata-qemu.img.lock"] {
        let path = avd_dir.join(lock);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(pid) = parse_positive_pid_str(&raw) {
            if pid_is_alive(pid) {
                return true;
            }
        }
    }
    false
}

fn api_level_from(cfg: &HashMap<String, String>) -> Option<i64> {
    let extract = |s: &str| -> Option<i64> {
        let idx = s.find("android-")?;
        let rest = &s[idx + "android-".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    };
    cfg.get("target")
        .and_then(|s| extract(s))
        .or_else(|| cfg.get("image.sysdir.1").and_then(|s| extract(s)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvdSummary {
    pub avd_id: String,
    pub name: String,
    pub dir: String,
    pub api_level: Option<i64>,
    pub abi: Option<String>,
    pub tag: Option<String>,
    pub device_profile: Option<String>,
    pub display_width: Option<i64>,
    pub display_height: Option<i64>,
    pub display_density: Option<i64>,
    pub hardware_keyboard: bool,
    pub locked_by_another_process: bool,
}

pub fn list_avds(avd_home: &Path) -> Vec<AvdSummary> {
    let Ok(entries) = fs::read_dir(avd_home) else {
        return Vec::new();
    };
    let mut avds = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(fname_s) = fname.to_str() else {
            continue;
        };
        if !fname_s.ends_with(".avd") {
            continue;
        }
        let dir = avd_home.join(fname_s);
        let Ok(raw) = fs::read_to_string(dir.join("config.ini")) else {
            continue;
        };
        let cfg = parse_ini(&raw);
        let name = cfg
            .get("AvdId")
            .cloned()
            .unwrap_or_else(|| fname_s.trim_end_matches(".avd").to_string());
        let num = |k: &str| cfg.get(k).and_then(|v| v.parse::<i64>().ok());
        avds.push(AvdSummary {
            avd_id: avd_id_for(&dir),
            name,
            dir: dir.to_string_lossy().into_owned(),
            api_level: api_level_from(&cfg),
            abi: cfg.get("abi.type").cloned(),
            tag: cfg.get("tag.id").cloned(),
            device_profile: cfg.get("hw.device.name").cloned(),
            display_width: num("hw.lcd.width"),
            display_height: num("hw.lcd.height"),
            display_density: num("hw.lcd.density"),
            hardware_keyboard: cfg.get("hw.keyboard").map(|s| s.trim()) == Some("yes"),
            locked_by_another_process: is_avd_locked(&dir),
        });
    }
    avds.sort_by(|a, b| a.name.cmp(&b.name));
    avds
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemImage {
    pub id: String,
    pub api_level: Option<i64>,
    pub abi: String,
    pub tag: String,
    pub tag_display: String,
    pub description: String,
    pub sysdir: String,
    pub play_store: bool,
    pub bytes: u64,
}

fn dir_bytes(dir: &Path, depth: usize) -> u64 {
    if depth > 4 {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            total = total.saturating_add(dir_bytes(&p, depth + 1));
        } else if ft.is_file() {
            if let Ok(m) = fs::metadata(&p) {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn subdirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

pub fn list_system_images(sdk_root: Option<&str>) -> Vec<SystemImage> {
    let Some(root_str) = sdk_root else {
        return Vec::new();
    };
    let root = Path::new(root_str).join("system-images");
    if !root.exists() {
        return Vec::new();
    }
    let mut images = Vec::new();
    for api in subdirs(&root) {
        for tag_dir in subdirs(&root.join(&api)) {
            for abi in subdirs(&root.join(&api).join(&tag_dir)) {
                let dir = root.join(&api).join(&tag_dir).join(&abi);
                let props_path = dir.join("source.properties");
                let Ok(raw) = fs::read_to_string(&props_path) else {
                    continue;
                };
                let props = parse_ini(&raw);
                let api_level = props
                    .get("AndroidVersion.ApiLevel")
                    .and_then(|v| v.parse::<i64>().ok());
                let tag = props
                    .get("SystemImage.TagId")
                    .map(|s| s.split(',').next().unwrap_or(s).trim().to_string())
                    .unwrap_or_else(|| tag_dir.clone());
                let tag_display = props
                    .get("SystemImage.TagDisplay")
                    .cloned()
                    .unwrap_or_else(|| tag.clone());
                let description = props.get("Pkg.Desc").cloned().unwrap_or_default();
                let abi_val = props.get("SystemImage.Abi").cloned().unwrap_or_else(|| abi.clone());
                let play_store = tag_dir.contains("playstore") || tag.contains("playstore");
                images.push(SystemImage {
                    id: format!("system-images;{api};{tag_dir};{abi}"),
                    api_level,
                    abi: abi_val,
                    tag,
                    tag_display,
                    description,
                    sysdir: format!("system-images/{api}/{tag_dir}/{abi}/"),
                    play_store,
                    bytes: dir_bytes(&dir, 0),
                });
            }
        }
    }
    images.sort_by(|a, b| {
        b.api_level
            .unwrap_or(0)
            .cmp(&a.api_level.unwrap_or(0))
            .then_with(|| a.id.cmp(&b.id))
    });
    images
}

pub fn abi_matches_host(abi: &str) -> bool {
    match env::consts::ARCH {
        "x86_64" => matches!(abi, "x86_64" | "x86"),
        "aarch64" => matches!(abi, "arm64-v8a" | "armeabi-v7a"),
        _ => true,
    }
}

async fn check_acceleration(emulator_path: Option<&str>) -> (bool, String) {
    let Some(bin) = emulator_path else {
        return (false, "no emulator binary".into());
    };
    let Ok(child) = Command::new(bin)
        .arg("-accel-check")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return (false, "emulator binary could not be run".into());
    };
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await
    else {
        return (false, "emulator binary could not be run".into());
    };
    let ok = out.status.success();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut lines: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && *l != "accel"
                && *l != "accel:"
                && !l.trim_start_matches('-').chars().all(|c| c.is_ascii_digit())
        })
        .collect();
    lines.sort_by(|a, b| b.len().cmp(&a.len()));
    let detail = lines
        .first()
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| if ok { "usable".into() } else { "not usable".into() });
    (ok, detail)
}

pub async fn capabilities_json(
    enabled: bool,
    configured_sdk_root: Option<&str>,
    auth_required: bool,
) -> Value {
    if !enabled {
        let (avd_home, avd_home_from_env) = resolve_avd_home();
        let none = json!({ "path": Value::Null, "version": Value::Null });
        return json!({
            "enabled": false,
            "sdk": {
                "root": Value::Null,
                "source": "not-found",
                "emulator": none,
                "adb": none,
                "avdmanager": none,
                "sdkmanager": none,
                "avdHome": avd_home.to_string_lossy(),
                "avdHomeFromEnv": avd_home_from_env,
            },
            "avdCount": 0,
            "encoders": [],
            "accelerationOk": false,
            "accelerationDetail": "not checked while Android emulator support is off",
            "requirements": [{
                "id": "enabled",
                "label": "Android emulator support",
                "met": false,
                "detail": "off on this host: it runs emulators, so it has to be asked for",
                "fix": "Start PPM with ANDROID_EMULATOR_ENABLED=1",
            }],
            "ready": false,
            "authRequired": auth_required,
            "canCreateAvd": false,
        });
    }

    let sdk = discover_sdk(configured_sdk_root).await;
    let avds = if sdk.root.is_some() {
        list_avds(Path::new(&sdk.avd_home))
    } else {
        Vec::new()
    };
    let ((accel_ok, accel_detail), encoders) = tokio::join!(
        check_acceleration(sdk.emulator.path.as_deref()),
        media_h264::working_encoders(),
    );

    let reqs = vec![
        json!({
            "id": "sdk",
            "label": "Android SDK",
            "met": sdk.root.is_some(),
            "detail": sdk.root.as_ref().map(|r| format!("{r} (found via {})", sdk.source)).unwrap_or_else(|| "no SDK found".into()),
            "fix": if sdk.root.is_some() { Value::Null } else { json!("Install Android Studio, or set ANDROID_HOME to an existing SDK") },
        }),
        json!({
            "id": "emulator",
            "label": "Emulator",
            "met": sdk.emulator.path.is_some(),
            "detail": sdk.emulator.version.clone().unwrap_or_else(|| "not installed".into()),
            "fix": if sdk.emulator.path.is_some() { Value::Null } else { json!("sdkmanager --install emulator") },
        }),
        json!({
            "id": "adb",
            "label": "adb",
            "met": sdk.adb.path.is_some(),
            "detail": sdk.adb.version.clone().unwrap_or_else(|| "not installed".into()),
            "fix": if sdk.adb.path.is_some() { Value::Null } else { json!("sdkmanager --install platform-tools") },
        }),
        json!({
            "id": "acceleration",
            "label": "Hardware acceleration",
            "met": accel_ok,
            "detail": accel_detail,
            "fix": if accel_ok { Value::Null } else { json!("Enable virtualisation in the BIOS, and KVM/HAXM/Hypervisor.Framework for your OS") },
        }),
        json!({
            "id": "avd",
            "label": "At least one AVD",
            "met": !avds.is_empty(),
            "detail": if avds.is_empty() { "none created yet".into() } else { format!("{} available", avds.len()) },
            "fix": if avds.is_empty() { json!("Create one in Android Studio's Device Manager, or with avdmanager") } else { Value::Null },
        }),
        json!({
            "id": "encoder",
            "label": "H.264 encoder",
            "met": !encoders.is_empty(),
            "detail": if encoders.is_empty() { "ffmpeg has no working H.264 encoder here".into() } else { encoders.join(", ") },
            "fix": if encoders.is_empty() { json!("Install ffmpeg with libx264, or a VAAPI/QSV/NVENC-capable build") } else { Value::Null },
        }),
    ];
    let ready = enabled && reqs.iter().all(|r| r["met"].as_bool() == Some(true));
    let can_create_avd = sdk.avdmanager.path.is_some();

    json!({
        "enabled": enabled,
        "sdk": sdk,
        "avdCount": avds.len(),
        "encoders": encoders,
        "accelerationOk": accel_ok,
        "accelerationDetail": accel_detail,
        "requirements": reqs,
        "ready": ready,
        "authRequired": auth_required,
        "canCreateAvd": can_create_avd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sdk_locations_match_platform_conventions() {
        let home = Path::new("/users/alice");
        assert_eq!(
            default_sdk_locations_for("win32", home, Some(Path::new("/local/appdata"))),
            vec![PathBuf::from("/local/appdata/Android/Sdk")]
        );
        assert_eq!(
            default_sdk_locations_for("win32", home, None),
            vec![PathBuf::from("/users/alice/AppData/Local/Android/Sdk")]
        );
        assert_eq!(
            default_sdk_locations_for("win32", home, Some(Path::new(""))),
            vec![PathBuf::from("/users/alice/AppData/Local/Android/Sdk")]
        );
        assert_eq!(
            default_sdk_locations_for("darwin", home, None),
            vec![PathBuf::from("/users/alice/Library/Android/sdk")]
        );
        assert_eq!(
            default_sdk_locations_for("linux", home, None),
            vec![
                PathBuf::from("/users/alice/Android/Sdk"),
                PathBuf::from("/users/alice/android-sdk"),
            ]
        );
    }

    #[test]
    fn sdk_tool_candidates_use_exe_and_bat_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let sdk = tmp.path().join("Sdk");
        fs::create_dir_all(sdk.join("emulator")).unwrap();
        fs::create_dir_all(sdk.join("platform-tools")).unwrap();
        fs::create_dir_all(sdk.join("cmdline-tools/latest/bin")).unwrap();
        fs::write(sdk.join("platform-tools/adb.exe"), b"mz").unwrap();

        let (emu, adb, avdm, sdkm) =
            sdk_tool_candidates(Some(&sdk), Some(PathBuf::from("/path/adb.exe")), "win32");
        assert_eq!(emu, Some(sdk.join("emulator/emulator.exe")));
        assert_eq!(adb, Some(sdk.join("platform-tools/adb.exe")));
        assert_eq!(
            avdm,
            Some(sdk.join("cmdline-tools/latest/bin/avdmanager.bat"))
        );
        assert_eq!(
            sdkm,
            Some(sdk.join("cmdline-tools/latest/bin/sdkmanager.bat"))
        );

        // When platform-tools/adb.exe is absent, falls back to PATH adb.
        fs::remove_file(sdk.join("platform-tools/adb.exe")).unwrap();
        let (_, fallback_adb, _, _) =
            sdk_tool_candidates(Some(&sdk), Some(PathBuf::from("/path/adb.exe")), "win32");
        assert_eq!(fallback_adb, Some(PathBuf::from("/path/adb.exe")));

        // Linux keeps bare tool filenames without extensions.
        let (l_emu, _, l_avdm, l_sdkm) = sdk_tool_candidates(Some(&sdk), None, "linux");
        assert_eq!(l_emu, Some(sdk.join("emulator/emulator")));
        assert_eq!(l_avdm, Some(sdk.join("cmdline-tools/latest/bin/avdmanager")));
        assert_eq!(l_sdkm, Some(sdk.join("cmdline-tools/latest/bin/sdkmanager")));
    }
}
