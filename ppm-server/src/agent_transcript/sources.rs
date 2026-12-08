//! Given an owned session and a requested card or teammate, the exact transcript files the server may
//! read (`agent-transcript-sources.ts`, `agent-transcript-index-cache.ts`). Every path is
//! realpath-contained; nothing a client sent is ever a path.
use super::{
    now_ms,
    ownership::{claude_projects_root, claude_slug, find_codex_file, pin_claude_session_dir, realpath_contained, session_id_ok, Owned},
    tail::{mtime_ms, FileRef},
    Provider,
};
use crate::basic::subagent_merge::{group_subagents_by_card_ordered, list_subagent_transcripts, SubagentTranscriptEntry};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Source {
    Card { card_id: String },
    Member { team: String, member: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SourceError {
    InvalidCardId,
    CardNotFound,
    InvalidTeamName,
    InvalidMemberName,
    MemberNotFound,
    NotDescendant,
}

impl SourceError {
    /// TS `mapSourceErrorCode`.
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::InvalidCardId | Self::InvalidTeamName | Self::InvalidMemberName => "bad_request",
            Self::CardNotFound | Self::MemberNotFound => "not_found",
            Self::NotDescendant => "forbidden",
        }
    }
}

type Resolved = Result<Vec<FileRef>, SourceError>;

const CACHE_TTL_MS: f64 = 2000.0;
const MAX_CACHE_ENTRIES: usize = 500;
const INDEX_REFRESH_MS: f64 = 2000.0;
const MAX_INDEX_ENTRIES: usize = 200;
/// How far up a chain of spawned threads a card is chased.
const MAX_CHAIN_DEPTH: usize = 8;

/// `CODEX_CARD_ID_RE` (`^subagent-([0-9a-f-]{36})$`): the thread id a Codex or Antigravity card names.
pub(super) fn card_thread(card_id: &str) -> Option<&str> {
    card_id.strip_prefix("subagent-").filter(|t| t.len() == 36 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-')))
}

/// `CODEX_THREAD_ID_RE` (`^[0-9a-f-]{36}$`, any case): a descendant's key in a cursor.
pub(super) fn is_thread_key(key: &str) -> bool {
    key.len() == 36 && key.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// TS `isCodexDescendant`: `session_meta.parent_thread_id` walked from `thread_id` up to the session, one header a hop.
fn is_codex_descendant(owned: &Owned, dirs: &[PathBuf], thread_id: &str) -> bool {
    let mut cur = thread_id.to_owned();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..MAX_CHAIN_DEPTH {
        if !seen.insert(cur.clone()) {
            return false;
        }
        let Some(file) = find_codex_file(dirs, &cur, &owned.project_path, &owned.home) else { return false };
        let Some(parent) = crate::chat::codex_history::parent_thread_id(&file) else { return false };
        if parent == owned.session_id {
            return true;
        }
        cur = parent;
    }
    false
}

/// TS `resolveCodexDescendantFile`: a thread's rollout, only once the fail-closed chain walk accepts it. Threads found live
/// (a tail's links) and those named in a cursor go through this same check.
pub(super) fn codex_descendant_file(owned: &Owned, thread_id: &str) -> Option<FileRef> {
    let dirs = &owned.codex.as_ref()?.dirs;
    let path = find_codex_file(dirs, thread_id, &owned.project_path, &owned.home)?;
    if !is_codex_descendant(owned, dirs, thread_id) {
        return None;
    }
    Some(FileRef { key: thread_id.to_owned(), path, provider: Provider::Codex })
}

fn codex_card(owned: &Owned, card_id: &str) -> Resolved {
    let Some(thread) = card_thread(card_id) else { return Err(SourceError::InvalidCardId) };
    if let Some(r) = codex_descendant_file(owned, thread) {
        return Ok(vec![r]);
    }
    let dirs = owned.codex.as_ref().map(|c| c.dirs.as_slice()).unwrap_or_default();
    Err(match find_codex_file(dirs, thread, &owned.project_path, &owned.home) {
        Some(_) => SourceError::NotDescendant,
        None => SourceError::CardNotFound,
    })
}

/// TS `isAntigravityDescendant`: breadth first from the root conversation through the subagent ids each transcript names,
/// 8 levels at most, ids compared without case.
fn is_agy_descendant(brain_dirs: &[PathBuf], target: &str, root_transcript: &Path, root_id: &str) -> bool {
    let target = target.to_lowercase();
    if target == root_id.to_lowercase() {
        return false;
    }
    let mut visited = std::collections::HashSet::from([root_id.to_lowercase()]);
    let mut frontier = vec![(root_id.to_owned(), root_transcript.to_path_buf())];
    for _ in 0..MAX_CHAIN_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for (id, transcript) in &frontier {
            for child in crate::antigravity::history::subagent_ids(transcript, id) {
                let lower = child.to_lowercase();
                if lower == target {
                    return true;
                }
                if !visited.insert(lower) {
                    continue;
                }
                if let Some(loc) = crate::antigravity::history::find_transcript_path(&child, brain_dirs) {
                    next.push((child, loc.transcript_path));
                }
            }
        }
        frontier = next;
    }
    false
}

/// TS `resolveAntigravityDescendantFile`: a subagent conversation's transcript, once the chain from the root names it.
pub(super) fn agy_descendant_file(owned: &Owned, sub_id: &str) -> Option<FileRef> {
    let agy = owned.antigravity.as_ref()?;
    let loc = crate::antigravity::history::find_transcript_path(sub_id, &agy.brain_dirs)?;
    if !is_agy_descendant(&agy.brain_dirs, sub_id, &agy.transcript_path, &owned.session_id) {
        return None;
    }
    let path = realpath_contained(&loc.transcript_path, &loc.brain_dir)?;
    Some(FileRef { key: sub_id.to_owned(), path, provider: Provider::Antigravity })
}

/// A spawned thread or conversation a live read or a cursor named, for the session's own provider.
pub(super) fn descendant_file(owned: &Owned, id: &str) -> Option<FileRef> {
    match owned.provider {
        Provider::Antigravity => agy_descendant_file(owned, id),
        _ => codex_descendant_file(owned, id),
    }
}

fn agy_card(owned: &Owned, card_id: &str) -> Resolved {
    let Some(sub_id) = card_thread(card_id) else { return Err(SourceError::InvalidCardId) };
    if let Some(r) = agy_descendant_file(owned, sub_id) {
        return Ok(vec![r]);
    }
    let dirs = owned.antigravity.as_ref().map(|a| a.brain_dirs.as_slice()).unwrap_or_default();
    Err(match crate::antigravity::history::find_transcript_path(sub_id, dirs) {
        Some(_) => SourceError::NotDescendant,
        None => SourceError::CardNotFound,
    })
}

fn short_name_ok(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// One subagents folder's card groups and newest-per-name index, with each transcript's `mtimeMs`.
#[derive(Clone)]
pub(super) struct Index {
    pub groups: Vec<(String, Vec<(SubagentTranscriptEntry, f64)>)>,
    pub by_member: Vec<(String, (SubagentTranscriptEntry, f64))>,
}

fn with_mtime(e: SubagentTranscriptEntry) -> (SubagentTranscriptEntry, f64) {
    let m = mtime_ms(&e.transcript_path).unwrap_or(e.modified_at_ms as f64);
    (e, m)
}

/// TS `indexTranscriptsByMember`: the newest transcript per teammate name, in first-listed order.
fn by_member(dir: &Path) -> Vec<(String, (SubagentTranscriptEntry, f64))> {
    let mut out: Vec<(String, (SubagentTranscriptEntry, f64))> = Vec::new();
    for e in list_subagent_transcripts(dir) {
        let Some(name) = e.name.clone() else { continue };
        let e = with_mtime(e);
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) if e.1 > existing.1 => *existing = e,
            Some(_) => {}
            None => out.push((name, e)),
        }
    }
    out
}

struct IndexEntry {
    index: Index,
    refreshed_at: f64,
    dir_mtime: Option<f64>,
}

/// TS `getCachedSubagentGroups` / `getCachedTranscriptsByMember`: rebuilt when the folder's mtime moves or
/// after 2 s, at most 200 folders kept.
pub(super) fn cached_index(dir: &Path) -> Index {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, IndexEntry>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    let dir_mtime = mtime_ms(dir);
    if let Some(hit) = cache.get(dir) {
        let moved = dir_mtime.is_some() && dir_mtime != hit.dir_mtime;
        if !moved && now - hit.refreshed_at < INDEX_REFRESH_MS {
            return hit.index.clone();
        }
    }
    if cache.len() >= MAX_INDEX_ENTRIES {
        let oldest = cache.iter().min_by(|a, b| a.1.refreshed_at.total_cmp(&b.1.refreshed_at)).map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            cache.remove(&k);
        }
    }
    let index = Index {
        groups: group_subagents_by_card_ordered(dir)
            .into_iter()
            .map(|(k, list)| (k, list.into_iter().map(with_mtime).collect()))
            .collect(),
        by_member: by_member(dir),
    };
    cache.insert(dir.to_owned(), IndexEntry { index: index.clone(), refreshed_at: now, dir_mtime });
    index
}

fn claude_card(owned: &Owned, card_id: &str) -> Resolved {
    if !short_name_ok(card_id, 128) {
        return Err(SourceError::InvalidCardId);
    }
    let Some(session_dir) = owned.claude_session_dir.as_ref() else {
        return Err(SourceError::CardNotFound);
    };
    let index = cached_index(&session_dir.join("subagents"));
    let Some((_, group)) = index.groups.iter().find(|(k, _)| k == card_id) else {
        return Err(SourceError::CardNotFound);
    };
    let root = claude_projects_root();
    Ok(group
        .iter()
        .filter_map(|(e, _)| {
            let path = realpath_contained(&e.transcript_path, &root)?;
            Some(FileRef { key: e.agent_id.clone(), path, provider: Provider::Claude })
        })
        .collect())
}

/// TS `resolveMember`: the team is itself a Claude session, pinned to this project the same way.
fn member(owned: &Owned, team: &str, member: &str) -> Resolved {
    if !session_id_ok(team) {
        return Err(SourceError::InvalidTeamName);
    }
    if !short_name_ok(member, 64) {
        return Err(SourceError::InvalidMemberName);
    }
    // A team is a session of its own; the recorded worktree is the owning session's, which is the team's in the usual case.
    let worktree = owned.worktree.as_ref().filter(|_| team == owned.session_id);
    let Some(pinned) = pin_claude_session_dir(team, &owned.project_path, worktree) else {
        return Err(SourceError::MemberNotFound);
    };
    // `resolveSessionDir`: the pinned JSONL sits at the project's own slug, else in the worktree's.
    let root = claude_projects_root();
    let at_project = root.join(claude_slug(&owned.project_path)).join(team);
    let session_dir = if at_project.with_extension("jsonl").exists() { at_project } else { pinned };
    let dir = session_dir.join("subagents");
    let Some((_, (entry, _))) = by_member(&dir).into_iter().find(|(n, _)| n == member) else {
        return Err(SourceError::MemberNotFound);
    };
    let path = realpath_contained(&entry.transcript_path, &root).ok_or(SourceError::MemberNotFound)?;
    Ok(vec![FileRef { key: member.to_owned(), path, provider: Provider::Claude }])
}

fn compute(owned: &Owned, source: &Source) -> Resolved {
    match source {
        Source::Member { team, member: name } => member(owned, team, name),
        Source::Card { card_id } => match owned.provider {
            Provider::Claude => claude_card(owned, card_id),
            Provider::Codex => codex_card(owned, card_id),
            Provider::Antigravity => agy_card(owned, card_id),
        },
    }
}

/// TS `resolveSources`: hits and misses alike cached 2 s per (session, card or member), at most 500.
pub(super) fn resolve(owned: &Owned, source: &Source) -> Resolved {
    static CACHE: OnceLock<Mutex<(HashMap<String, (f64, u64, Resolved)>, u64)>> = OnceLock::new();
    let key = match source {
        Source::Card { card_id } => format!("{}\0card\0{card_id}", owned.session_id),
        Source::Member { team, member } => format!("{}\0member\0{team}\0{member}", owned.session_id),
    };
    let now = now_ms();
    {
        let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let (cache, _) = &mut *guard;
        if let Some((expires, _, hit)) = cache.get(&key) {
            if *expires > now {
                return hit.clone();
            }
        }
        if cache.len() >= MAX_CACHE_ENTRIES {
            cache.retain(|_, (expires, _, _)| *expires > now);
            while cache.len() >= MAX_CACHE_ENTRIES {
                let Some(oldest) = cache.iter().min_by_key(|(_, (_, seq, _))| *seq).map(|(k, _)| k.clone()) else {
                    break;
                };
                cache.remove(&oldest);
            }
        }
    }
    let result = compute(owned, source);
    let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let (cache, seq) = &mut *guard;
    *seq += 1;
    cache.insert(key, (now + CACHE_TTL_MS, *seq, result.clone()));
    result
}
