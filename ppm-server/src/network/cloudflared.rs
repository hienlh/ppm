use std::{
    fs,
    path::{Path, PathBuf},
};

const QUICK_CONFIG_CONTENT: &str =
    "# PPM quick tunnel config — intentionally empty. Do not add ingress rules.\n";

pub fn cloudflared_path(home: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    home.join("bin").join(name)
}

pub fn ensure_cloudflared(home: &Path) -> Result<PathBuf, String> {
    let path = cloudflared_path(home);
    if path.exists() {
        return Ok(path);
    }
    Err(format!(
        "cloudflared not found at {} (automatic download is unavailable in this build)",
        path.display()
    ))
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
}
