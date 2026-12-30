//! A versioned, PPM-owned CLI. Never changes the user's global installation.
use std::{ffi::OsString, io, path::{Path, PathBuf}, process::Stdio, time::Duration};
use serde_json::Value;
use tokio::process::Command;

pub(crate) const DEFAULT_VERSION: &str = "0.177.4";
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn valid_pin(pin: &str) -> bool {
    if pin == "path" { return true; }
    let parts: Vec<_> = pin.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|c| c.is_ascii_digit()))
        && parts.iter().map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>().as_slice() >= [0,177,4].as_slice()
}

/// A stored choice is removed by `null` or `"default"`, which puts the CLI back on PPM's default.
pub(crate) fn is_default_choice(value: &Value) -> bool {
    value.is_null() || value == "default"
}

pub(crate) async fn settings(s: &crate::Server) -> io::Result<Value> {
    crate::api::db(s.clone(), |db| Ok(crate::basic::settings_store::get(db, "ai")?.unwrap_or_default()))
        .await.map_err(|e| io::Error::other(e.1))
}

pub(crate) async fn resolve(s: &crate::Server) -> io::Result<OsString> {
    if std::env::var_os("PPM_RS_CODEX_CLI").is_some() { return super::cli::cli(); }
    let cfg = settings(s).await?;
    resolve_pin(&s.home, cfg["codex_cli_version"].as_str()).await
}

/// `chosen` is the user's choice; `None` is PPM's default, the only case that may fall back to PATH.
pub(crate) async fn resolve_pin(home: &Path, chosen: Option<&str>) -> io::Result<OsString> {
    let pin = chosen.unwrap_or(DEFAULT_VERSION);
    if !valid_pin(pin) { return Err(io::Error::other("Invalid Codex CLI pin; use a version >=0.177.4 or path")); }
    if pin == "path" { return super::cli::cli(); }
    let root = home.join("provider-clis").join("codex").join(pin);
    let _lock = INSTALL.lock().await;
    if let Some(bin) = binary(&root) { return Ok(bin.into_os_string()); }
    std::fs::create_dir_all(root.parent().unwrap())?;
    let stage = tempfile::tempdir_in(root.parent().unwrap())?;
    let spawned = npm().and_then(|mut cmd| {
        cmd.args(["install", "--no-audit", "--no-fund", "--ignore-scripts", "--prefix"])
            .arg(stage.path()).arg(format!("@openai/codex@{pin}"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).spawn()
    });
    // Only a missing npm falls back: an npm that runs and fails is reported.
    let mut child = match spawned {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return without_npm(chosen),
        other => other?,
    };
    let result = tokio::time::timeout(Duration::from_secs(180), child.wait()).await
        .map_err(|_| io::Error::other("Pinned Codex install timed out"))??;
    if !result.success() || binary(stage.path()).is_none() {
        return Err(io::Error::other("Could not install the pinned Codex CLI. Check npm and the network, or choose `codex` on PATH in Settings → AI Provider → Codex."));
    }
    // A separate process may have completed the same version while npm ran.
    if !root.exists() { std::fs::rename(stage.path(), &root)?; }
    binary(&root).map(PathBuf::into_os_string).ok_or_else(|| io::Error::other("Pinned Codex package has no executable"))
}

fn without_npm(chosen: Option<&str>) -> io::Result<OsString> {
    if let Some(pin) = chosen {
        return Err(io::Error::other(format!("Node.js/npm is needed to install Codex CLI {pin}. Install it, or choose `codex` on PATH in Settings → AI Provider → Codex.")));
    }
    let cli = super::cli::cli().map_err(|why| io::Error::other(format!("Node.js/npm is needed to install PPM's Codex CLI, or put a `codex` on this server's PATH ({why})")))?;
    log_info!("codex", "npm is not available: using the `codex` on PATH instead of PPM's {DEFAULT_VERSION}");
    Ok(cli)
}

fn npm() -> io::Result<Command> {
    #[cfg(not(windows))]
    { Ok(Command::new("npm")) }
    #[cfg(windows)]
    {
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let script = dir.join("node_modules/npm/bin/npm-cli.js");
            if script.is_file() {
                let node = dir.join("node.exe");
                let mut cmd = Command::new(if node.is_file() { node } else { PathBuf::from("node.exe") });
                cmd.arg(script);
                return Ok(cmd);
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }
}

fn binary(root: &Path) -> Option<PathBuf> {
    let arch = if cfg!(target_arch="aarch64") { "arm64" } else { "x64" };
    let os = if cfg!(windows) { "win32" } else if cfg!(target_os="macos") { "darwin" } else { "linux" };
    vendor_binary(&root.join("node_modules/@openai/codex"), os, arch)
}

/// The native CLI of the npm package installed at `package` (`…/node_modules/@openai/codex`), found as its `bin/codex.js`
/// finds it: the platform package nested under it (a global install), then beside it (hoisted), then its own `vendor`.
pub(crate) fn vendor_binary(package: &Path, os: &str, arch: &str) -> Option<PathBuf> {
    let cpu = if arch == "arm64" { "aarch64" } else { "x86_64" };
    let target = match os {
        "win32" => format!("{cpu}-pc-windows-msvc"),
        "darwin" => format!("{cpu}-apple-darwin"),
        _ => format!("{cpu}-unknown-linux-musl"),
    };
    let name = if os == "win32" { "codex.exe" } else { "codex" };
    let platform = format!("codex-{os}-{arch}");
    [Some(package.join("node_modules/@openai").join(&platform)), package.parent().map(|p| p.join(&platform)), Some(package.to_path_buf())]
        .into_iter().flatten()
        .map(|p| p.join("vendor").join(&target).join("bin").join(name)).find(|p| p.is_file())
}

/// Generate the installed protocol rather than assuming every binary understands localAudio.
pub(crate) async fn audio_schema(cli: &std::ffi::OsStr, home: &Path) -> io::Result<bool> {
    let version = tokio::time::timeout(Duration::from_secs(10), Command::new(cli)
        .arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).output()).await
        .map_err(|_| io::Error::other("Codex version check timed out"))??;
    if !version.status.success() || !String::from_utf8_lossy(&version.stdout).split_whitespace()
        .any(|v| v != "path" && valid_pin(v)) { return Ok(false); }
    let dir = tempfile::tempdir_in(home)?;
    let status = tokio::time::timeout(Duration::from_secs(20), Command::new(cli)
        .args(["app-server", "generate-ts", "--out"]).arg(dir.path())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).status())
        .await.map_err(|_| io::Error::other("Codex protocol check timed out"))??;
    if !status.success() { return Ok(false); }
    let schema = std::fs::read_to_string(dir.path().join("v2/UserInput.ts"))?;
    Ok(schema.contains("\"localAudio\"") && schema.contains("path: string"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pins_are_exact_versions_or_explicit_path_rollback() {
        for pin in ["0.177.4","0.178.0","1.0.0","path"] { assert!(super::valid_pin(pin)); }
        for pin in ["latest","0.163.0","0.177.3","../x","0.177.4;echo","0.177.4-beta","", "999999.1.1"] { assert!(!super::valid_pin(pin)); }
    }

    /// Runs `resolve_pin` in a child test process, so `PATH` is exactly `bin` without touching this process's.
    #[cfg(unix)]
    #[test]
    fn only_the_default_falls_back_to_path_and_only_when_npm_is_missing() {
        const NAME: &str = "codex::managed::tests::only_the_default_falls_back_to_path_and_only_when_npm_is_missing";
        if let Some(home) = std::env::var_os("PPM_TEST_CODEX_HOME") {
            let chosen = std::env::var("PPM_TEST_CODEX_PIN").ok();
            let run = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            match run.block_on(super::resolve_pin(std::path::Path::new(&home), chosen.as_deref())) {
                Ok(cli) => println!("RESOLVED {}", cli.to_string_lossy()),
                Err(why) => println!("REFUSED {why}"),
            }
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (with, without, broken) = (tmp.path().join("with"), tmp.path().join("without"), tmp.path().join("broken"));
        for dir in [&with, &without, &broken] { std::fs::create_dir_all(dir).unwrap(); }
        for dir in [&with, &broken] {
            crate::test_fakes::write_fake_mode(&dir.join("codex"), "#!/bin/sh\necho codex-cli 0.177.4\n", 0o755);
        }
        crate::test_fakes::write_fake_mode(&broken.join("npm"), "#!/bin/sh\nexit 1\n", 0o755);
        let ask = |bin: &std::path::Path, pin: Option<&str>| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args([NAME, "--exact", "--nocapture"]).env_clear()
                .env("PATH", bin).env("HOME", tmp.path()).env("PPM_RS_HOME", tmp.path())
                .env("PPM_TEST_CODEX_HOME", tmp.path().join("ppm"));
            if let Some(pin) = pin { child.env("PPM_TEST_CODEX_PIN", pin); }
            String::from_utf8_lossy(&child.output().unwrap().stdout).into_owned()
        };
        let resolved = format!("RESOLVED {}", with.join("codex").display());
        let found = ask(&with, None);
        assert!(found.contains(&resolved), "{found}");
        let chosen_path = ask(&with, Some("path"));
        assert!(chosen_path.contains(&resolved), "{chosen_path}");
        let none = ask(&without, None);
        assert!(none.contains("REFUSED") && none.contains("Node.js/npm") && none.contains("`codex`"), "{none}");
        let pinned = ask(&with, Some(super::DEFAULT_VERSION));
        assert!(pinned.contains("REFUSED") && pinned.contains("Node.js/npm"), "{pinned}");
        let failing_npm = ask(&broken, None);
        assert!(failing_npm.contains("REFUSED") && failing_npm.contains("Could not install"), "{failing_npm}");
    }
}
