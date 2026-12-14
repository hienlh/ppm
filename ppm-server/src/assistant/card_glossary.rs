//! A project's card glossary: `.ppm/glossary.md`, the fixed words the user and the project's cards use, each with what it
//! means ("**Rollback** = put the previous release back; the site is down about N minutes"). Read into the manager's
//! context so its button labels use those words in that sense, and handed to the button check (`card_button_check.rs`)
//! so a label used in another sense is caught before the card is filed.
//!
//! What it says is the user's to approve, like `.ppm/manager.md`: an edit to the file is held on a card until the user
//! approves it (below), and until then everything reads the copy the user approved.
use super::held_file::HeldFile;
pub use super::held_file::{change_lines, compare, HeldCheck as GlossaryCheck};

/// Where the glossary lives in a project.
pub const GLOSSARY_FILE: &str = ".ppm/glossary.md";
/// The most of the file PPM reads; the rest is left out and said to be.
pub const GLOSSARY_MAX_BYTES: usize = 8 * 1024;
/// The scope kind a glossary change's card carries.
pub const GLOSSARY_SCOPE: &str = "glossary";
pub const CHANGE_TITLE: &str = "The manager changed the card glossary";
pub const CHANGE_BODY: &str = "Not in force until you approve it: until then the manager and PPM's button check keep using the glossary you approved. Revert puts that glossary back in the file.";

// ---- Holding an edit for the user's approval -----------------------------------------------------------------------
//
// The glossary in force is the copy the user approved (settings row `card_glossaries`), never the file as it is now. At
// the start of every manager turn the file is compared with that copy; a difference is held on a `rules_change` card
// scoped `{kind: "glossary", id: <project key>}` (`held_file.rs`), and until the user approves it the manager, the
// button check and everything else keep reading the approved copy. Revert writes the approved copy back to the file.
pub static GLOSSARY: HeldFile = HeldFile {
    file: GLOSSARY_FILE,
    max_bytes: GLOSSARY_MAX_BYTES,
    store_key: "card_glossaries",
    scope: GLOSSARY_SCOPE,
    noun: "glossary",
    title: CHANGE_TITLE,
    body: CHANGE_BODY,
    approve_note: "Approved: the manager uses this glossary now.",
};

/// The glossary's text, cut to `GLOSSARY_MAX_BYTES` on a character boundary, or `None` when the project has none (or
/// it is empty, not a regular file, or unreadable). Never follows a symlink out of the project: a link is not read.
pub fn read_glossary(project_path: &str) -> Option<String> {
    GLOSSARY.read(project_path)
}

/// The glossary as a part of the manager's context entry.
pub fn glossary_section(glossary: &str) -> String {
    format!(
        "## Card glossary ({GLOSSARY_FILE}, approved by the user)
Button labels and `does` on your cards use these words, in these meanings. A word that could be read two ways and is not here goes into `does` spelled out. To add or change an entry, edit the file: PPM holds the edit for the user's approval on a card, and it is not in force (here or in PPM's button check) until they approve it.
{glossary}"
    )
}

/// The glossary the user approved for this project, or `None` when there is none (or it is empty).
pub fn approved_glossary(db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
    GLOSSARY.approved(db, project_key)
}

/// The hash of the glossary edit waiting for the user's approval in this project, if any.
pub fn pending_hash(db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
    GLOSSARY.pending_hash(db, project_key)
}

/// At a manager's turn start: holds a glossary edit the user has not approved on a card, once per edit.
pub async fn check_glossary(s: &crate::Server, session_id: &str) {
    use rusqlite::OptionalExtension;
    let sid = session_id.to_owned();
    let found = crate::api::db(s.clone(), move |db| {
        Ok(db
            .query_row(
                &crate::chat::remembered_approvals::key_join(
                    "SELECT m.project_key,m.project_path,coalesce(p.name,'') FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.session_id=?1",
                ),
                [&sid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?)
    })
    .await;
    let Ok(Some((key, path, name))) = found else { return };
    GLOSSARY.check(s, &key, &path, &name, session_id).await;
}

/// The user's Approve or Revert on a held glossary change (`hash` names it).
pub async fn decide(s: &crate::Server, project_key: &str, action: &str, hash: &str) -> Result<(), String> {
    GLOSSARY.decide(s, project_key, action, hash).await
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
    fn a_change_is_what_differs_from_the_approved_copy_named_by_its_hash() {
        assert_eq!(compare(Some("a"), None, Some(" a\n")), GlossaryCheck::Same);
        assert_eq!(compare(None, None, None), GlossaryCheck::Same);
        let GlossaryCheck::Hold { hash, changes } = compare(Some("- old\n- keep"), None, Some("- keep\n- new")) else { panic!("held") };
        assert_eq!(changes, vec![serde_json::json!({"op":"remove","line":"- old"}), serde_json::json!({"op":"add","line":"- new"})]);
        assert_eq!(compare(Some("- old\n- keep"), Some(&hash), Some("- keep\n- new")), GlossaryCheck::AlreadyAsked);
        // The whole glossary removed is a change too.
        assert!(matches!(compare(Some("- a"), None, None), GlossaryCheck::Hold { .. }));
    }

    fn manager_project() -> (tempfile::TempDir, crate::Server, std::path::PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let project = dir.path().join("alpha");
        std::fs::create_dir_all(project.join(".ppm")).unwrap();
        let key = project.to_string_lossy().into_owned();
        let db = crate::storage::open(&dir.path().join("home")).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [&key]).unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,'mgr-1','claude','user',1)",
            [&key],
        )
        .unwrap();
        (dir, s, project, key)
    }

    fn glossary_cards(dir: &tempfile::TempDir) -> Vec<(String, String, String)> {
        let db = crate::storage::open(&dir.path().join("home")).unwrap();
        let mut stmt = db
            .prepare("SELECT status, coalesce(json_extract(payload_json,'$.rulesHash'),''), coalesce(json_extract(payload_json,'$.rulesScope.kind'),'') FROM assistant_cards WHERE kind='rules_change' ORDER BY rowid")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        rows
    }

    /// An edit of the glossary is held on a card until the user decides, and nothing reads it before: Revert puts the
    /// approved copy back in the file, Approve puts the edit in force, and a card for a superseded edit closes.
    #[tokio::test]
    async fn an_edit_waits_for_the_user_and_only_the_approved_copy_is_read() {
        let (dir, s, project, key) = manager_project();
        let file = project.join(GLOSSARY_FILE);
        let approved = |s: &crate::Server| {
            let k = key.clone();
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            approved_glossary(&db, &k).unwrap()
        };
        std::fs::write(&file, "**Rollback** = put 1.4 back now\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        check_glossary(&s, "mgr-1").await;
        let cards = glossary_cards(&dir);
        assert_eq!(cards.len(), 1, "one card per edit: {cards:?}");
        assert_eq!((cards[0].0.as_str(), cards[0].2.as_str()), ("open", GLOSSARY_SCOPE));
        assert_eq!(approved(&s), None, "nothing is in force before the user approves");
        let first = cards[0].1.clone();

        // Revert: the file goes back to the approved copy (none, so it is removed).
        decide(&s, &key, "revert", &first).await.unwrap();
        assert!(!file.exists());
        assert_eq!(glossary_cards(&dir)[0].0, "resolved");
        assert!(decide(&s, &key, "approve", &first).await.is_err(), "a decided card cannot be decided again");

        // A new edit, then another before the user answers: the older card closes, the newer is decided.
        std::fs::write(&file, "**Rollback** = put 1.4 back now\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        std::fs::write(&file, "**Rollback** = put 1.4 back now; down ~30 min\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        let cards = glossary_cards(&dir);
        assert_eq!(cards.iter().filter(|c| c.0 == "open").count(), 1, "{cards:?}");
        let newest = cards.last().unwrap().1.clone();
        assert!(decide(&s, &key, "approve", &cards[1].1).await.is_err(), "the superseded edit is not the one waiting");
        decide(&s, &key, "approve", &newest).await.unwrap();
        assert_eq!(approved(&s).as_deref(), Some("**Rollback** = put 1.4 back now; down ~30 min"));
        check_glossary(&s, "mgr-1").await;
        assert_eq!(glossary_cards(&dir).iter().filter(|c| c.0 == "open").count(), 0, "the approved file asks nothing");

        // The file changed after the card was drawn: Approve is refused rather than putting unseen words in force.
        std::fs::write(&file, "**Rollback** = something else\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        let waiting = glossary_cards(&dir).last().unwrap().1.clone();
        std::fs::write(&file, "**Rollback** = yet another thing\n").unwrap();
        assert!(decide(&s, &key, "approve", &waiting).await.unwrap_err().contains("changed again"));
        assert_eq!(approved(&s).as_deref(), Some("**Rollback** = put 1.4 back now; down ~30 min"));
    }

    #[test]
    fn the_section_says_the_file_is_the_users_to_change() {
        let s = glossary_section("**Gia hạn** = keep the site down until HH:MM.");
        assert!(s.contains(".ppm/glossary.md") && s.contains("holds the edit for the user's approval") && s.ends_with("until HH:MM."));
    }
}
