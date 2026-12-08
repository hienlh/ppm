//! Prove a session belongs to the project asked for before any transcript file is named
//! (`session-ownership.ts`). Everything a window reads is derived from this, never from a path the
//! client sent.
use super::Provider;
use crate::chat::session_worktree::{is_within, norm, worktrees_root, Recorded};
use std::path::{Path, PathBuf};

pub(super) struct Owned {
    pub provider: Provider,
    pub session_id: String,
    pub project_path: String,
    /// Claude: `<claude root>/<slug>/<sessionId>`, beside the session's JSONL.
    pub claude_session_dir: Option<PathBuf>,
    /// Codex: the root rollout and every sessions folder it was searched in.
    pub codex: Option<CodexOwned>,
    /// Antigravity: the root conversation's transcript and the brain folders searched.
    pub antigravity: Option<AgyOwned>,
    /// PPM's folder, for the managed accounts' sessions folders.
    pub home: PathBuf,
    /// The worktree PPM recorded for the session, which the Claude pin falls back to.
    pub worktree: Option<Recorded>,
}

pub(super) struct CodexOwned {
    pub path: PathBuf,
    pub dirs: Vec<PathBuf>,
}

pub(super) struct AgyOwned {
    pub transcript_path: PathBuf,
    pub brain_dirs: Vec<PathBuf>,
}

/// What ownership needs from the server, looked up before any file is touched.
pub(crate) struct Ctx {
    /// `codexSessionsDirs(sessionId)`.
    pub codex_dirs: Vec<PathBuf>,
    pub home: PathBuf,
    /// `getSessionProjectPath`: the project PPM recorded for the session, the Antigravity check's second source.
    pub recorded_project_path: Option<String>,
    /// `getSessionWorktree`: the worktree the session's CLI reported, for the project it was recorded for.
    pub worktree: Option<Recorded>,
}

/// TS `isCodexRolloutPath`.
pub(super) fn is_codex_rollout(path: &Path, home: &Path) -> bool {
    crate::chat::codex_history::within_codex_sessions(&path.to_string_lossy(), false, home)
}

/// `findCodexFile`: the first rollout of `thread_id` run in the project, searched folder by folder.
pub(super) fn find_codex_file(dirs: &[PathBuf], thread_id: &str, project_path: &str, home: &Path) -> Option<PathBuf> {
    dirs.iter()
        .filter_map(|d| crate::chat::codex_history::find_rollout(d, thread_id, project_path))
        .find(|f| is_codex_rollout(f, home))
}

pub(super) enum OwnershipError {
    InvalidSessionId,
    SessionNotFound,
}

impl OwnershipError {
    /// TS `mapOwnershipErrorCode`.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::InvalidSessionId => "bad_request",
            Self::SessionNotFound => "not_found",
        }
    }
}

/// `SESSION_ID_RE` (`src/shared/session-turn-ids.ts`).
pub(super) fn session_id_ok(id: &str) -> bool {
    crate::assistant::project_scope::valid_session_id(id)
}

/// Claude Code's projects folder: `$CLAUDE_CONFIG_DIR`, else `~/.claude`, then `projects`. Read per call.
pub(super) fn claude_projects_root() -> PathBuf {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"));
    base.join("projects")
}

/// `resolveSessionDir`'s slug: every `/ \ : .` becomes `-`.
pub(super) fn claude_slug(project_path: &str) -> String {
    project_path.replace(['/', '\\', ':', '.'], "-")
}

/// Realpath `path` and confirm it stays under `root`'s realpath.
pub(super) fn realpath_contained(path: &Path, root: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    let real_root = std::fs::canonicalize(root).ok()?;
    real.starts_with(&real_root).then_some(real)
}

/// TS `pinClaudeSessionDir`: the session's JSONL must sit directly under `<root>/<slug(project)>/`, or, for a chat
/// running in one of the project's worktrees, under the worktree's slug — only when PPM recorded that worktree for this
/// project. The reference's other fallback is not here (docs/gaps.md G18): the database's recorded project path, which
/// only differs from the asked one by case or drive letter on Windows.
pub(super) fn pin_claude_session_dir(session_id: &str, project_path: &str, worktree: Option<&Recorded>) -> Option<PathBuf> {
    pin_in(&claude_projects_root(), session_id, project_path, worktree)
}

fn pin_in(root: &Path, session_id: &str, project_path: &str, worktree: Option<&Recorded>) -> Option<PathBuf> {
    let mut jsonl = root.join(claude_slug(project_path)).join(format!("{session_id}.jsonl"));
    if !jsonl.exists() {
        let project = Path::new(project_path);
        let in_worktree = worktree
            .filter(|w| {
                norm(Path::new(&w.project_path)) == norm(project)
                    && is_within(Path::new(&w.path), &worktrees_root(project_path))
            })
            .map(|w| root.join(claude_slug(&w.path)).join(format!("{session_id}.jsonl")))
            .filter(|f| f.exists());
        jsonl = in_worktree?;
    }
    let real = realpath_contained(&jsonl, root)?;
    // The id is regex-checked (no separators, no ".."), so this cannot leave the slug folder.
    Some(real.parent()?.join(session_id))
}

pub(super) fn assert_session_in_project(
    provider: Provider,
    session_id: &str,
    project_path: &str,
    ctx: &Ctx,
) -> Result<Owned, OwnershipError> {
    if !session_id_ok(session_id) {
        return Err(OwnershipError::InvalidSessionId);
    }
    let mut owned = Owned {
        provider,
        session_id: session_id.to_owned(),
        project_path: project_path.to_owned(),
        claude_session_dir: None,
        codex: None,
        antigravity: None,
        home: ctx.home.clone(),
        worktree: ctx.worktree.clone(),
    };
    match provider {
        Provider::Claude => {
            owned.claude_session_dir = Some(pin_claude_session_dir(session_id, project_path, ctx.worktree.as_ref()).ok_or(OwnershipError::SessionNotFound)?);
        }
        // The root rollout must have run in this project (`findRolloutByThreadId` is fail-closed on its cwd).
        Provider::Codex => {
            let path = find_codex_file(&ctx.codex_dirs, session_id, project_path, &ctx.home).ok_or(OwnershipError::SessionNotFound)?;
            owned.codex = Some(CodexOwned { path, dirs: ctx.codex_dirs.clone() });
        }
        Provider::Antigravity => {
            // `resolveAntigravityPaths().brainDirs`: the default homes and PPM's own agy accounts.
            let brain_dirs = crate::antigravity::connection::resolve_paths(None, Some(&ctx.home)).brain_dirs;
            let loc = crate::antigravity::history::find_transcript_path(session_id, &brain_dirs).ok_or(OwnershipError::SessionNotFound)?;
            let real = realpath_contained(&loc.transcript_path, &loc.brain_dir).ok_or(OwnershipError::SessionNotFound)?;
            if !crate::antigravity::history::is_session_in_project(session_id, &real, project_path, ctx.recorded_project_path.as_deref()) {
                return Err(OwnershipError::SessionNotFound);
            }
            owned.antigravity = Some(AgyOwned { transcript_path: real, brain_dirs });
        }
    }
    Ok(owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "/workspace/project-a";
    const ID: &str = "aaaaaaaa-1111-2222-3333-444444444444";

    fn transcript(root: &Path, cwd: &str) {
        let dir = root.join(claude_slug(cwd));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{ID}.jsonl")), "{}\n").unwrap();
    }

    fn recorded(path: &str, project: &str) -> Recorded {
        Recorded { path: path.into(), project_path: project.into() }
    }

    #[test]
    fn a_worktree_chats_transcript_is_found_only_once_ppm_recorded_that_worktree_for_this_project() {
        let root = tempfile::tempdir().unwrap();
        let wt = "/workspace/project-a/.claude/worktrees/chat-1";
        transcript(root.path(), wt);
        assert_eq!(pin_in(root.path(), ID, PROJECT, None), None);
        let pinned = pin_in(root.path(), ID, PROJECT, Some(&recorded(wt, PROJECT))).unwrap();
        assert_eq!(pinned, std::fs::canonicalize(root.path()).unwrap().join(claude_slug(wt)).join(ID));
        // Another project asking for the same session is still refused.
        assert_eq!(pin_in(root.path(), ID, "/workspace/project-b", Some(&recorded(wt, PROJECT))), None);
        // A record whose worktree is not under this project's `.claude/worktrees` proves nothing.
        let elsewhere = "/workspace/project-a/src";
        transcript(root.path(), elsewhere);
        assert_eq!(pin_in(root.path(), ID, PROJECT, Some(&recorded(elsewhere, PROJECT))), None);
    }

    #[test]
    fn the_projects_own_folder_still_wins() {
        let root = tempfile::tempdir().unwrap();
        transcript(root.path(), PROJECT);
        let pinned = pin_in(root.path(), ID, PROJECT, None).unwrap();
        assert_eq!(pinned, std::fs::canonicalize(root.path()).unwrap().join(claude_slug(PROJECT)).join(ID));
    }
}
