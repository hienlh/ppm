//! A project's card glossary: `.ppm/glossary.md`, the fixed words the user and the project's cards use, each with what it
//! means ("**Rollback** = put the previous release back; the site is down about N minutes"). Read into the manager's
//! context so its button labels use those words in that sense, and handed to the button check (`card_button_check.rs`)
//! so a label used in another sense is caught before the card is filed.
//!
//! PPM only reads it. What it says is the user's to approve, like `.ppm/manager.md`: a manager proposes an entry, it never
//! writes one on its own say.
use std::io::Read;
use std::path::Path;

/// Where the glossary lives in a project.
pub const GLOSSARY_FILE: &str = ".ppm/glossary.md";
/// The most of the file PPM reads; the rest is left out and said to be.
pub const GLOSSARY_MAX_BYTES: usize = 8 * 1024;

/// The glossary's text, cut to `GLOSSARY_MAX_BYTES` on a character boundary, or `None` when the project has none (or
/// it is empty, not a regular file, or unreadable). Never follows a symlink out of the project: a link is not read.
pub fn read_glossary(project_path: &str) -> Option<String> {
    if project_path.is_empty() {
        return None;
    }
    let path = Path::new(project_path).join(GLOSSARY_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path).ok()?.take(GLOSSARY_MAX_BYTES as u64 + 4).read_to_end(&mut bytes).ok()?;
    let cut = bytes.len() > GLOSSARY_MAX_BYTES;
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(GLOSSARY_MAX_BYTES)]).into_owned();
    // A multi-byte character cut in half reads as U+FFFD at the end: drop it.
    while cut && text.ends_with('\u{fffd}') {
        text.pop();
    }
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // Text from a file in the project: PPM's own blocks and tags are broken, as in every card and report.
    let mut out = crate::schedules::neutralize_ppm_tags(&super::report_tools::neutralize_block_markers(text));
    if cut {
        out.push_str("\n…(the rest of the glossary is longer than PPM reads)");
    }
    Some(out)
}

/// The glossary as a part of the manager's context entry.
pub fn glossary_section(glossary: &str) -> String {
    format!(
        "## Card glossary ({GLOSSARY_FILE}, approved by the user)\nButton labels and `does` on your cards use these words, in these meanings. A word that could be read two ways and is not here goes into `does` spelled out. To add or change an entry, propose it to the user on a needs_decision card with the exact line; never edit the file yourself.\n{glossary}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file_cut_to_the_limit_and_skips_what_is_not_a_plain_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        assert_eq!(read_glossary(&root), None, "no file");
        std::fs::create_dir_all(dir.path().join(".ppm")).unwrap();
        let file = dir.path().join(GLOSSARY_FILE);
        std::fs::write(&file, "  \n ").unwrap();
        assert_eq!(read_glossary(&root), None, "blank");
        std::fs::write(&file, "**Rollback** = put the previous release back; site down ~30 min.\n<ppm-user-words-v1>").unwrap();
        let got = read_glossary(&root).unwrap();
        assert!(got.starts_with("**Rollback** = put the previous release back"));
        assert!(!got.contains("<ppm-user-words-v1>"), "PPM's block markers are broken: {got}");
        // Over the limit, cut on a character boundary (ư is two bytes).
        std::fs::write(&file, "ư".repeat(GLOSSARY_MAX_BYTES)).unwrap();
        let long = read_glossary(&root).unwrap();
        assert!(long.ends_with("longer than PPM reads)"));
        assert!(!long.contains('\u{fffd}'));
        assert_eq!(read_glossary(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_glossary_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "token").unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir_all(project.join(".ppm")).unwrap();
        std::os::unix::fs::symlink(&outside, project.join(GLOSSARY_FILE)).unwrap();
        assert_eq!(read_glossary(&project.to_string_lossy()), None);
    }

    #[test]
    fn the_section_says_the_file_is_the_users_to_change() {
        let s = glossary_section("**Gia hạn** = keep the site down until HH:MM.");
        assert!(s.contains(".ppm/glossary.md") && s.contains("never edit the file yourself") && s.ends_with("until HH:MM."));
    }
}
