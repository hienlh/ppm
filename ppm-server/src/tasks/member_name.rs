//! How a task tool reads the person a model names in `assignee`, `waiting_on` or `person`
//! (`ppm-task-member-name.ts`, TS f42301c59).
//!
//! The user who owns PPM is not a project member: they are `me`. Models kept writing them some other way — their
//! name, "the user" (which is how `ppm_task_get` shows them), "user" — and members' names without their accents
//! ("Thang" for "Thăng"), and each was refused with a list of members that never says how to name the user. So the
//! usual ways of saying "the user" are read as `me`, a name matches without accents when only one member fits, and a
//! miss says what to write instead.
use icu_normalizer::DecomposingNormalizer;
use regex::Regex;
use std::sync::LazyLock;

/// What a model writes for the user. "the user" is how the tools show them when reading a task.
const USER_ALIASES: [&str; 8] = ["me", "you", "user", "the user", "owner", "the owner", "myself", "me (the user)"];


fn squash_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A name compared without case, accents or extra spaces: "Thăng" and "thang" are the same.
pub(crate) fn fold_name(s: &str) -> String {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{M}").unwrap());
    let nfd = DecomposingNormalizer::new_nfd().normalize(s);
    let no_marks = MARKS.replace_all(&nfd, "");
    squash_spaces(&no_marks.replace(['đ', 'Đ'], "d").to_lowercase())
}

/// Whether `raw` names the user who owns PPM.
pub(crate) fn names_the_user(raw: &str) -> bool {
    let k = squash_spaces(&raw.to_lowercase());
    USER_ALIASES.contains(&k.as_str())
}

/// The members `raw` names (`(id, name)` pairs): by id, else by name ignoring case, else by name ignoring accents when
/// that finds exactly one (two members who differ only by accents stay ambiguous).
pub(crate) fn members_named<'a>(members: &'a [(String, String)], raw: &str) -> Vec<&'a (String, String)> {
    let want = raw.trim();
    let by_id: Vec<_> = members.iter().filter(|(id, _)| id == want).collect();
    if !by_id.is_empty() {
        return by_id;
    }
    let want_lc = want.to_lowercase();
    let exact: Vec<_> = members.iter().filter(|(_, n)| n.trim().to_lowercase() == want_lc).collect();
    if !exact.is_empty() {
        return exact;
    }
    let want_folded = fold_name(want);
    let folded: Vec<_> = members.iter().filter(|(_, n)| fold_name(n) == want_folded).collect();
    if folded.len() == 1 { folded } else { Vec::new() }
}

/// The refusal for a name that matches nobody: what to write for the user, and the members there are.
pub(crate) fn no_member_message(raw: &str, member_names: &[String], where_text: &str) -> String {
    static LOOKS_LIKE_A_CHAT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$|^(agent|ai|assistant|bot|chat|session|claude|codex|manager)$")
            .unwrap()
    });
    let list = member_names.iter().map(|n| super::mcp_format::clean(n, 100)).collect::<Vec<_>>().join(", ");
    let list = if list.is_empty() { "none".to_owned() } else { list };
    let chat = if LOOKS_LIKE_A_CHAT.is_match(raw.trim()) {
        " A task's person is a human; the chat doing the work is its `working_session`."
    } else {
        ""
    };
    format!(
        "No member \"{}\" in {where_text}. The user who owns PPM is never in this list: name them `me`.{chat} Members: {list} (add someone else with ppm_task_project_update).",
        super::mcp_format::clean(raw, 100)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, name: &str) -> (String, String) {
        (id.into(), name.into())
    }

    #[test]
    fn the_usual_ways_of_naming_the_user_are_read_as_me() {
        for s in ["me", "You", " the  user ", "OWNER", "the owner", "myself", "me (the user)", "user"] {
            assert!(names_the_user(s), "{s}");
        }
        for s in ["Thăng", "users", "owner2", ""] {
            assert!(!names_the_user(s), "{s}");
        }
    }

    #[test]
    fn a_name_matches_by_id_then_case_then_accents_when_only_one_fits() {
        let ms = vec![m("a1", "Thăng"), m("b2", "Lan"), m("c3", "Owner")];
        assert_eq!(members_named(&ms, "a1"), vec![&ms[0]]);
        assert_eq!(members_named(&ms, "lan"), vec![&ms[1]]);
        assert_eq!(members_named(&ms, " thang "), vec![&ms[0]]);
        assert_eq!(members_named(&ms, "owner"), vec![&ms[2]], "a member called Owner keeps their name");
        let twins = vec![m("x", "Thăng"), m("y", "Thằng")];
        assert!(members_named(&twins, "thang").is_empty(), "two members only an accent apart stay ambiguous");
        assert_eq!(fold_name("Đức  Anh"), "duc anh");
    }

    #[test]
    fn a_miss_says_to_write_me_and_points_a_chat_to_working_session() {
        let msg = no_member_message("Bob", &["Lan".into()], "this project");
        assert_eq!(
            msg,
            "No member \"Bob\" in this project. The user who owns PPM is never in this list: name them `me`. Members: Lan (add someone else with ppm_task_project_update)."
        );
        let chat = no_member_message("14fd2d2e-ef48-4049-9aed-20b6a4c49caf", &[], "web");
        assert!(chat.contains("its `working_session`. Members: none"), "{chat}");
        assert!(no_member_message("Manager", &[], "web").contains("working_session"));
    }
}
