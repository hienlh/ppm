//! What must still hold when a paper is used, past its match with the call:
//! - a message: its draft file still hashes to what the user signed;
//! - a merge: GitHub says the PR is open on the signed branches and every check passed at its head commit, the head is
//!   pinned for the merge (Claude: PPM adds `--match-head-commit` to the command; elsewhere the signed command must
//!   already pin it), and a PR touching money or rules has another chat's blind check at that commit.
use super::{blind, store::Paper, target_shell};
use crate::{api, Server};
use serde_json::Value;

/// Whether the place that asks can change the command it lets run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pin {
    /// Claude: the allow carries `updatedInput`.
    Command,
    /// Codex: an approval answers yes or no.
    None,
}

const MAX_DRAFT: u64 = 64 * 1024;

/// The project file a project declares its money and rules paths in.
pub(crate) const PROJECT_FILE: &str = ".ppm/papers.json";

/// Reads a draft file for its sha256 and text: a plain file, at most 64 KB, UTF-8.
pub(crate) fn read_draft(path: &str) -> Result<(String, String), String> {
    let p = std::path::Path::new(path);
    if !p.is_absolute() {
        return Err("The draft file must be named by its full path.".into());
    }
    let meta = std::fs::symlink_metadata(p).map_err(|_| "The draft file cannot be read.".to_owned())?;
    if !meta.is_file() {
        return Err("The draft file must be a plain file (not a link or a folder).".into());
    }
    if meta.len() > MAX_DRAFT {
        return Err("The draft file is larger than 64 KB.".into());
    }
    let bytes = std::fs::read(p).map_err(|_| "The draft file cannot be read.".to_owned())?;
    let text = String::from_utf8(bytes).map_err(|_| "The draft file is not UTF-8 text.".to_owned())?;
    Ok((super::store::sha256_hex(&text), text))
}

/// Whether every check GitHub reports for the head commit passed. None reported is not green: a PR with no CI is not
/// "CI green".
pub(crate) fn checks_green(rollup: &Value) -> Result<(), String> {
    let checks = rollup.as_array().filter(|c| !c.is_empty()).ok_or("GitHub reports no checks for this PR")?;
    for c in checks {
        let name = c["name"].as_str().or(c["context"].as_str()).unwrap_or("a check");
        let ok = match c["__typename"].as_str() {
            Some("StatusContext") => c["state"] == "SUCCESS",
            _ => c["status"] == "COMPLETED" && matches!(c["conclusion"].as_str(), Some("SUCCESS" | "NEUTRAL" | "SKIPPED")),
        };
        if !ok {
            return Err(format!("check \"{}\" has not passed", name.chars().take(80).collect::<String>()));
        }
    }
    Ok(())
}

/// The head commit to merge at, from GitHub's view of the PR (`gh pr view --json
/// state,baseRefName,headRefName,headRefOid,statusCheckRollup,files`): open, on the signed branches, every check green.
pub(crate) fn merge_ready(locked: &Value, pr: &Value) -> Result<String, String> {
    if pr["state"] != "OPEN" {
        return Err(format!("the PR is {}, not open", pr["state"].as_str().unwrap_or("unknown").to_ascii_lowercase()));
    }
    if pr["baseRefName"] != locked["base"] || pr["headRefName"] != locked["head"] {
        return Err("the PR's branches are not the ones the user signed".into());
    }
    let head = pr["headRefOid"].as_str().filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("GitHub did not name the PR's head commit")?;
    checks_green(&pr["statusCheckRollup"])?;
    // GitHub's own word on it: a required check not started yet, a missing review or a conflict is not CLEAN.
    if !matches!(pr["mergeStateStatus"].as_str(), Some("CLEAN" | "HAS_HOOKS")) {
        return Err(format!("GitHub says the PR is not ready to merge ({})", pr["mergeStateStatus"].as_str().unwrap_or("unknown").to_ascii_lowercase()));
    }
    Ok(head.to_ascii_lowercase())
}

/// Whether the PR needs a blind check: the signer said so, or it changes a path the project declares (`blindCheck`
/// globs in [`PROJECT_FILE`]). GitHub lists at most 100 files: a PR at that limit may change more, so it needs one
/// when the project declares any path.
pub(crate) fn needs_blind_check(locked: &Value, pr: &Value, globs: &[String]) -> bool {
    if locked["blindCheck"] == true {
        return true;
    }
    if globs.is_empty() {
        return false;
    }
    let files: Vec<&str> = pr["files"].as_array().map(|f| f.iter().filter_map(|x| x["path"].as_str()).collect()).unwrap_or_default();
    if files.len() >= 100 || files.is_empty() {
        return true;
    }
    // A PR that changes the declaration itself could be the one that narrows it.
    if files.iter().any(|f| f.trim_start_matches("./") == PROJECT_FILE) {
        return true;
    }
    let mut set = globset::GlobSetBuilder::new();
    for g in globs {
        match globset::Glob::new(g) {
            Ok(glob) => {
                set.add(glob);
            }
            // A pattern PPM cannot read is taken as "everything": the safe side.
            Err(_) => return true,
        }
    }
    match set.build() {
        Ok(set) => files.iter().any(|f| set.is_match(f)),
        Err(_) => true,
    }
}

/// The `blindCheck` globs a project declares, or none when it has no such file (or no such list).
pub(crate) fn declared_globs(project_path: &str) -> Result<Option<Vec<String>>, String> {
    if project_path.is_empty() {
        return Ok(None);
    }
    let file = std::path::Path::new(project_path).join(PROJECT_FILE);
    let Ok(raw) = std::fs::read_to_string(&file) else { return Ok(None) };
    globs_in(&raw)
}

fn globs_in(raw: &str) -> Result<Option<Vec<String>>, String> {
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| format!("{PROJECT_FILE} is not valid JSON"))?;
    Ok(v["blindCheck"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()))
}

/// Every money and rules path declared for a merge: on the PR's base branch on GitHub (which the chat cannot change
/// from its folder), in the chat's project folder, and `also` (what the paper locked). Each found once.
pub(crate) async fn all_declared(repo: &str, base: &str, project_path: &str, also: &[String]) -> Result<Vec<String>, String> {
    let mut out = also.to_vec();
    let remote = fetch_declared(repo, base).await?;
    for g in remote.into_iter().flatten().chain(declared_globs(project_path)?.into_iter().flatten()) {
        if !out.contains(&g) {
            out.push(g);
        }
    }
    Ok(out)
}

#[cfg(test)]
static FAKE_DECLARED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, String>>> = std::sync::LazyLock::new(Default::default);

/// Tests stand in the `.ppm/papers.json` a repo's branch holds on GitHub.
#[cfg(test)]
pub(crate) fn fake_declared(repo: &str, base: &str, raw: &str) {
    FAKE_DECLARED.lock().unwrap().insert(format!("{repo}@{base}"), raw.to_owned());
}

#[cfg(test)]
async fn fetch_declared(repo: &str, base: &str) -> Result<Option<Vec<String>>, String> {
    match FAKE_DECLARED.lock().unwrap().get(&format!("{repo}@{base}")) {
        Some(raw) => globs_in(raw),
        None => Ok(None),
    }
}

/// The `.ppm/papers.json` on `base` of `repo` on GitHub, read through `gh`; none when the branch has no such file.
#[cfg(not(test))]
async fn fetch_declared(repo: &str, base: &str) -> Result<Option<Vec<String>>, String> {
    // `ref` as a field of a GET, so gh encodes it; the branch is GitHub's own name for the PR's base, which exists while
    // the PR is open, so a 404 here is the file missing from it.
    let path = format!("repos/{repo}/contents/{PROJECT_FILE}");
    let reference = format!("ref={base}");
    let mut cmd = crate::hidden_spawn::tokio_command("gh");
    cmd.args(["api", "-X", "GET", "-H", "Accept: application/vnd.github.raw+json", &path, "-f", &reference]).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "gh took longer than 30 seconds to answer".to_owned())?
        .map_err(|e| format!("gh could not run: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        // No such file on that branch: nothing declared there. Anything else is not read as "nothing".
        return if err.contains("404") { Ok(None) } else { Err(format!("gh could not read {PROJECT_FILE}: {}", err.lines().next().unwrap_or("").chars().take(200).collect::<String>())) };
    }
    globs_in(&String::from_utf8_lossy(&out.stdout))
}

/// The path of the project a chat belongs to, as `projects` stores it.
pub(crate) fn project_path_of_chat(db: &rusqlite::Connection, chat: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    let Some(name) = crate::ai_messages::message_assistant::chat_project(db, chat)? else { return Ok(None) };
    db.query_row("SELECT path FROM projects WHERE name=?1", [name], |r| r.get(0)).optional()
}

/// Whether a repo is one of Nxsys's: the card says so loudly when its project declares no money or rules paths.
pub(crate) fn is_nxsys_repo(repo: &str) -> bool {
    let r = repo.to_ascii_lowercase();
    r.split('/').any(|part| part.starts_with("nxsys"))
}

#[cfg(test)]
static FAKE_PRS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(String, u64), Value>>> = std::sync::LazyLock::new(Default::default);

/// Tests stand in GitHub's answer for one PR.
#[cfg(test)]
pub(crate) fn fake_pr(repo: &str, pr: u64, view: Value) {
    FAKE_PRS.lock().unwrap().insert((repo.to_owned(), pr), view);
}

/// GitHub's view of one PR, through the `gh` this machine is signed in with.
#[cfg(not(test))]
pub(crate) async fn fetch_pr(repo: &str, pr: u64) -> Result<Value, String> {
    let mut cmd = crate::hidden_spawn::tokio_command("gh");
    cmd.args(["pr", "view", &pr.to_string(), "--repo", repo, "--json", "title,state,baseRefName,headRefName,headRefOid,statusCheckRollup,mergeStateStatus,files"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "gh took longer than 30 seconds to answer".to_owned())?
        .map_err(|e| format!("gh could not run: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("gh could not read the PR: {}", err.lines().next().unwrap_or("").chars().take(200).collect::<String>()));
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "gh answered something PPM could not read".to_owned())
}

/// Tests read the PR a test stood in with [`fake_pr`]; no test reaches GitHub.
#[cfg(test)]
pub(crate) async fn fetch_pr(repo: &str, pr: u64) -> Result<Value, String> {
    FAKE_PRS.lock().unwrap().get(&(repo.to_owned(), pr)).cloned().ok_or_else(|| "gh could not read the PR".to_owned())
}

/// Checks what must hold for `paper` to stand for `command` now. Ok with the command to run instead (a merge pinned to
/// the commit PPM checked), or why not. `holders` are the ids of the chat presenting it.
pub(crate) async fn check(s: &Server, paper: &Paper, command: Option<&str>, pin: Pin, holders: &[String]) -> Result<Option<String>, String> {
    match paper.kind.as_str() {
        "message" => {
            let path = paper.target["draft"]["path"].as_str().unwrap_or("").to_owned();
            let read = path.clone();
            let (sha, text) = tokio::task::spawn_blocking(move || read_draft(&read)).await.map_err(|_| "the draft file could not be read".to_owned())??;
            if Some(sha.as_str()) != paper.target["draft"]["sha256"].as_str() {
                return Err("the draft file changed since the user signed it".into());
            }
            // Where PPM can change the command, it sends its own copy of the text it just checked: the draft file may
            // change in the moment between this check and the send; PPM's copy does not.
            if pin == Pin::Command {
                if let Some(command) = command {
                    let powershell = paper.target["shell"] == "powershell";
                    let home = s.home.to_path_buf();
                    let (command, path) = (command.to_owned(), path.clone());
                    let snapshot = tokio::task::spawn_blocking(move || snapshot_command(&home, &command, &path, &text, powershell)).await.map_err(|_| "PPM could not copy the draft".to_owned())??;
                    return Ok(Some(snapshot));
                }
            }
            Ok(None)
        }
        "merge" => {
            let command = command.ok_or("the call names no command")?;
            let repo = paper.target["repo"].as_str().unwrap_or("");
            let pr = paper.target["pr"].as_u64().unwrap_or(0);
            let powershell = paper.target["shell"] == "powershell";
            let signed_commit = target_shell::parse_merge(command, powershell).and_then(|m| m.commit);
            if pin == Pin::None && signed_commit.is_none() {
                return Err("here PPM cannot pin the merge to the commit it checked, so it uses a merge paper only when the signed command names --match-head-commit".into());
            }
            let view = fetch_pr(repo, pr).await?;
            let head = merge_ready(&paper.target, &view)?;
            if let Some(c) = signed_commit.as_deref() {
                if head != c.to_ascii_lowercase() {
                    return Err("the PR's head is not the commit the user signed".into());
                }
            }
            let chat = paper.chat_id.clone();
            let path = api::db(s.clone(), move |db| Ok(project_path_of_chat(db, &chat)?)).await.map_err(|e| e.1)?.unwrap_or_default();
            // The paths declared when the user signed, and any declared since on the base branch or in the folder: the
            // chat's own folder cannot narrow them.
            let locked: Vec<String> = paper.target["declaredPaths"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
            // A paper that needs a blind check anyway does not wait on GitHub for the declaration.
            let globs = if paper.target["blindCheck"] == true { locked } else { all_declared(repo, paper.target["base"].as_str().unwrap_or(""), &path, &locked).await? };
            if needs_blind_check(&paper.target, &view, &globs) {
                let mut excluded = holders.to_vec();
                excluded.extend([paper.chat_id.clone(), paper.proposed_by.clone()]);
                let (repo, head2) = (repo.to_owned(), head.clone());
                api::db(s.clone(), move |db| Ok(blind::passes(db, &repo, pr, &head2, &excluded)?)).await.map_err(|e| e.1)??;
            }
            Ok(match (pin, signed_commit) {
                (Pin::Command, None) => {
                    let pinned = format!("{command} --match-head-commit {head}");
                    // The pinned command must still be one plain merge of the same PR, pinned to that commit.
                    let again = target_shell::parse_merge(&pinned, powershell);
                    if again.as_ref().map(|m| (m.repo.as_str(), m.pr, m.commit.as_deref())) != Some((repo, pr, Some(head.as_str()))) {
                        return Err("PPM could not pin the merge to the commit it checked".into());
                    }
                    Some(pinned)
                }
                _ => None,
            })
        }
        _ => Ok(None),
    }
}

/// The command with its draft file replaced by PPM's own copy of `text` (in `<home>/paper-drafts`), checked to send
/// exactly that copy. Copies older than a day are removed as a new one is written.
fn snapshot_command(home: &std::path::Path, command: &str, path: &str, text: &str, powershell: bool) -> Result<String, String> {
    let dir = home.join("paper-drafts");
    std::fs::create_dir_all(&dir).map_err(|_| "PPM could not copy the draft".to_owned())?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let day = std::time::Duration::from_secs(24 * 3600);
        for e in entries.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > day);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let file = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&file, text).map_err(|_| "PPM could not copy the draft".to_owned())?;
    let copy = file.to_string_lossy().replace('\\', "/");
    if copy.contains('\'') {
        return Err("PPM could not copy the draft to a path a command can name".into());
    }
    let quoted = format!("'{copy}'");
    let replaced = [format!("'{path}'"), format!("\"{path}\""), path.to_owned()].iter().find(|w| command.contains(w.as_str())).map(|w| command.replacen(w.as_str(), &quoted, 1));
    let sends = |c: &str| target_shell::message_draft(c, powershell).ok();
    match replaced {
        Some(c) if sends(&c).as_deref() == Some(copy.as_str()) => Ok(c),
        _ => Err("PPM could not point the command at its copy of the draft".into()),
    }
}

#[cfg(test)]
#[path = "conditions_tests.rs"]
mod tests;
