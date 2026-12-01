//! Design skill installer (`design-skill-install.service.ts` + `POST /api/settings/design/skill`).
use crate::speech::install::download_verified;
use flate2::read::GzDecoder;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tokio::sync::watch;

pub const DESIGN_SKILL_PKG_NAME: &str = "ui-ux-pro-max-cli";
pub const DESIGN_SKILL_PKG_URL: &str =
    "https://registry.npmjs.org/ui-ux-pro-max-cli/-/ui-ux-pro-max-cli-2.15.0.tgz";
pub const DESIGN_SKILL_PKG_SHA256: &str =
    "50966c6c1cf99db6c9706222df6a3094e8043413e8b94a477ff8339ebc3fef52";

const ASSETS_PREFIX: &str = "package/assets/";

type InFlightSlot = Mutex<Option<watch::Receiver<Option<Result<Vec<Value>, String>>>>>;
static IN_FLIGHT: OnceLock<InFlightSlot> = OnceLock::new();

fn in_flight() -> &'static InFlightSlot {
    IN_FLIGHT.get_or_init(|| Mutex::new(None))
}

pub fn has_python_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    for bin in ["python3", "python"] {
        for dir in std::env::split_paths(&path) {
            let p = dir.join(bin);
            let Ok(meta) = std::fs::metadata(&p) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return true;
        }
    }
    false
}

pub fn design_skills_dir(runtime: &str, home: &Path, claude_config_dir: Option<&Path>) -> PathBuf {
    if runtime == "codex" {
        return home.join(".agents").join("skills");
    }
    match claude_config_dir {
        Some(dir) if !dir.as_os_str().is_empty() => {
            let resolved = if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| home.to_path_buf())
                    .join(dir)
            };
            resolved.join("skills")
        }
        _ => home.join(".claude").join("skills"),
    }
}

struct InFlightGuard(&'static InFlightSlot);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = None;
        }
    }
}

pub async fn install_design_skill(
    ppm_dir: &Path,
    runtimes: Vec<String>,
) -> Result<Vec<Value>, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| ppm_dir.to_path_buf());
    let claude_cfg = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    install_design_skill_dedup(
        in_flight(),
        home,
        ppm_dir.to_path_buf(),
        claude_cfg,
        runtimes,
        DESIGN_SKILL_PKG_URL.to_string(),
        DESIGN_SKILL_PKG_SHA256.to_string(),
    )
    .await
}

async fn install_design_skill_dedup(
    slot_lock: &'static InFlightSlot,
    home: PathBuf,
    ppm_dir: PathBuf,
    claude_cfg: Option<PathBuf>,
    runtimes: Vec<String>,
    pkg_url: String,
    pkg_sha256: String,
) -> Result<Vec<Value>, String> {
    let mut rx = {
        let mut slot = slot_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = *slot {
            existing.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            *slot = Some(rx.clone());
            // Run detached so dropping the first caller's HTTP future neither aborts an in-flight
            // install nor leaves IN_FLIGHT permanently wedged; InFlightGuard clears the slot even
            // on panic.
            tokio::spawn(async move {
                let _guard = InFlightGuard(slot_lock);
                let result = install_design_skill_with_pkg(
                    &home,
                    &ppm_dir,
                    claude_cfg.as_deref(),
                    &runtimes,
                    &pkg_url,
                    &pkg_sha256,
                )
                .await;
                let _ = tx.send(Some(result));
            });
            rx
        }
    };

    loop {
        if let Some(res) = rx.borrow().clone() {
            return res;
        }
        if rx.changed().await.is_err() {
            return Err("Design skill install ended unexpectedly".into());
        }
    }
}

pub(crate) async fn install_design_skill_with_pkg(
    home: &Path,
    ppm_dir: &Path,
    claude_config_dir: Option<&Path>,
    runtimes: &[String],
    pkg_url: &str,
    pkg_sha256: &str,
) -> Result<Vec<Value>, String> {
    let mut deduped = Vec::new();
    for r in runtimes {
        if !deduped.contains(r) {
            deduped.push(r.clone());
        }
    }

    let work = ppm_dir.join("design-skill");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let stage = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(&work)
        .map_err(|e| e.to_string())?;
    let tarball = stage.path().join("package.tgz");

    download_verified(pkg_url, &tarball, pkg_sha256, |_, _| {}).await?;

    let tar_bytes = std::fs::read(&tarball).map_err(|e| e.to_string())?;
    let assets = read_assets(&tar_bytes)?;

    let mut results = Vec::with_capacity(deduped.len());
    for runtime in &deduped {
        let skills_dir = design_skills_dir(runtime, home, claude_config_dir);
        let stage_rt = stage.path().join(runtime);
        results.push(install_for(runtime, &assets, &skills_dir, home, &stage_rt)?);
    }
    Ok(results)
}

fn read_tar_str(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_octal(field: &[u8]) -> Option<usize> {
    let s = read_tar_str(field);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    usize::from_str_radix(trimmed, 8).ok()
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let mut rest = text;
    while !rest.is_empty() {
        let sp = rest.find(' ')?;
        let len: usize = rest[..sp].parse().ok()?;
        if len == 0 || len > rest.len() {
            break;
        }
        let rec = &rest[sp + 1..len];
        if let Some(val) = rec.strip_prefix("path=") {
            return Some(val.trim_end_matches('\n').to_string());
        }
        rest = &rest[len..];
    }
    None
}

fn read_assets(tgz: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut gz = GzDecoder::new(tgz);
    let mut tar = Vec::new();
    gz.read_to_end(&mut tar)
        .map_err(|e| format!("Failed to decompress {DESIGN_SKILL_PKG_NAME}: {e}"))?;

    let mut assets = HashMap::new();
    let mut offset = 0usize;
    let mut next_long_name: Option<String> = None;

    while offset + 512 <= tar.len() {
        let hdr = &tar[offset..offset + 512];
        offset += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let size = parse_octal(&hdr[124..136])
            .ok_or_else(|| format!("Malformed tar entry in {DESIGN_SKILL_PKG_NAME}"))?;
        let typeflag = hdr[156];
        let data_end = offset
            .checked_add(size)
            .filter(|&end| end <= tar.len())
            .ok_or_else(|| format!("Truncated tar entry in {DESIGN_SKILL_PKG_NAME}"))?;
        let data = &tar[offset..data_end];
        let padded = (size + 511) & !511;
        offset = offset.saturating_add(padded);

        if typeflag == b'L' {
            next_long_name = Some(read_tar_str(data).trim_end_matches('\n').to_string());
            continue;
        }
        if typeflag == b'x' {
            if let Some(p) = parse_pax_path(data) {
                next_long_name = Some(p);
            }
            continue;
        }

        let name = if let Some(long) = next_long_name.take() {
            long
        } else {
            let base = read_tar_str(&hdr[0..100]);
            let prefix = read_tar_str(&hdr[345..500]);
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        };

        if typeflag != 0 && typeflag != b'0' {
            continue;
        }
        let normalized = name.strip_prefix("./").unwrap_or(&name);
        let Some(rel) = normalized.strip_prefix(ASSETS_PREFIX) else {
            continue;
        };
        if rel.is_empty()
            || rel.contains('\\')
            || rel.contains(':')
            || rel
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(format!("Unexpected path in {DESIGN_SKILL_PKG_NAME}: {name}"));
        }
        assets.insert(rel.to_string(), data.to_vec());
    }

    Ok(assets)
}

fn asset_text(assets: &HashMap<String, Vec<u8>>, rel: &str) -> Result<String, String> {
    let bytes = assets
        .get(rel)
        .ok_or_else(|| format!("{DESIGN_SKILL_PKG_NAME} has no {rel}"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn home_relative(file: &Path, home: &Path) -> String {
    if let Ok(rel) = file.strip_prefix(home) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if !s.is_empty() {
            return format!("~/{s}");
        }
    }
    file.to_string_lossy().into_owned()
}

fn render_frontmatter(fm: Option<&serde_json::Map<String, Value>>) -> String {
    let Some(map) = fm else {
        return String::new();
    };
    let mut lines = vec!["---".to_string()];
    for (k, v) in map {
        let val = v.as_str().unwrap_or("");
        if val.contains(':') || val.contains('"') || val.contains('\n') {
            lines.push(format!("{k}: \"{}\"", val.replace('"', "\\\"")));
        } else {
            lines.push(format!("{k}: {val}"));
        }
    }
    lines.push("---".to_string());
    lines.push(String::new());
    lines.join("\n")
}

fn render_skill_file(
    cfg: &Value,
    skill_tpl: &str,
    quick_ref_tpl: &str,
    script_path: &str,
) -> String {
    let quick_ref = if cfg["sections"]["quickReference"] == true {
        format!("\n{quick_ref_tpl}")
    } else {
        String::new()
    };
    let content = skill_tpl
        .replace("{{TITLE}}", cfg["title"].as_str().unwrap_or(""))
        .replace("{{DESCRIPTION}}", cfg["description"].as_str().unwrap_or(""))
        .replace("{{SCRIPT_PATH}}", script_path)
        .replace(
            "{{SKILL_OR_WORKFLOW}}",
            cfg["skillOrWorkflow"].as_str().unwrap_or(""),
        )
        .replace("{{QUICK_REFERENCE}}", &quick_ref);
    format!(
        "{}{content}",
        render_frontmatter(cfg["frontmatter"].as_object())
    )
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let target = dst.join(entry.file_name());
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn move_into_place(from: &Path, to: &Path) -> Result<(), String> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(18) => {
            if to.exists() {
                return Err(format!("Destination already exists: {}", to.display()));
            }
            copy_dir_recursive(from, to)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn companion_names(assets: &HashMap<String, Vec<u8>>) -> Vec<String> {
    let mut names = BTreeSet::new();
    for rel in assets.keys() {
        if let Some(rest) = rel.strip_prefix("skills/") {
            if let Some((name, _)) = rest.split_once('/') {
                if !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
    }
    names.into_iter().collect()
}

fn install_for(
    runtime: &str,
    assets: &HashMap<String, Vec<u8>>,
    skills_dir: &Path,
    home: &Path,
    stage: &Path,
) -> Result<Value, String> {
    let plat_file = if runtime == "codex" {
        "codex.json"
    } else {
        "claude.json"
    };
    let cfg_raw = asset_text(assets, &format!("templates/platforms/{plat_file}"))?;
    let cfg: Value = serde_json::from_str(&cfg_raw)
        .map_err(|_| format!("{DESIGN_SKILL_PKG_NAME} has an unexpected {plat_file}"))?;

    let skill_path = cfg["folderStructure"]["skillPath"].as_str().unwrap_or("");
    let filename = cfg["folderStructure"]["filename"].as_str().unwrap_or("");
    let data_path_present = cfg["folderStructure"]["dataPath"]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    let script_path_cfg = cfg["scriptPath"].as_str().unwrap_or("");
    let skill_dir_parent = skill_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let fits = !skill_path.is_empty()
        && skill_dir_parent == "skills"
        && !filename.is_empty()
        && !data_path_present
        && script_path_cfg.starts_with(&format!("{skill_path}/"))
        && cfg["title"].is_string()
        && cfg["description"].is_string();
    if !fits {
        return Err(format!(
            "{DESIGN_SKILL_PKG_NAME} has an unexpected {plat_file}"
        ));
    }

    let skill_name = skill_path.rsplit('/').next().unwrap_or(skill_path);
    let dir = skills_dir.join(skill_name);
    if dir.exists() {
        return Ok(json!({
            "runtime": runtime,
            "dir": dir.to_string_lossy(),
            "installed": false,
            "companions": [],
        }));
    }

    let in_skill = &script_path_cfg[skill_path.len() + 1..];
    let mut abs_script = dir.clone();
    for seg in in_skill.split('/') {
        abs_script.push(seg);
    }
    let script_path = home_relative(&abs_script, home);
    let skill_tpl = asset_text(assets, "templates/base/skill-content.md")?;
    let quick_tpl = asset_text(assets, "templates/base/quick-reference.md")?;
    let skill_md = render_skill_file(&cfg, &skill_tpl, &quick_tpl, &script_path);

    let staged = stage.join(skill_name);
    write_file(&staged.join(filename), skill_md.as_bytes())?;
    for (rel, bytes) in assets {
        if rel.starts_with("data/") || rel.starts_with("scripts/") {
            let mut target = staged.clone();
            for seg in rel.split('/') {
                target.push(seg);
            }
            write_file(&target, bytes)?;
        }
    }

    let mut companions = Vec::new();
    for name in companion_names(assets) {
        if name == skill_name || skills_dir.join(&name).exists() {
            continue;
        }
        let prefix = format!("skills/{name}/");
        for (rel, bytes) in assets {
            if let Some(sub) = rel.strip_prefix(&prefix) {
                let mut target = stage.join(&name);
                for seg in sub.split('/') {
                    target.push(seg);
                }
                write_file(&target, bytes)?;
            }
        }
        companions.push(name);
    }

    std::fs::create_dir_all(skills_dir).map_err(|e| e.to_string())?;
    move_into_place(&staged, &dir)?;
    for name in &companions {
        move_into_place(&stage.join(name), &skills_dir.join(name))?;
    }

    Ok(json!({
        "runtime": runtime,
        "dir": dir.to_string_lossy(),
        "installed": true,
        "companions": companions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn build_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut hdr = [0u8; 512];
            let nb = name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            hdr[100..108].copy_from_slice(b"0000644\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let sz = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(sz.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let cksum = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum.as_bytes());
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    #[tokio::test]
    async fn installs_design_skill_with_companions_and_is_idempotent() {
        let claude_cfg = json!({
            "folderStructure": { "skillPath": "skills/ui-ux-pro-max", "filename": "SKILL.md" },
            "scriptPath": "skills/ui-ux-pro-max/scripts/search.py",
            "frontmatter": { "name": "ui-ux-pro-max", "description": "Design: guide" },
            "sections": { "quickReference": true },
            "title": "UI UX Pro Max",
            "description": "Design intelligence",
            "skillOrWorkflow": "skill"
        })
        .to_string();
        let codex_cfg = claude_cfg.clone();
        let tgz = build_tgz(&[
            ("package/assets/templates/platforms/claude.json", claude_cfg.as_bytes()),
            ("package/assets/templates/platforms/codex.json", codex_cfg.as_bytes()),
            ("package/assets/templates/base/skill-content.md", b"# {{TITLE}}\nRun {{SCRIPT_PATH}}{{QUICK_REFERENCE}}\n"),
            ("package/assets/templates/base/quick-reference.md", b"\nQuick ref"),
            ("package/assets/data/styles.csv", b"name\nminimal\n"),
            ("package/assets/scripts/search.py", b"print('ok')\n"),
            ("package/assets/skills/brand/SKILL.md", b"# Brand\n"),
        ]);
        let sha = format!("{:x}", Sha256::digest(&tgz));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tgz_srv = tgz.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    tgz_srv.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&tgz_srv).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_dir = dir.path().join("ppm");
        std::fs::create_dir_all(&home).unwrap();
        let url = format!("http://{addr}/ui-ux-pro-max-cli-2.15.0.tgz");

        let res1 = install_design_skill_with_pkg(
            &home,
            &ppm_dir,
            None,
            &["claude".into(), "codex".into()],
            &url,
            &sha,
        )
        .await
        .expect("first install should succeed");
        assert_eq!(res1.len(), 2);
        assert_eq!(res1[0]["installed"], true);
        assert_eq!(res1[0]["companions"], json!(["brand"]));
        let skill_md = std::fs::read_to_string(home.join(".claude/skills/ui-ux-pro-max/SKILL.md")).unwrap();
        assert!(skill_md.contains("description: \"Design: guide\""));
        assert!(skill_md.contains("Run ~/.claude/skills/ui-ux-pro-max/scripts/search.py"));
        assert!(skill_md.contains("Quick ref"));
        assert!(home.join(".agents/skills/ui-ux-pro-max/scripts/search.py").exists());
        assert!(home.join(".agents/skills/brand/SKILL.md").exists());

        // Second install sees existing folders and returns installed=false
        let res2 = install_design_skill_with_pkg(
            &home,
            &ppm_dir,
            None,
            &["claude".into(), "codex".into()],
            &url,
            &sha,
        )
        .await
        .expect("second install should report already installed");
        assert_eq!(res2[0]["installed"], false);
        assert_eq!(res2[1]["installed"], false);

        let _ = srv.await;
    }

    #[test]
    fn rejects_path_traversal_in_archive() {
        let tgz = build_tgz(&[("package/assets/../evil.txt", b"boom")]);
        let err = read_assets(&tgz).unwrap_err();
        assert!(err.contains("Unexpected path"), "unexpected err: {err}");
    }

    #[tokio::test]
    async fn dedups_concurrent_installs_and_survives_dropped_first_caller() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        static TEST_SLOT: OnceLock<InFlightSlot> = OnceLock::new();
        let slot = TEST_SLOT.get_or_init(|| Mutex::new(None));

        let claude_cfg = json!({
            "folderStructure": { "skillPath": "skills/ui-ux-pro-max", "filename": "SKILL.md" },
            "scriptPath": "skills/ui-ux-pro-max/scripts/search.py",
            "title": "UI UX Pro Max",
            "description": "Design intelligence",
            "skillOrWorkflow": "skill"
        })
        .to_string();
        let tgz = build_tgz(&[
            ("package/assets/templates/platforms/claude.json", claude_cfg.as_bytes()),
            ("package/assets/templates/base/skill-content.md", b"# {{TITLE}}\n{{SCRIPT_PATH}}\n"),
            ("package/assets/templates/base/quick-reference.md", b""),
            ("package/assets/scripts/search.py", b"print('ok')\n"),
        ]);
        let sha = format!("{:x}", Sha256::digest(&tgz));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let downloads = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let dl_cnt = downloads.clone();
        let tgz_srv = tgz.clone();
        let srv = tokio::spawn(async move {
            let mut started_tx = Some(started_tx);
            let mut release_rx = Some(release_rx);
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                dl_cnt.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                if let Some(tx) = started_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.take() {
                    let _ = rx.await;
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    tgz_srv.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&tgz_srv).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_dir = dir.path().join("ppm");
        std::fs::create_dir_all(&home).unwrap();
        let url = format!("http://{addr}/ui-ux-pro-max-cli-2.15.0.tgz");

        let mut first = Box::pin(install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url.clone(),
            sha.clone(),
        ));
        // Poll first caller until the HTTP download is active, then join with second caller and drop first.
        tokio::select! {
            _ = &mut first => panic!("first install finished before server released response"),
            _ = started_rx => {}
        }
        let mut second = Box::pin(install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url.clone(),
            sha.clone(),
        ));
        tokio::select! {
            _ = &mut second => panic!("second install finished before server released response"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
        }
        drop(first);

        let _ = release_tx.send(());
        let res = second.await.expect("second caller should receive completed install");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0]["installed"], true);
        assert_eq!(downloads.load(Ordering::SeqCst), 1, "concurrent callers must share one download");

        // Slot must be cleared after completion so a follow-up call starts cleanly and sees already installed.
        let res2 = install_design_skill_dedup(
            slot,
            home.clone(),
            ppm_dir.clone(),
            None,
            vec!["claude".into()],
            url,
            sha,
        )
        .await
        .expect("follow-up install should not wedge");
        assert_eq!(res2[0]["installed"], false);
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
        let _ = srv.await;
    }
}
