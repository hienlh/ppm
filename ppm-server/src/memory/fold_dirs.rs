//! Windows only: 0.28.0-beta.1 named a project's memory folder after the path as typed, TypeScript PPM (and this PPM) after the
//! lower-cased one. At start each beta.1 folder joins the right one. No file is ever written over, and only a file whose exact
//! bytes are in the right folder is removed, so a run cut short at any point is finished by the next start.
//!
//! A copy imported from Claude or Codex that differs from the one already there stays in the beta.1 folder: the next sync writes
//! it afresh from its source. The index still scans that folder, under a key no search asks for.
use super::{
    bounded::{open_regular, read_bounded, LIMIT},
    status::key_for,
    store,
};
use crate::storage::platform_win::is_symlink_or_reparse;
use serde_json::Value;
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

#[derive(Default, Debug, PartialEq)]
pub(crate) struct Report {
    /// Files (or whole folders) now in the right folder.
    pub moved: usize,
    /// Memories that got a new id, because another one had theirs.
    pub renamed: Vec<(String, String)>,
    /// What could not be moved now; the next start tries again.
    pub failed: Vec<String>,
}

/// Runs before the server answers and before the memory host opens the folders.
pub(crate) fn at_start(home: &Path) {
    let report = join(&home.join("memory"), cfg!(windows));
    if report.moved > 0 {
        log_info!("memory", "Project memories from an older PPM moved to the project's own folder: {}", report.moved);
    }
    for (old, new) in &report.renamed {
        log_warn!("memory", "Two memories had the id {old}; the newer PPM's is now {new}");
    }
    for failure in &report.failed {
        log_warn!("memory", "Project memories from an older PPM not moved now, tried again at the next start: {failure}");
    }
}

pub(crate) fn join(root: &Path, windows: bool) -> Report {
    let mut report = Report::default();
    if !windows {
        return report;
    }
    let projects = root.join("projects");
    let entries = match fs::read_dir(&projects) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return report,
        Err(e) => {
            report.failed.push(format!("{}: {e}", projects.display()));
            return report;
        }
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        if let Some(right) = misnamed(&dir) {
            if let Err(e) = join_dir(&dir, &projects.join(right), &mut report) {
                report.failed.push(format!("{}: {e}", dir.display()));
            }
        }
    }
    report
}

/// The name `dir` should have, when it is a beta.1 folder: its `project.json` names a path, and it is named after that path as typed.
fn misnamed(dir: &Path) -> Option<String> {
    if !real_dir(dir).ok()? {
        return None;
    }
    let marker: Value = serde_json::from_str(&read(&dir.join("project.json")).ok()??).ok()?;
    let path = marker["path"].as_str()?;
    let right = key_for(path, true);
    let name = dir.file_name()?.to_str()?;
    (name != right && name == key_for(path, false)).then_some(right)
}

/// `false` when nothing is there; an error for a link, a junction or a file.
fn real_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !is_symlink_or_reparse(&m) => Ok(true),
        Ok(_) => Err(io::Error::other("not a plain folder")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The text of a regular file up to the memory limit. A link, a folder or a bigger file reads as `None`: it is left where it is.
fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !is_symlink_or_reparse(&m) && m.len() <= LIMIT => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    open_regular(path)?.map(|(file, meta)| read_bounded(file, &meta)).transpose()
}

fn join_dir(from: &Path, to: &Path, report: &mut Report) -> io::Result<()> {
    // Asked for each folder in turn: two beta.1 folders of one project (`D:\App`, `d:\app`) share a right one.
    if !real_dir(to)? {
        fs::rename(from, to)?;
        report.moved += 1;
        return Ok(());
    }
    let mut names = fs::read_dir(from)?.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    for path in names.iter().filter(|p| p.extension().is_some_and(|x| x == "md")) {
        if let Err(e) = join_file(path, to, report) {
            report.failed.push(format!("{}: {e}", path.display()));
        }
    }
    // The folder goes once nothing but its marker is left in it.
    let left = fs::read_dir(from)?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
    if left.iter().all(|n| n == "project.json") {
        for name in left {
            fs::remove_file(from.join(name))?;
        }
        fs::remove_dir(from)?;
    }
    Ok(())
}

fn join_file(path: &Path, to: &Path, report: &mut Report) -> io::Result<()> {
    let (Some(text), Some(id)) = (read(path)?, path.file_stem().and_then(|s| s.to_str())) else { return Ok(()) };
    if !publish(&text, &to.join(format!("{id}.md")))? && !holds(&to.join(format!("{id}.md")), &text)? {
        if store::parse(&text, id, "project").source != "ppm" {
            return Ok(());
        }
        // A run cut short may have saved it under its new id already.
        let saved = fs::read_dir(to)?.flatten().any(|e| holds(&e.path(), &text).unwrap_or(false));
        if !saved {
            let new = store::new_id(to);
            if !publish(&text, &to.join(format!("{new}.md")))? {
                return Err(ErrorKind::AlreadyExists.into());
            }
            report.renamed.push((id.to_owned(), new));
        }
    }
    fs::remove_file(path)?;
    report.moved += 1;
    Ok(())
}

/// Whether the file holds exactly this text. The size is asked first.
fn holds(path: &Path, text: &str) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.len() == text.len() as u64 => Ok(read(path)?.as_deref() == Some(text)),
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Puts a whole file at `path` in one step; `false` when something is there already.
fn publish(text: &str, path: &Path) -> io::Result<bool> {
    // Asked first only to spare a copy; `persist_noclobber` is what refuses.
    if fs::symlink_metadata(path).is_ok() {
        return Ok(false);
    }
    let mut tmp = tempfile::Builder::new().prefix(".").suffix(".tmp").tempfile_in(path.parent().unwrap_or(path))?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

#[cfg(test)]
mod tests;
