use super::{catalog, socket::REGISTRY};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path as RoutePath, State},
    http::StatusCode,
    routing::post,
    Router,
};
use serde_json::{json, Value};
use std::{io, path::Path, time::Duration};
use tokio::process::Command;

fn fail(msg: impl ToString) -> api::Failure {
    api::Failure(StatusCode::INTERNAL_SERVER_ERROR, msg.to_string())
}
async fn run(cmd: &mut Command, timeout: u64) -> io::Result<()> {
    use std::process::Stdio;
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    cmd.stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(timeout), cmd.status()).await??;
    if status.success() {
        return Ok(());
    }
    use std::io::{Read, Seek, SeekFrom};
    for mut log in [stderr, stdout] {
        let size = log.metadata()?.len();
        log.seek(SeekFrom::Start(size.saturating_sub(1024)))?;
        let mut buf = Vec::new();
        log.take(1024).read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        if !text.trim().is_empty() {
            return Err(io::Error::other(
                text.trim()
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<String>(),
            ));
        }
    }
    Err(io::Error::other(format!("exit {status}")))
}
fn definition(body: &Bytes) -> Result<&'static Value, api::Failure> {
    let payload: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    REGISTRY
        .iter()
        .find(|d| d["id"] == payload["serverId"])
        .ok_or_else(|| api::bad("No such language server"))
}
async fn apply(s: Server, body: Bytes, project: Option<String>, remove: bool) -> api::Reply {
    let d = definition(&body)?;
    let name = d["displayName"].as_str().unwrap();
    let id = d["id"].as_str().unwrap();
    let _guard = s.lsp_install.lock().await;
    let dir = s.home.join("lsp-servers");
    let cwd = match project {
        Some(p) => api::db(s.clone(), move |db| api::project_path(db, &p))
            .await?
            .into(),
        None => std::env::current_dir().map_err(fail)?,
    };
    let plan = &d["install"];
    let tool = plan["with"].as_str().ok_or_else(|| {
        api::bad(format!(
            "PPM cannot install {name}. Install it yourself: {}",
            d["installHint"].as_str().unwrap_or("")
        ))
    })?;
    if remove
        && !matches!(
            catalog::resolve(d, &[], &s.home).await.map(|(_, o)| o),
            Some("rustup" | "ppm")
        )
    {
        return Err(api::bad(format!(
            "PPM did not install {name}, so there is nothing for it to remove."
        )));
    }
    tokio::fs::create_dir_all(&dir).await.map_err(fail)?;
    let bin = d["command"].as_str().unwrap();
    let mut cmd = Command::new(tool);
    cmd.current_dir(&dir);
    match (tool, remove) {
        ("download", false) => release(d, &dir).await.map_err(fail)?,
        ("download", true) => tokio::fs::remove_dir_all(dir.join(id))
            .await
            .map_err(fail)?,
        ("go", true) => tokio::fs::remove_file(dir.join("bin").join(bin))
            .await
            .map_err(fail)?,
        ("gem", true) => tokio::fs::remove_dir_all(dir.join("ruby"))
            .await
            .map_err(fail)?,
        _ => {
            if !catalog::installable(d) {
                return Err(fail(format!(
                    "{tool} is not installed on this host, so PPM cannot install {name}."
                )));
            }
            let label = match tool {
                "bun" => {
                    let packages: Vec<_> = plan["packages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    let manifest = dir.join("package.json");
                    if !manifest.exists() {
                        tokio::fs::write(manifest,b"{\"name\":\"ppm-lsp-servers\",\"private\":true,\"dependencies\":{}}\n").await.map_err(fail)?;
                    }
                    if remove {
                        cmd.arg("remove")
                            .args(packages.iter().map(|p| catalog::package_name(p)));
                    } else {
                        cmd.arg("add").args(&packages);
                    }
                    packages.join(" ")
                }
                "rustup" => {
                    let component = plan["component"].as_str().unwrap();
                    cmd.current_dir(&cwd).args([
                        "component",
                        if remove { "remove" } else { "add" },
                        component,
                    ]);
                    component.to_owned()
                }
                "go" => {
                    let module = plan["module"].as_str().unwrap();
                    let dest = dir.join("bin");
                    tokio::fs::create_dir_all(&dest).await.map_err(fail)?;
                    cmd.env("GOBIN", dest).args(["install", module]);
                    module.to_owned()
                }
                "gem" => {
                    let gem = plan["gem"].as_str().unwrap();
                    let root = dir.join("ruby");
                    cmd.env_remove("GEM_PATH")
                        .env_remove("GEM_HOME")
                        .args(["install", "--no-document", "--install-dir"])
                        .arg(&root)
                        .arg("--bindir")
                        .arg(root.join("bin"))
                        .arg(gem);
                    gem.to_owned()
                }
                _ => return Err(fail("Invalid registry entry")),
            };
            run(&mut cmd, 300).await.map_err(|e| {
                fail(if remove {
                    format!("Could not remove {label}: {e}")
                } else {
                    format!("{label} failed to install: {e}")
                })
            })?;
            if !remove {
                let found = match tool {
                    "bun" => catalog::package_command(
                        &dir,
                        catalog::package_name(plan["packages"][0].as_str().unwrap()),
                        bin,
                    )
                    .is_some(),
                    "go" => dir.join("bin").join(bin).is_file(),
                    "gem" => dir.join("ruby/bin").join(bin).is_file(),
                    _ => catalog::resolve(d, &[&cwd], &s.home)
                        .await
                        .is_some_and(|(_, o)| o == "rustup"),
                };
                if !found {
                    return Err(fail(format!("Installed {label}, but it provides no {bin}")));
                }
            }
        }
    }
    Ok(api::ok(json!({"id":id,"displayName":name})))
}

async fn release(d: &Value, dir: &Path) -> io::Result<()> {
    let asset = catalog::asset(d);
    let url = asset["url"]
        .as_str()
        .ok_or_else(|| io::Error::other("No release for this host"))?;
    let stage = tempfile::tempdir_in(dir)?;
    let archive = stage.path().join("archive");
    run(
        Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-time",
                "300",
                "--output",
            ])
            .arg(&archive)
            .arg(url),
        300,
    )
    .await?;
    install_archive(
        d["id"].as_str().unwrap(),
        asset,
        &archive,
        stage.path(),
        dir,
    )
    .await
}
async fn install_archive(
    id: &str,
    asset: &Value,
    archive: &Path,
    stage: &Path,
    dir: &Path,
) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let path = archive.to_owned();
    let digest = tokio::task::spawn_blocking(move || {
        let mut hash = Sha256::new();
        io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
        Ok::<_, io::Error>(format!("{:x}", hash.finalize()))
    })
    .await??;
    if asset["sha256"] != digest {
        return Err(io::Error::other("Release checksum mismatch"));
    }
    let next = stage.join("release");
    tokio::fs::create_dir(&next).await?;
    if asset["archive"] == "zip" && catalog::on_path("unzip").is_some() {
        run(
            Command::new("unzip")
                .arg("-q")
                .arg(archive)
                .arg("-d")
                .arg(&next),
            300,
        )
        .await?;
    } else {
        let zip = asset["archive"] == "zip";
        run(
            Command::new(if zip { "bsdtar" } else { "tar" })
                .arg(if zip { "-xf" } else { "-xzf" })
                .arg(archive)
                .arg("-C")
                .arg(&next),
            300,
        )
        .await?;
    }
    let bin = next.join(asset["binary"].as_str().unwrap());
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).await?;
    run(Command::new(bin).arg("--version").current_dir(stage), 30).await?;
    let dest = dir.join(id);
    let previous = stage.join("previous");
    let saved = match std::fs::rename(&dest, &previous) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if let Err(e) = std::fs::rename(&next, &dest) {
        if saved {
            std::fs::rename(previous, dest)?;
        }
        return Err(e);
    }
    Ok(())
}
pub fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/lsp/install",
            post(|State(s): State<Server>, b: Bytes| apply(s, b, None, false)),
        )
        .route(
            "/api/lsp/uninstall",
            post(|State(s): State<Server>, b: Bytes| apply(s, b, None, true)),
        )
        .route(
            "/api/project/{name}/lsp/install",
            post(
                |State(s): State<Server>, RoutePath(p): RoutePath<String>, b: Bytes| {
                    apply(s, b, Some(p), false)
                },
            ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[tokio::test]
    async fn verified_release_replaces_only_after_a_successful_probe() {
        for (id, kind) in [("lua", "tar.gz"), ("clangd", "zip")] {
            let dir = tempfile::tempdir().unwrap();
            let stage = tempfile::tempdir_in(dir.path()).unwrap();
            let source = tempfile::tempdir().unwrap();
            let binary = source.path().join("fixture");
            std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
            let archive = stage.path().join(format!("fixture.{kind}"));
            let mut pack = if kind == "zip" {
                let mut c = Command::new("zip");
                c.arg("-q").arg(&archive);
                c
            } else {
                let mut c = Command::new("tar");
                c.arg("-czf").arg(&archive);
                c
            };
            run(pack.current_dir(source.path()).arg("fixture"), 10)
                .await
                .unwrap();
            let digest = format!("{:x}", Sha256::digest(std::fs::read(&archive).unwrap()));
            let fixture = json!({"archive":kind,"binary":"fixture","sha256":digest});
            let dest = dir.path().join(id);
            std::fs::create_dir(&dest).unwrap();
            std::fs::write(dest.join("old"), "previous version").unwrap();
            let production = catalog::asset(REGISTRY.iter().find(|d| d["id"] == id).unwrap());
            assert!(
                install_archive(id, production, &archive, stage.path(), dir.path())
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("checksum")
            );
            assert!(dest.join("old").is_file());
            install_archive(id, &fixture, &archive, stage.path(), dir.path())
                .await
                .unwrap();
            assert!(dest.join("fixture").is_file() && !dest.join("old").exists());
        }
    }
}
