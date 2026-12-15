//! A lesson kept in a project skill (ppm/154 phase D, after Hermes Agent): a lesson about how to do a kind of work is
//! read only when that kind of work comes up, so it belongs in the skill for it rather than in rules every chat reads.
//!
//! - Only a **project** skill (a `skills/<name>/SKILL.md` under the project folder's `.ppm`, `.claw`, `.codex`,
//!   `.claude` or `.agents`, up to the repository root), never a user, plugin or bundled one, and never through a link
//!   leading out of the project.
//! - Only a skill the turn **loaded** (the Skill tool, or a read of its SKILL.md): the turn was that kind of work. A
//!   skill named by no tool call of the turn is never offered, so an unrelated chat cannot patch it.
//! - A fix (`replace`) swaps one exact sentence of SKILL.md, found exactly once when the reviewer read it and again
//!   when it is saved (read before write). An addition is a line in `references/ppm-lessons.md`, which SKILL.md is
//!   pointed at once. Nothing under `scripts/` is ever written.

use std::path::{Path, PathBuf};

use super::reflect::{SkillView, MAX_SKILL_CHARS};

/// Where an added lesson goes, relative to the skill's folder.
pub(crate) const LESSONS_FILE: &str = "references/ppm-lessons.md";
/// The line SKILL.md gets so a chat loading the skill reads the lessons.
pub(crate) const POINTER: &str =
    "\n\n## Lessons PPM learned\n\nBefore you start, read [references/ppm-lessons.md](references/ppm-lessons.md): lessons PPM learned while doing this kind of work, each approved by a person.\n";
const LESSONS_HEADER: &str = "# Lessons PPM learned\n\nLessons PPM learned while doing this kind of work. Each was approved by a person (or saved by PPM's auto-save, which you can undo in Learning).\n\n";
/// A SKILL.md larger than this is not read or written.
const MAX_FILE_BYTES: u64 = 256 * 1024;
const ROOTS: [&str; 5] = [".ppm", ".claw", ".codex", ".claude", ".agents"];

/// The project skills `refs` name (skill names from the Skill tool, or paths of a SKILL.md read), as the reviewer is
/// shown them, with each one's SKILL.md path. A name that is no project skill is left out.
pub(crate) fn loaded(project: &Path, refs: &[String]) -> Vec<(SkillView, PathBuf)> {
    let mut out: Vec<(SkillView, PathBuf)> = Vec::new();
    for r in refs {
        let path = if r.ends_with("SKILL.md") { Some(PathBuf::from(r)).filter(|p| inside(project, p)) } else { find(project, r) };
        let Some(path) = path else { continue };
        if out.iter().any(|(_, p)| *p == path) {
            continue;
        }
        let Some(text) = read(project, &path) else { continue };
        let name = path.parent().and_then(Path::file_name).and_then(|n| n.to_str()).unwrap_or("").to_owned();
        let description = description(&text);
        let shown: String = text.chars().take(MAX_SKILL_CHARS).collect();
        out.push((SkillView { name, description, text: shown }, path));
    }
    out
}

/// `skills/<name>/SKILL.md` in the project's own skill folders, nearest first. A plugin's `ns:name` is none.
fn find(project: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains([':', '/', '\\']) || name.starts_with('.') {
        return None;
    }
    for dir in project.ancestors().take_while(|p| p.parent().is_some()) {
        for root in ROOTS {
            let path = dir.join(root).join("skills").join(name).join("SKILL.md");
            if path.is_file() && inside(project_root(project), &path) {
                return Some(path);
            }
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

/// The folder a project skill may live under: the repository root when the project is inside one, else the project.
fn project_root(project: &Path) -> &Path {
    project.ancestors().take_while(|p| p.parent().is_some()).find(|p| p.join(".git").exists()).unwrap_or(project)
}

/// Whether `path` really is under the project's root, links resolved, and is a skill's SKILL.md.
pub(crate) fn inside(project: &Path, path: &Path) -> bool {
    let (Ok(root), Ok(real)) = (std::fs::canonicalize(project_root(project)), std::fs::canonicalize(path)) else { return false };
    real.starts_with(&root)
        && real.file_name().is_some_and(|n| n == "SKILL.md")
        && real.parent().and_then(Path::parent).and_then(Path::file_name).is_some_and(|n| n == "skills")
}

/// SKILL.md's text, when it is a project skill's and not too large.
pub(crate) fn read(project: &Path, path: &Path) -> Option<String> {
    if !inside(project, path) || std::fs::metadata(path).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The frontmatter's `description`, else empty.
fn description(text: &str) -> String {
    let Some(rest) = text.strip_prefix("---") else { return String::new() };
    let front = rest.split("\n---").next().unwrap_or("");
    front
        .lines()
        .find_map(|l| l.trim().strip_prefix("description:"))
        .map(|d| d.trim().trim_matches(['"', '\'']).chars().take(300).collect())
        .unwrap_or_default()
}

/// How many times `needle` stands in `hay` (non-overlapping).
pub(crate) fn count(hay: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    hay.matches(needle).count()
}

/// One file written whole, so a chat reading the skill sees the old text or the new, never half.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(".ppm-learn-{}", uuid::Uuid::new_v4().simple()));
    let done = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// What saving a lesson to a skill changes: each file's text before (None: it did not exist) and after.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Edit {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

/// The edits a fix makes: `old` replaced by `new` in SKILL.md, refused unless `old` is there exactly once now.
pub(crate) fn plan_fix(project: &Path, skill_md: &Path, old: &str, new: &str) -> Result<Vec<Edit>, String> {
    let text = read(project, skill_md).ok_or("This skill is no longer in the project")?;
    if count(&text, old) != 1 {
        return Err("The skill changed since this lesson was proposed: the sentence it replaces is not there exactly once.".into());
    }
    Ok(vec![Edit { path: skill_md.to_owned(), before: Some(text.clone()), after: text.replacen(old, new, 1) }])
}

/// The edits an addition makes: the line appended to `references/ppm-lessons.md`, and SKILL.md pointed at that file
/// when it is not yet.
pub(crate) fn plan_add(project: &Path, skill_md: &Path, line: &str) -> Result<Vec<Edit>, String> {
    let text = read(project, skill_md).ok_or("This skill is no longer in the project")?;
    let lessons = lessons_path(skill_md);
    let before = std::fs::read_to_string(&lessons).ok();
    let entry = format!("- {}\n", line.trim());
    let current = before.clone().unwrap_or_else(|| LESSONS_HEADER.to_owned());
    if current.lines().any(|l| l.trim() == entry.trim()) {
        return Err("This skill already has this lesson.".into());
    }
    let after = if current.ends_with('\n') { format!("{current}{entry}") } else { format!("{current}\n{entry}") };
    let mut edits = vec![Edit { path: lessons, before, after }];
    if !points_at_lessons(&text) {
        edits.push(Edit { path: skill_md.to_owned(), before: Some(text.clone()), after: format!("{}{POINTER}", text.trim_end()) });
    }
    Ok(edits)
}

pub(crate) fn lessons_path(skill_md: &Path) -> PathBuf {
    skill_md.parent().unwrap_or(Path::new(".")).join(LESSONS_FILE)
}

/// Whether SKILL.md already sends a chat to the lessons file.
pub(crate) fn points_at_lessons(skill_md_text: &str) -> bool {
    skill_md_text.contains(LESSONS_FILE)
}

/// Applies edits whose files still hold their `before` text; refuses all of them otherwise (read before write).
pub(crate) fn apply(edits: &[Edit]) -> Result<(), String> {
    for e in edits {
        let now = std::fs::read_to_string(&e.path).ok();
        if now != e.before {
            return Err(format!("{} changed meanwhile; nothing was written.", e.path.display()));
        }
    }
    for e in edits {
        if let Some(dir) = e.path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
        }
        write(&e.path, &e.after).map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Takes an added lesson out of the lessons file again (Remove): the last copy of its line.
pub(crate) fn remove_added(skill_md: &Path, line: &str) -> Result<Option<Edit>, String> {
    let path = lessons_path(skill_md);
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
    let entry = format!("- {}", line.trim());
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().rposition(|l| l.trim() == entry) else { return Ok(None) };
    let after: String = lines.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, l)| format!("{l}\n")).collect();
    let edit = Edit { path, before: Some(text), after };
    apply(std::slice::from_ref(&edit))?;
    Ok(Some(edit))
}

/// Puts a fixed sentence back (Remove of a fix): refused when the new sentence is not there exactly once.
pub(crate) fn revert_fix(project: &Path, skill_md: &Path, old: &str, new: &str) -> Result<Edit, String> {
    let text = read(project, skill_md).ok_or("This skill is no longer in the project")?;
    if count(&text, new) != 1 {
        return Err("The skill changed since the fix was saved. Edit it by hand.".into());
    }
    let edit = Edit { path: skill_md.to_owned(), before: Some(text.clone()), after: text.replacen(new, old, 1) };
    apply(std::slice::from_ref(&edit))?;
    Ok(edit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("alpha");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let dir = project.join(".claude/skills/deploy");
        std::fs::create_dir_all(&dir).unwrap();
        let md = dir.join("SKILL.md");
        std::fs::write(&md, "---\nname: deploy\ndescription: \"Ship the app\"\n---\n# Deploy\nRun make ship.\n").unwrap();
        (tmp, project, md)
    }

    #[test]
    fn only_project_skills_the_turn_loaded_are_offered() {
        let (tmp, project, md) = project();
        let found = loaded(&project, &["deploy".into(), "plugin:deploy".into(), "nope".into(), md.to_string_lossy().into()]);
        assert_eq!(found.len(), 1, "the name and the path are the same skill");
        assert_eq!((found[0].0.name.as_str(), found[0].0.description.as_str()), ("deploy", "Ship the app"));
        assert!(found[0].0.text.contains("Run make ship."));
        // A SKILL.md outside the project, or a link leading out of it, is none of the project's.
        let outside = tmp.path().join("other/skills/x");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("SKILL.md"), "x").unwrap();
        assert!(loaded(&project, &[outside.join("SKILL.md").to_string_lossy().into()]).is_empty());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, project.join(".claude/skills/linked")).unwrap();
            assert!(loaded(&project, &["linked".into()]).is_empty(), "a link out of the project");
        }
    }

    #[test]
    fn a_fix_is_read_before_it_is_written_and_reverted_only_when_untouched() {
        let (_tmp, project, md) = project();
        assert!(plan_fix(&project, &md, "Run make deploy.", "x").is_err(), "not in the skill");
        let edits = plan_fix(&project, &md, "Run make ship.", "Run make ship under the lock.").unwrap();
        std::fs::write(&md, std::fs::read_to_string(&md).unwrap() + "\n").unwrap();
        assert!(apply(&edits).is_err(), "changed between the read and the write: nothing written");
        let edits = plan_fix(&project, &md, "Run make ship.", "Run make ship under the lock.").unwrap();
        apply(&edits).unwrap();
        assert!(std::fs::read_to_string(&md).unwrap().contains("Run make ship under the lock."));
        revert_fix(&project, &md, "Run make ship.", "Run make ship under the lock.").unwrap();
        assert!(std::fs::read_to_string(&md).unwrap().contains("Run make ship.\n"));
        assert!(revert_fix(&project, &md, "Run make ship.", "Run make ship under the lock.").is_err(), "already reverted");
    }

    #[test]
    fn an_addition_goes_to_the_lessons_file_and_skill_md_is_pointed_at_it_once() {
        let (_tmp, project, md) = project();
        let edits = plan_add(&project, &md, "Take the lock before make ship.").unwrap();
        assert_eq!(edits.len(), 2, "the lessons file and the pointer");
        apply(&edits).unwrap();
        let skill = std::fs::read_to_string(&md).unwrap();
        assert!(points_at_lessons(&skill) && skill.contains("## Lessons PPM learned"));
        let edits = plan_add(&project, &md, "Tag the release first.").unwrap();
        assert_eq!(edits.len(), 1, "already pointed at");
        apply(&edits).unwrap();
        let lessons = std::fs::read_to_string(lessons_path(&md)).unwrap();
        assert!(lessons.ends_with("- Take the lock before make ship.\n- Tag the release first.\n"), "{lessons}");
        assert!(plan_add(&project, &md, "Tag the release first.").is_err(), "the same line twice");
        assert!(remove_added(&md, "Take the lock before make ship.").unwrap().is_some());
        assert!(!std::fs::read_to_string(lessons_path(&md)).unwrap().contains("Take the lock"));
        assert!(remove_added(&md, "Take the lock before make ship.").unwrap().is_none(), "gone already");
    }
}
