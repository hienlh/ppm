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

/// One file written whole, so a chat reading the skill sees the old text or the new, never half. Its mode is kept.
pub(crate) fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(".ppm-learn-{}", uuid::Uuid::new_v4().simple()));
    let mode = std::fs::metadata(path).ok().map(|m| m.permissions());
    let done = std::fs::write(&tmp, text)
        .and_then(|_| mode.map_or(Ok(()), |m| std::fs::set_permissions(&tmp, m)))
        .and_then(|_| std::fs::rename(&tmp, path));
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

/// The edits as the ledger keeps them, for a byte-exact Undo. Each holds whole files (SKILL.md and the lessons file,
/// at most 256 KB each, before and after), which is fine for a write this rare; `ledger::list` never sends them out.
pub(crate) fn edits_json(edits: &[Edit]) -> serde_json::Value {
    serde_json::Value::Array(
        edits.iter().map(|e| serde_json::json!({"path": e.path.to_string_lossy(), "before": e.before, "after": e.after})).collect(),
    )
}

pub(crate) fn edits_from(v: &serde_json::Value) -> Vec<Edit> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Edit { path: PathBuf::from(e["path"].as_str()?), before: e["before"].as_str().map(str::to_owned), after: e["after"].as_str()?.to_owned() })
        })
        .collect()
}

/// One skill write at a time in this process: two saves to one lessons file must not each append to the text they read
/// and lose the other's line, so every plan and its write happen under this lock.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn writes() -> std::sync::MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(|e| e.into_inner())
}

/// SKILL.md's real path, links resolved, when it is a project skill's.
fn real_skill_md(project: &Path, skill_md: &Path) -> Result<PathBuf, String> {
    if !inside(project, skill_md) {
        return Err("This skill is no longer in the project".into());
    }
    std::fs::canonicalize(skill_md).map_err(|e| e.to_string())
}

/// Where an added lesson goes: `references/ppm-lessons.md` in the skill's real folder. Refused when `references` leads
/// out of that folder or the file itself is a link, so a write never lands outside the skill.
pub(crate) fn lessons_target(project: &Path, skill_md: &Path) -> Result<PathBuf, String> {
    let md = real_skill_md(project, skill_md)?;
    let dir = md.parent().ok_or("This skill has no folder")?.to_owned();
    let refs = dir.join("references");
    if refs.symlink_metadata().is_ok() {
        let real = std::fs::canonicalize(&refs).map_err(|e| e.to_string())?;
        if !real.starts_with(&dir) || !real.is_dir() {
            return Err("The skill's references folder leads out of the skill; nothing was written.".into());
        }
    }
    let file = dir.join(LESSONS_FILE);
    if file.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("The skill's lessons file is a link; nothing was written.".into());
    }
    Ok(file)
}

/// The edits a fix makes: `old` replaced by `new` in SKILL.md, refused unless `old` is there exactly once now.
pub(crate) fn plan_fix(project: &Path, skill_md: &Path, old: &str, new: &str) -> Result<Vec<Edit>, String> {
    let md = real_skill_md(project, skill_md)?;
    let text = read(project, &md).ok_or("This skill is no longer in the project")?;
    if count(&text, old) != 1 {
        return Err("The skill changed since this lesson was proposed: the sentence it replaces is not there exactly once.".into());
    }
    Ok(vec![Edit { path: md, before: Some(text.clone()), after: text.replacen(old, new, 1) }])
}

/// The edits an addition makes: the line appended to `references/ppm-lessons.md`, and SKILL.md pointed at that file
/// when it is not yet.
pub(crate) fn plan_add(project: &Path, skill_md: &Path, line: &str) -> Result<Vec<Edit>, String> {
    let md = real_skill_md(project, skill_md)?;
    let text = read(project, &md).ok_or("This skill is no longer in the project")?;
    let lessons = lessons_target(project, &md)?;
    let before = std::fs::read_to_string(&lessons).ok();
    let entry = format!("- {}\n", line.trim());
    let current = before.clone().unwrap_or_else(|| LESSONS_HEADER.to_owned());
    if current.lines().any(|l| l.trim() == entry.trim()) {
        return Err("This skill already has this lesson.".into());
    }
    let after = if current.ends_with('\n') { format!("{current}{entry}") } else { format!("{current}\n{entry}") };
    let mut edits = vec![Edit { path: lessons, before, after }];
    if !points_at_lessons(&text) {
        // Appended to the text as it is (its trailing blank lines kept), so taking the suffix off gives SKILL.md back
        // byte for byte whichever lesson goes last.
        edits.push(Edit { path: md, before: Some(text.clone()), after: format!("{text}{POINTER}") });
    }
    Ok(edits)
}

/// The lessons file of a skill, for showing (writes go through [`lessons_target`]).
pub(crate) fn lessons_path(skill_md: &Path) -> PathBuf {
    skill_md.parent().unwrap_or(Path::new(".")).join(LESSONS_FILE)
}

/// Whether SKILL.md already sends a chat to the lessons file.
pub(crate) fn points_at_lessons(skill_md_text: &str) -> bool {
    skill_md_text.contains(LESSONS_FILE)
}

/// Applies edits whose files still hold their `before` text; refuses all of them otherwise (read before write). A link
/// is never written through.
pub(crate) fn apply(edits: &[Edit]) -> Result<(), String> {
    for e in edits {
        if e.path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{} is a link; nothing was written.", e.path.display()));
        }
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

/// Saves a lesson to a skill: a fix of the sentence `old`, or an added line. Answers the edits made, which the ledger
/// keeps so Undo can put the files back as they were.
pub(crate) fn save(project: &Path, skill_md: &Path, old: Option<&str>, line: &str) -> Result<Vec<Edit>, String> {
    let _one = writes();
    let edits = match old {
        Some(old) => plan_fix(project, skill_md, old, line)?,
        None => plan_add(project, skill_md, line)?,
    };
    apply(&edits)?;
    Ok(edits)
}

/// Takes a saved lesson out again (Remove, Undo). A fix puts its sentence back. An addition takes its line out; when it
/// was the skill's last lesson, the lessons file and SKILL.md go back to what `saved` found, byte for byte, but only
/// while each still holds what PPM left there (else only the line goes).
pub(crate) fn unsave(project: &Path, skill_md: &Path, old: Option<&str>, line: &str, saved: &[Edit]) -> Result<(), String> {
    let _one = writes();
    match old {
        Some(old) => revert_fix(project, skill_md, old, line).map(|_| ()),
        None => remove_added(project, skill_md, line, saved),
    }
}

fn remove_added(project: &Path, skill_md: &Path, line: &str, saved: &[Edit]) -> Result<(), String> {
    let path = lessons_target(project, skill_md)?;
    let md = real_skill_md(project, skill_md)?;
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(()) };
    let entry = format!("- {}", line.trim());
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().rposition(|l| l.trim() == entry) else { return Ok(()) };
    let file_edit = saved.iter().find(|e| e.path == path);
    // Untouched since this save: back to exactly what it found. Else only the line goes.
    let rest = match file_edit {
        Some(e) if e.after == text => e.before.clone(),
        _ => Some(lines.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, l)| format!("{l}\n")).collect()),
    };
    if rest.as_deref().is_some_and(|r| r != LESSONS_HEADER) {
        return apply(&[Edit { path, before: Some(text), after: rest.unwrap_or_default() }]);
    }
    // No lesson left: SKILL.md loses the pointer PPM gave it (byte for byte while it holds what that save wrote), and
    // the lessons file PPM made goes.
    let md_now = std::fs::read_to_string(&md).map_err(|e| e.to_string())?;
    let md_back = match saved.iter().find(|e| e.path == md) {
        Some(e) if e.after == md_now => e.before.clone(),
        _ => md_now.strip_suffix(POINTER).map(str::to_owned),
    };
    if let Some(back) = md_back {
        apply(&[Edit { path: md, before: Some(md_now), after: back }])?;
    }
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        return Err(format!("{} changed meanwhile; nothing was written.", path.display()));
    }
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir); // only when empty
    }
    Ok(())
}

/// Puts a fixed sentence back (Remove of a fix): refused when the new sentence is not there exactly once.
fn revert_fix(project: &Path, skill_md: &Path, old: &str, new: &str) -> Result<Edit, String> {
    let md = real_skill_md(project, skill_md)?;
    let text = read(project, &md).ok_or("This skill is no longer in the project")?;
    if count(&text, new) != 1 {
        return Err("The skill changed since the fix was saved. Edit it by hand.".into());
    }
    let edit = Edit { path: md, before: Some(text.clone()), after: text.replacen(new, old, 1) };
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
        unsave(&project, &md, None, "Take the lock before make ship.", &[]).unwrap();
        let left = std::fs::read_to_string(lessons_path(&md)).unwrap();
        assert!(!left.contains("Take the lock") && left.contains("Tag the release first."), "{left}");
        unsave(&project, &md, None, "Take the lock before make ship.", &[]).unwrap();
        // The last one out: no lessons file, and SKILL.md without the pointer.
        unsave(&project, &md, None, "Tag the release first.", &[]).unwrap();
        assert!(!lessons_path(&md).exists() && !md.parent().unwrap().join("references").exists());
        assert!(!points_at_lessons(&std::fs::read_to_string(&md).unwrap()));
    }

    /// Two lessons, the first one pointing SKILL.md at them: undone in the order they were saved, the last Undo still
    /// gives SKILL.md back byte for byte, its trailing spaces and blank lines too.
    #[test]
    fn undo_of_two_additions_in_order_gives_skill_md_back_byte_for_byte() {
        let (_tmp, project, md) = project();
        let original = "---\nname: deploy\ndescription: Ship\n---\n# Deploy\nRun make ship.  \n\n\n";
        std::fs::write(&md, original).unwrap();
        let a = save(&project, &md, None, "Lesson A.").unwrap();
        let b = save(&project, &md, None, "Lesson B.").unwrap();
        assert!(b.iter().all(|e| e.path.file_name() != md.file_name()), "only A points SKILL.md at the lessons");
        unsave(&project, &md, None, "Lesson A.", &a).unwrap();
        assert!(points_at_lessons(&std::fs::read_to_string(&md).unwrap()), "B still there");
        unsave(&project, &md, None, "Lesson B.", &b).unwrap();
        assert_eq!(std::fs::read_to_string(&md).unwrap(), original);
        assert!(!md.parent().unwrap().join("references").exists());
    }

    /// Undo of the only lesson added to a skill leaves SKILL.md and its folder exactly as the save found them.
    #[test]
    fn undo_of_an_addition_puts_the_skill_back_byte_for_byte() {
        let (_tmp, project, md) = project();
        let original = "---\nname: deploy\ndescription: Ship\n---\n# Deploy\nRun make ship.\n\n\n";
        std::fs::write(&md, original).unwrap();
        let edits = save(&project, &md, None, "Take the lock first.").unwrap();
        assert_ne!(std::fs::read_to_string(&md).unwrap(), original, "pointed at its lessons");
        let kept = edits_from(&edits_json(&edits));
        assert_eq!(kept, edits, "the ledger keeps the edits whole");
        unsave(&project, &md, None, "Take the lock first.", &kept).unwrap();
        assert_eq!(std::fs::read_to_string(&md).unwrap(), original);
        assert!(!md.parent().unwrap().join("references").exists());
        // A person changed SKILL.md meanwhile: the pointer goes, their change stays.
        let edits = save(&project, &md, None, "Take the lock first.").unwrap();
        let edited = std::fs::read_to_string(&md).unwrap().replace("# Deploy", "# Deploy it");
        std::fs::write(&md, &edited).unwrap();
        unsave(&project, &md, None, "Take the lock first.", &edits).unwrap();
        let now = std::fs::read_to_string(&md).unwrap();
        assert!(now.contains("# Deploy it") && !points_at_lessons(&now), "{now}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_never_leads_a_write_out_of_the_skill() {
        let (tmp, project, md) = project();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, md.parent().unwrap().join("references")).unwrap();
        assert!(save(&project, &md, None, "Take the lock first.").is_err(), "references leads out of the skill");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing written there");
        assert!(!points_at_lessons(&std::fs::read_to_string(&md).unwrap()), "nor SKILL.md");
        std::fs::remove_file(md.parent().unwrap().join("references")).unwrap();
        std::fs::create_dir_all(md.parent().unwrap().join("references")).unwrap();
        std::os::unix::fs::symlink(outside.join("x.md"), lessons_path(&md)).unwrap();
        assert!(save(&project, &md, None, "Take the lock first.").is_err(), "the lessons file is a link");
        assert!(!outside.join("x.md").exists());
    }

    #[test]
    fn saves_at_once_keep_every_line() {
        let (_tmp, project, md) = project();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (project, md) = (project.clone(), md.clone());
                std::thread::spawn(move || save(&project, &md, None, &format!("Lesson {n}.")).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = std::fs::read_to_string(lessons_path(&md)).unwrap();
        assert_eq!((0..8).filter(|n| text.contains(&format!("- Lesson {n}.\n"))).count(), 8, "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn a_write_keeps_the_files_mode() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, project, md) = project();
        std::fs::set_permissions(&md, std::fs::Permissions::from_mode(0o640)).unwrap();
        save(&project, &md, Some("Run make ship."), "Run make ship from the root.").unwrap();
        assert_eq!(std::fs::metadata(&md).unwrap().permissions().mode() & 0o777, 0o640);
    }
}
