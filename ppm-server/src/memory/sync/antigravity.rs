use super::*;

fn directories(path: &Path) -> Result<Vec<fs::DirEntry>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(meta) if !meta.is_dir() => return Err("expected a directory".into()),
        Err(e) => return Err(e.into()),
        _ => {}
    }
    let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    Ok(entries)
}

fn markdown(dir: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    for entry in directories(dir)? {
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            markdown(&path, paths)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            paths.push(path);
        }
    }
    Ok(())
}

fn item(dir: &Path, folder: &str, copies: &mut Copies<'_>) -> Result<()> {
    let metadata = dir.join("metadata.json");
    let raw = read(&metadata)?;
    let meta: Value = serde_json::from_str(&raw).map_err(|_| "metadata.json is not valid JSON")?;
    if !meta.is_object() {
        return Err("metadata.json is not a JSON object".into());
    }
    let title = meta["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or("metadata.json has no title")?;
    let record = json!({"name":title,"description":meta["summary"].as_str().unwrap_or("").trim(),"type":"reference"});
    let root = dir.join("artifacts");
    let mut paths = Vec::new();
    markdown(&root, &mut paths)?;
    paths.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    let mut hash = Sha256::new();
    hash.update(raw);
    let mut body = String::new();
    let mut full = false;
    for path in paths {
        let rel = path.strip_prefix(&root)?.to_string_lossy();
        let text = read(&path)?;
        hash.update([0]);
        hash.update(rel.as_bytes());
        hash.update([0]);
        hash.update(text.as_bytes());
        if !full {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&format!("## {rel}\n\n{}", text.trim_end()));
            if body.len() > 65536 {
                body.truncate(body.floor_char_boundary(65536));
                full = true;
            }
        }
    }
    let stamp = jiff::Timestamp::try_from(fs::metadata(metadata)?.modified()?)?.to_string();
    copies.put(
        &format!("agy-{folder}"),
        record,
        &body,
        &format!("{:x}", hash.finalize()),
        &dir.to_string_lossy(),
        &stamp,
    )
}

pub(super) fn import(copies: &mut Copies<'_>) -> Result<()> {
    let root = PathBuf::from(std::env::var_os("HOME").ok_or("HOME missing")?)
        .join(".gemini/antigravity/knowledge");
    for entry in directories(&root)? {
        if entry.file_type()?.is_dir() {
            let folder = entry.file_name().to_string_lossy().into_owned();
            if let Err(e) = item(&entry.path(), &folder, copies) {
                copies.skipped.push(format!("{folder}: {e}"));
            }
        }
    }
    Ok(())
}
