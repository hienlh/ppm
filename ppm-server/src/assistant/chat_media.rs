//! Card-gated media delivery to an existing Codex chat.
use super::*;
pub(super) async fn send(ctx: &Ctx<'_>, args: &Value) -> Result<Value, Refusal> {
    if is_unattended_turn(ctx.s, ctx.session) { return text(UNATTENDED_TURN_REFUSAL); }
    let chat = resolve_chat(ctx, args).await.map_err(Refusal::Text)?;
    // provider-lint: allow(native media input is currently a Codex-only capability, other providers are refused)
    if chat.provider_id != "codex" { return text("Choose a Codex chat for native media attachments"); }
    let path = args["path"].as_str().ok_or_else(|| Refusal::Text("path is required".into()))?;
    let source = validate_source(ctx.s, &chat.project.path, path).map_err(|e| Refusal::Text(e.to_string()))?;
    let prompt = args["prompt"].as_str().filter(|v| !v.trim().is_empty() && v.len() <= 32000)
        .ok_or_else(|| Refusal::Text("A prompt of 1 to 32000 bytes is required".into()))?;
    let summary = json!({"headline":format!("Send media to {}",chat.name),
        "facts":chat_card_facts(&chat.project.name, chat.facts.title.as_deref(), &chat.session_id, chat.provider_id),
        "warning":format!("File: {}\nPrompt: {}\nThe model receives audio and sampled frames when supported.",source.display(),prompt)});
    ctx.approve_for("chat_send_media", args.clone(), summary, json!({"sessionId":chat.session_id}),
        Some("It sends file contents to a model and starts a chat turn".into())).await?;
    let checked = validate_source(ctx.s, &chat.project.path, path).map_err(|e| Refusal::Text(e.to_string()))?;
    if checked != source { return text("The file changed while approval waited; attach it again"); }
    let uploads = ctx.s.home.join("uploads");
    std::fs::create_dir_all(&uploads).map_err(|e| Refusal::Text(e.to_string()))?;
    let uploaded = uploads.join(format!("{}-{}", uuid::Uuid::new_v4(), source.file_name().unwrap().to_string_lossy()));
    use std::io::Read;
    let file = std::fs::File::open(&source).map_err(|e| Refusal::Text(e.to_string()))?;
    let mut output = std::fs::File::create(&uploaded).map_err(|e| Refusal::Text(e.to_string()))?;
    let count = std::io::copy(&mut file.take(crate::chat::media::MAX_BYTES + 1), &mut output)
        .map_err(|e| Refusal::Text(e.to_string()))?;
    drop(output);
    if count > crate::chat::media::MAX_BYTES {
        let _ = std::fs::remove_file(&uploaded);
        return text("Media exceeds 128 MiB");
    }
    let target = crate::chat::socket::open_for_delivery_provider(ctx.s.clone(), chat.project.name, chat.session_id, "codex")
        .await.map_err(|e| Refusal::Text(e.1))?;
    let queued = target.submit(json!({"type":"message","content":prompt,"mediaPaths":[uploaded],
        "clientMessageId":uuid::Uuid::new_v4().to_string(),"priority":"later","_queuedBy":ctx.session}))
        .map_err(|e| Refusal::Text(e.to_string()))?;
    Ok(json!({"queued":queued,"sent":true}))
}

fn validate_source(s: &Server, project: &str, path: &str) -> std::io::Result<PathBuf> {
    if let Ok(upload) = crate::chat::media::source(&s.home, path) { return Ok(upload); }
    let root = std::fs::canonicalize(project)?;
    let asked = Path::new(path);
    let asked = if asked.is_absolute() { asked.to_owned() } else { root.join(asked) };
    let meta = std::fs::symlink_metadata(&asked)?;
    let file = std::fs::canonicalize(&asked)?;
    let places = super::super::private_paths::Places::live(&s.home);
    if !file.starts_with(&root) || meta.file_type().is_symlink() || !meta.is_file()
        || meta.len() == 0 || meta.len() > crate::chat::media::MAX_BYTES
        || !crate::chat::media::is_media(&file)
        || super::super::private_paths::is_private_path(&file, &places, &[root]) {
        return Err(std::io::Error::other("Choose an uploaded media file or a non-private media file inside this project (max 128 MiB)"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_media_refuses_files_outside_the_project_and_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let server = crate::test_server(home.path());
        let root = project.path().to_str().unwrap();
        std::fs::write(project.path().join("clip.mp4"), b"fixture").unwrap();
        assert!(super::validate_source(&server, root, "clip.mp4").is_ok());
        std::fs::write(home.path().join("secret.wav"), b"fixture").unwrap();
        assert!(super::validate_source(&server, root, home.path().join("secret.wav").to_str().unwrap()).is_err());
        #[cfg(unix)] {
            std::os::unix::fs::symlink(home.path().join("secret.wav"), project.path().join("link.wav")).unwrap();
            assert!(super::validate_source(&server, root, "link.wav").is_err());
        }
    }
}
