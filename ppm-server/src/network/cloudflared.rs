use crate::notifications::http::{self};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
};
use tokio::sync::Mutex;

const QUICK_CONFIG_CONTENT: &str =
    "# PPM quick tunnel config — intentionally empty. Do not add ingress rules.\n";
const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;

fn download_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn cloudflared_dir(home: &Path) -> PathBuf {
    home.join("bin")
}

pub fn cloudflared_path(home: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    cloudflared_dir(home).join(name)
}

pub fn get_download_url() -> Result<String, String> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        "windows" => "windows",
        other => return Err(format!("Unsupported platform: {other}-{}", std::env::consts::ARCH)),
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => return Err(format!("Unsupported platform: {}-{other}", std::env::consts::OS)),
    };
    if os == "windows" {
        return Ok(format!(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-{arch}.exe"
        ));
    }
    let ext = if os == "darwin" { ".tgz" } else { "" };
    Ok(format!(
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-{os}-{arch}{ext}"
    ))
}

pub async fn ensure_cloudflared(home: &Path) -> Result<PathBuf, String> {
    let target = cloudflared_path(home);
    if target.exists() {
        return Ok(target);
    }

    let _guard = download_lock().lock().await;
    if target.exists() {
        return Ok(target);
    }

    let dir = cloudflared_dir(home);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let url = get_download_url()?;
    let is_tgz = url.ends_with(".tgz");
    let is_exe = url.ends_with(".exe");
    let tmp_name = if is_tgz {
        "cloudflared.tgz"
    } else if is_exe {
        "cloudflared.exe.tmp"
    } else {
        "cloudflared.tmp"
    };
    let tmp_path = dir.join(tmp_name);

    let result: Result<(), String> = async {
        let reply = http::send_capped("GET", &url, &[], None, 120, true, MAX_BINARY_BYTES).await?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("Download failed: {}", reply.status));
        }
        fs::write(&tmp_path, &reply.body).map_err(|e| e.to_string())?;
        if is_tgz {
            let out = crate::hidden_spawn::tokio_command("tar")
                .args([
                    "xzf",
                    &tmp_path.to_string_lossy(),
                    "-C",
                    &dir.to_string_lossy(),
                    "cloudflared",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .await
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "tar extraction failed (exit {}): {}",
                    out.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let _ = fs::remove_file(&tmp_path);
        } else {
            fs::rename(&tmp_path, &target).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&target)
                .map_err(|e| e.to_string())?
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&target, perms).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    .await;

    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        let _ = fs::remove_file(&target);
        return Err(err);
    }

    Ok(target)
}

pub fn ensure_quick_tunnel_config(home: &Path) -> Result<PathBuf, String> {
    let path = home.join("cloudflared-quick.yml");
    if !path.exists() {
        fs::create_dir_all(home).map_err(|e| e.to_string())?;
        fs::write(&path, QUICK_CONFIG_CONTENT).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

pub fn quick_tunnel_args_to(home: &Path, origin_url: &str) -> Result<Vec<String>, String> {
    let cfg = ensure_quick_tunnel_config(home)?;
    Ok(vec![
        "--config".into(),
        cfg.to_string_lossy().into_owned(),
        "tunnel".into(),
        "--url".into(),
        origin_url.into(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_config_is_created_and_args_formatted() {
        let dir = tempfile::tempdir().unwrap();
        let args = quick_tunnel_args_to(dir.path(), "http://127.0.0.1:4321").unwrap();
        assert_eq!(args[0], "--config");
        assert!(Path::new(&args[1]).exists());
        assert_eq!(&args[2..], &["tunnel", "--url", "http://127.0.0.1:4321"]);
    }

    #[test]
    fn builds_platform_download_url() {
        let url = get_download_url().unwrap();
        assert!(url.starts_with("https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-"));
    }
}
