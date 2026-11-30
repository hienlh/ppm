use super::*;
use std::{
    collections::BTreeMap, fs::File, io::Write, os::fd::AsRawFd, process::Stdio, time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
    time::Instant,
};

fn globs(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut start = 0;
    for (end, ch) in raw.char_indices().chain(std::iter::once((raw.len(), ','))) {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let g = raw[start..end].trim();
                if !g.is_empty() {
                    out.push(g.to_owned());
                }
                start = end + 1;
            }
            _ => {}
        }
    }
    out
}
fn matches_case(text: &str, r: &str) -> String {
    for sep in ['-', '_'] {
        let other = if sep == '-' { '_' } else { '-' };
        let split =
            |c| text.contains(c) && r.contains(c) && text.split(c).count() == r.split(c).count();
        if split(sep) && !split(other) {
            return text
                .split(sep)
                .zip(r.split(sep))
                .map(|(a, b)| matches_case(a, b))
                .collect::<Vec<_>>()
                .join(&sep.to_string());
        }
    }
    if text.is_empty() {
        return r.into();
    }
    if text == text.to_uppercase() {
        return r.to_uppercase();
    }
    if text == text.to_lowercase() {
        return r.to_lowercase();
    }
    let mut chars = r.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if text.starts_with(char::is_uppercase) {
        format!("{}{}", first.to_uppercase(), chars.as_str())
    } else if text.starts_with(char::is_lowercase) {
        format!("{}{}", first.to_lowercase(), chars.as_str())
    } else {
        r.into()
    }
}
fn replacement(raw: &str, is_regex: bool) -> String {
    if !is_regex {
        return raw.replace('$', "$$");
    }
    static VAR: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\$(\$|&|[0-9]{1,2})?").unwrap());
    VAR.replace_all(raw, |c: &regex::Captures| {
        match c.get(1).map(|v| v.as_str()) {
            Some("&") => "${0}".into(),
            Some("$") | None => "$$".into(),
            Some(n) => format!("${{{n}}}"),
        }
    })
    .into_owned()
}
fn rgbytes(d: &Value) -> Vec<u8> {
    d["text"]
        .as_str()
        .map(|s| s.as_bytes().to_owned())
        .or_else(|| d["bytes"].as_str().and_then(|s| STANDARD.decode(s).ok()))
        .unwrap_or_default()
}
fn context(s: &str, limit: usize, reverse: bool) -> &str {
    let mut units = 0;
    if reverse {
        for (i, c) in s.char_indices().rev() {
            units += c.len_utf16();
            if units > limit {
                return &s[i + c.len_utf8()..];
            }
        }
    } else {
        for (i, c) in s.char_indices() {
            units += c.len_utf16();
            if units > limit {
                return &s[..i];
            }
        }
    }
    s
}
#[derive(Default)]
struct Matches {
    files: BTreeMap<String, Vec<Value>>,
    total: usize,
    limit: bool,
}
impl Matches {
    fn collect(&mut self, line: &str, paths: &HashMap<String, String>, keep_case: bool) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if event["type"] != "match" {
            return;
        }
        let d = &event["data"];
        let Some(path) = d["path"]["text"].as_str().and_then(|s| paths.get(s)) else {
            return;
        };
        let data = rgbytes(&d["lines"]);
        let bytes = data
            .strip_suffix(b"\r\n")
            .or_else(|| data.strip_suffix(b"\n"))
            .unwrap_or(&data);
        for sub in d["submatches"].as_array().into_iter().flatten() {
            if self.total == 20_000 {
                self.limit = true;
                break;
            }
            let a = (sub["start"].as_u64().unwrap_or(0) as usize).min(bytes.len());
            let b = (sub["end"].as_u64().unwrap_or(0) as usize).clamp(a, bytes.len());
            let prefix = String::from_utf8_lossy(&bytes[..a]);
            let text = String::from_utf8_lossy(&bytes[a..b]);
            let suffix = String::from_utf8_lossy(&bytes[b..]);
            let before = context(&prefix, 26, true);
            let mut m = json!({"line":d["line_number"],"column":prefix.encode_utf16().count(),"length":text.encode_utf16().count(),"text":text,"before":before.trim_start(),"cutBefore":before.len()!=prefix.len(),"after":context(&suffix,250,false)});
            if let Some(rep) = sub.get("replacement") {
                let raw = rgbytes(rep);
                let r = String::from_utf8_lossy(&raw);
                m["replacement"] = if keep_case {
                    matches_case(&text, &r)
                } else {
                    r.into_owned()
                }
                .into();
            }
            self.files.entry(path.clone()).or_default().push(m);
            self.total += 1;
        }
    }
}
async fn batch(q: &Params, files: &[(File, String)], found: &mut Matches) -> Result<(), Failure> {
    let mut cmd = Command::new("rg");
    cmd.args(["--json", "--no-config", "--engine=auto", "--with-filename"]);
    let enabled = |k: &str| q.get(k).is_some_and(|v| v == "true");
    if !enabled("regex") {
        cmd.arg("-F");
    }
    if !enabled("caseSensitive") {
        cmd.arg("-i");
    }
    if enabled("wholeWord") {
        cmd.arg("-w");
    }
    if let Some(r) = q.get("replace") {
        cmd.arg("-r").arg(replacement(r, enabled("regex")));
    }
    cmd.arg("--").arg(&q["q"]);
    let mut paths = HashMap::new();
    for (file, name) in files {
        let fd = format!("/proc/self/fd/{}", file.as_raw_fd());
        cmd.arg(&fd);
        paths.insert(fd, name.clone());
        rustix::io::fcntl_setfd(file, rustix::io::FdFlags::empty())
            .map_err(|e| bad(e.to_string()))?;
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // prctl runs in the child before exec so it cannot outlive a cancelled search host.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
                .map_err(Into::into)
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Failure(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let stderr = child.stderr.take().unwrap();
    let errors = tokio::spawn(async move {
        let mut out = Vec::new();
        let _ = stderr.take(65536).read_to_end(&mut out).await;
        out
    });
    while let Some(line) = lines.next_line().await.map_err(|e| bad(e.to_string()))? {
        found.collect(&line, &paths, enabled("preserveCase"));
        if found.limit {
            let _ = child.kill().await;
            break;
        }
    }
    let code = child.wait().await.map_err(|e| bad(e.to_string()))?.code();
    let stderr = errors.await.unwrap_or_default();
    if !found.limit && !matches!(code, Some(0 | 1)) && !stderr.is_empty() {
        let message = String::from_utf8_lossy(&stderr)
            .trim()
            .trim_start_matches("rg: ")
            .to_owned();
        return Err(bad(message));
    }
    Ok(())
}
pub(super) async fn run(root: Project, q: Params) -> Result<Value, Failure> {
    let ignores = q.get("useIgnore").is_none_or(|v| v != "false");
    let compile = |key: &str| {
        globs(q.get(key).map(String::as_str).unwrap_or(""))
            .into_iter()
            .map(|s| ppm_walk::glob_to_regex(&s))
            .collect::<Vec<_>>()
    };
    let includes = compile("include");
    let excludes = compile("exclude");
    let walker = ignore::WalkBuilder::new(&root.path)
        .standard_filters(ignores)
        .hidden(false)
        .follow_links(false)
        .filter_entry(move |e| {
            if e.depth() == 0 {
                return true;
            }
            let n = e.file_name().to_string_lossy();
            !(ignores
                && (matches!(
                    n.as_ref(),
                    "node_modules"
                        | ".git"
                        | "dist"
                        | ".next"
                        | "build"
                        | ".turbo"
                        | "coverage"
                        | "__pycache__"
                        | "bun.lock"
                ) || n.ends_with(".min.js")
                    || n.ends_with(".map")
                    || n.ends_with(".lock")))
        })
        .build();
    let mut found = Matches::default();
    let mut files = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut timeout = false;
    for item in walker.flatten() {
        if Instant::now() >= deadline {
            timeout = true;
            break;
        }
        if !item.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = item.path().strip_prefix(&root.path) else {
            continue;
        };
        let rel = rel.to_string_lossy();
        if (!includes.is_empty() && !includes.iter().any(|r| r.is_match(&rel)))
            || excludes.iter().any(|r| r.is_match(&rel))
        {
            continue;
        }
        if let Ok(file) = root.file(&rel) {
            files.push((file, rel.into_owned()));
        }
        if files.len() == 64 {
            match tokio::time::timeout_at(deadline, batch(&q, &files, &mut found)).await {
                Ok(r) => r?,
                Err(_) => {
                    timeout = true;
                    break;
                }
            }
            files.clear();
            if found.limit {
                break;
            }
        }
    }
    if !timeout && !found.limit && !files.is_empty() {
        match tokio::time::timeout_at(deadline, batch(&q, &files, &mut found)).await {
            Ok(r) => r?,
            Err(_) => timeout = true,
        }
    }
    let results: Vec<_> = found
        .files
        .into_iter()
        .map(|(file, matches)| json!({"file":file,"matches":matches}))
        .collect();
    let mut value = json!({"engine":"rg","results":results,"total":found.total,"files":results.len(),"limitHit":found.limit});
    if timeout {
        value["incomplete"] = "timeout".into();
    }
    Ok(value)
}
pub(crate) async fn main() -> crate::storage::Result<()> {
    let req: Request = serde_json::from_reader(std::io::stdin().lock())?;
    let home = crate::storage::data_home()?;
    let user = PathBuf::from(std::env::var_os("HOME").ok_or("HOME required")?);
    let guard = std::sync::Arc::new(crate::protected::Protected::new(&home, &user)?);
    guard.remember(req.identities)?;
    let root = Project::open(req.root, &home, "search", guard).map(|root| root.confined());
    let result = match root {
        Ok(root) => {
            if let Some(body) = req.replace {
                super::super::replace::execute(root, body)
            } else {
                run(root, req.options).await
            }
        }
        Err(e) => Err(e),
    };
    let (status, value) = match result {
        Ok(value) => (200, value),
        Err(Failure(code, error)) => (code.as_u16(), json!({"ok":false,"error":error})),
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&status.to_be_bytes())?;
    if req.gzip {
        let mut gzip = flate2::write::GzEncoder::new(stdout, flate2::Compression::fast());
        serde_json::to_writer(&mut gzip, &value)?;
        drop(gzip.finish()?);
    } else {
        serde_json::to_writer(stdout, &value)?;
    }
    Ok(())
}
