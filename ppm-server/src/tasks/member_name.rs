//! How a task tool reads the person a model names in `assignee`, `waiting_on` or `person`
//! (`ppm-task-member-name.ts`, main f42301c59).
//!
//! The user who owns PPM is not a project member: they are `me`. Models kept writing them some other way (their name,
//! "the user", which is how `ppm_task_get` shows them, "user") and members' names without their accents ("Thang" for
//! "Thăng"), and each was refused with a list of members that never says how to name the user. So the usual ways of
//! saying "the user" are read as `me`, a name matches without accents when only one member fits, and a miss says what
//! to write instead.

use icu_normalizer::DecomposingNormalizer;
use regex::Regex;
use std::sync::LazyLock;

/// What a model writes for the user. "the user" is how the tools show them when reading a task.
const USER_ALIASES: &[&str] = &["me", "you", "user", "the user", "owner", "the owner", "myself", "me (the user)"];

/// Lower case with runs of whitespace as one space, trimmed.
fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// A name compared without case, accents or extra spaces: "Thăng" and "thang" are the same (`foldName`).
pub fn fold_name(s: &str) -> String {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{M}").unwrap());
    let nfd = DecomposingNormalizer::new_nfd().normalize(s);
    squeeze(&MARKS.replace_all(&nfd, "").replace(['đ', 'Đ'], "d"))
}

/// Whether `raw` names the user who owns PPM (`namesTheUser`).
pub fn names_the_user(raw: &str) -> bool {
    USER_ALIASES.contains(&squeeze(raw).as_str())
}

/// The members `raw` names (`membersNamed`): by id, else by name ignoring case, else by name ignoring accents when
/// that finds exactly one (two members who differ only by accents stay ambiguous). Members are `(id, name)`.
pub fn members_named<'a>(members: &'a [(String, String)], raw: &str) -> Vec<&'a (String, String)> {
    let want = raw.trim();
    let by_id: Vec<_> = members.iter().filter(|(id, _)| id == want).collect();
    if !by_id.is_empty() {
        return by_id;
    }
    let exact: Vec<_> = members.iter().filter(|(_, name)| name.trim().to_lowercase() == want.to_lowercase()).collect();
    if !exact.is_empty() {
        return exact;
    }
    let folded_want = fold_name(want);
    let folded: Vec<_> = members.iter().filter(|(_, name)| fold_name(name) == folded_want).collect();
    if folded.len() == 1 { folded } else { vec![] }
}

static LOOKS_LIKE_A_CHAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$|^(agent|ai|assistant|bot|chat|session|claude|codex|manager)$")
        .unwrap()
});

/// The refusal for a name that matches nobody (`noMemberMessage`): what to write for the user, and the members there
/// are. `names` are the members' names, `place` "this project", a project's name or "these projects".
pub fn no_member_message(raw: &str, names: &[String], place: &str) -> String {
    let clean = |s: &str| super::mcp_format::clean(s, 100);
    let list = if names.is_empty() { "none".to_owned() } else { names.iter().map(|n| clean(n)).collect::<Vec<_>>().join(", ") };
    let chat = if LOOKS_LIKE_A_CHAT.is_match(raw.trim()) {
        " A task's person is a human; the chat doing the work is its `working_session`."
    } else {
        ""
    };
    format!(
        "No member \"{}\" in {place}. The user who owns PPM is never in this list: name them `me`.{chat} Members: {list} (add someone else with ppm_task_project_update).",
        clean(raw)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members() -> Vec<(String, String)> {
        vec![("m1".into(), "Thăng".into()), ("m2".into(), "Owner".into()), ("m3".into(), "Phúc".into()), ("m4".into(), "Phuc".into())]
    }

    /// `ppm-task-tools.test.ts` (TS f42301c59): accents, the ways of naming the user, and the refusal.
    #[test]
    fn names_match_without_accents_only_when_one_member_fits() {
        let m = members();
        let ids = |raw: &str| members_named(&m, raw).iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("Thang"), ["m1"]);
        assert_eq!(ids("  thăng "), ["m1"]);
        assert_eq!(ids("m3"), ["m3"]);
        // "Phuc" is a member's exact name; "phúc" matches its own exact name; a third spelling fits two and stays ambiguous.
        assert_eq!(ids("Phuc"), ["m4"]);
        assert_eq!(ids("phúc"), ["m3"]);
        assert!(ids("Phục").is_empty());
        assert_eq!(fold_name("  Đức   Anh "), "duc anh");
    }

    #[test]
    fn the_usual_ways_of_naming_the_user() {
        for raw in ["me", "The User", "user", "you", "OWNER", "the  owner", "myself", "me (the user)"] {
            assert!(names_the_user(raw), "{raw}");
        }
        assert!(!names_the_user("Victor"));
        // A member really called "Owner" is found as a member first by the callers.
        assert_eq!(members_named(&members(), "owner")[0].0, "m2");
    }

    #[test]
    fn a_miss_says_how_to_name_the_user_and_where_the_chat_goes() {
        let names = vec!["Thăng".to_owned()];
        let msg = no_member_message("Bob", &names, "this project");
        assert!(msg.starts_with("No member \"Bob\" in this project. The user who owns PPM is never in this list: name them `me`. Members: Thăng"), "{msg}");
        assert!(no_member_message("claude", &names, "this project").contains("`working_session`"));
        assert!(no_member_message("916285e9-43c9-421c-9d97-d5d5b8dff56c", &[], "app").contains("Members: none"));
    }
}
