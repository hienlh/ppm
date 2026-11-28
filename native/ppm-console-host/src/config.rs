//! `config.json`, written once by `install.ps1` into the install folder (SYSTEM and
//! Administrators only). The service only reads it; nothing at run time writes configuration.

use serde::Deserialize;
use std::path::{Path, PathBuf};

/// The service's own name in the Service Control Manager.
pub const SERVICE_NAME: &str = "PPMConsoleHostSpike";
/// The only port the spike listens on, and only on the machine's Tailscale address.
pub const DEFAULT_PORT: u16 = 8444;
/// Named pipe that accepts exactly `off` from any signed-in user ("easy to turn off"). It lives
/// under `ProtectedPrefix\Administrators`, so only an administrator or SYSTEM can create the name:
/// a normal user cannot squat it before the service starts and swallow `off`.
pub const CONTROL_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-spike-control";

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpikeConfig {
    pub version: u32,
    /// SHA-256 of the 256-bit access code, lower-case hex. The code itself is never stored.
    pub code_sha256: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Unix seconds when `install.ps1` ran.
    pub installed_at: u64,
    /// Unix seconds after which the spike refuses to start (and stops if running).
    pub expires_at: u64,
    /// Optional lower cap on one run, in seconds. Never raises the 15-minute limit.
    #[serde(default)]
    pub max_run_secs: Option<u64>,
    /// `gdi` or `dxgi`; the viewer page can switch while running.
    #[serde(default = "default_capture")]
    pub capture: String,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_capture() -> String {
    "gdi".to_string()
}

impl SpikeConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: SpikeConfig = serde_json::from_str(text).map_err(|e| format!("config.json: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse(text.trim_start_matches('\u{feff}'))
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("config.json: unsupported version {}", self.version));
        }
        let hex_ok = self.code_sha256.len() == 64 && self.code_sha256.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex_ok {
            return Err("config.json: codeSha256 must be 64 hex characters".into());
        }
        if self.port == 0 {
            return Err("config.json: port 0".into());
        }
        if self.capture != "gdi" && self.capture != "dxgi" {
            return Err(format!("config.json: capture must be gdi or dxgi, not {}", self.capture));
        }
        Ok(())
    }
}

/// Files the service reads, all next to its own executable.
pub struct InstallPaths {
    pub dir: PathBuf,
}

impl InstallPaths {
    pub fn from_exe(exe: &Path) -> Self {
        Self { dir: exe.parent().map(Path::to_path_buf).unwrap_or_default() }
    }
    pub fn config(&self) -> PathBuf {
        self.dir.join("config.json")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.dir.join("logs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_installer_output_with_bom() {
        let text = format!(
            "\u{feff}{{\"version\":1,\"codeSha256\":\"{HASH}\",\"port\":8444,\"installedAt\":10,\"expiresAt\":7210}}"
        );
        let cfg = SpikeConfig::parse(text.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(cfg.port, 8444);
        assert_eq!(cfg.capture, "gdi");
        assert_eq!(cfg.max_run_secs, None);
    }

    #[test]
    fn refuses_bad_hash_and_capture() {
        let bad_hash = r#"{"version":1,"codeSha256":"abc","installedAt":1,"expiresAt":2}"#;
        assert!(SpikeConfig::parse(bad_hash).is_err());
        let bad_capture = format!(
            r#"{{"version":1,"codeSha256":"{HASH}","installedAt":1,"expiresAt":2,"capture":"ffmpeg"}}"#
        );
        assert!(SpikeConfig::parse(&bad_capture).is_err());
    }
}
