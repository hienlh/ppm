//! What of a project's instructions reaches a provider that does not read them itself (ppm/253). The fixtures
//! have the file sizes of the two projects the limits were measured on.
use super::provider::{build_shared_provider_context, SharedProviderContextOptions};
use std::{fs, path::Path};

const PPM_RULES: [(&str, usize); 5] = [
    ("android-task-done.md", 1699),
    ("build-ppm.md", 2047),
    ("live-ppm-safety.md", 1641),
    ("long-commands.md", 1198),
    ("shared-repo-commits.md", 921),
];
const USER_RULES: [(&str, usize); 2] = [("code-search.md", 1460), ("pstack-models.md", 1967)];

/// `size` bytes that name the file at both ends and at byte 3,900, so a test can tell a whole file from an excerpt.
fn body(name: &str, size: usize) -> String {
    let head = format!("<{name} head>");
    let tail = format!("<{name} tail>");
    let mut text = head.clone();
    if size > 4_200 {
        text.push_str(&".".repeat(3_900 - text.len()));
        text.push_str(&format!("<{name} at3900>"));
    }
    text.push_str(&".".repeat(size - text.len() - tail.len()));
    text.push_str(&tail);
    text
}

fn put(root: &Path, rel: &str, name: &str, size: usize) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body(name, size)).unwrap();
}

fn user_home(root: &Path) {
    put(root, ".codex/AGENTS.md", "codex AGENTS.md", 1251);
    put(root, ".claude/CLAUDE.md", "user CLAUDE.md", 5023);
    for (name, size) in USER_RULES {
        put(root, &format!(".claude/rules/{name}"), name, size);
    }
}

fn build(project: &Path, home: &Path, recipient: &str) -> String {
    let codex_homes = [home.join(".codex")];
    build_shared_provider_context(
        project,
        SharedProviderContextOptions {
            user_home: Some(home),
            codex_homes: Some(&codex_homes),
            extra_codex_homes: &[],
            recipient_provider_id: Some(recipient),
            ppm_memory: true,
            include_antigravity_sources: false,
        },
    )
}

fn whole(context: &str, name: &str) -> bool {
    context.contains(&format!("<{name} head>")) && context.contains(&format!("<{name} tail>"))
}

#[test]
fn every_rule_file_of_ppm_and_the_users_own_instructions_reach_codex_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, home) = (tmp.path().join("ppm"), tmp.path().join("home"));
    user_home(&home);
    put(&project, "CLAUDE.md", "project CLAUDE.md", 157_509);
    for (name, size) in PPM_RULES {
        put(&project, &format!(".agents/rules/{name}"), name, size);
    }

    let codex = build(&project, &home, "codex");
    for (name, _) in PPM_RULES.into_iter().chain(USER_RULES) {
        assert!(whole(&codex, name), "{name} does not reach Codex whole");
    }
    assert!(whole(&codex, "user CLAUDE.md"), "~/.claude/CLAUDE.md does not reach Codex whole");
    assert!(codex.contains("<project CLAUDE.md head>"), "the project's CLAUDE.md lost its excerpt");
    assert!(codex.contains("<project CLAUDE.md at3900>"), "the project's CLAUDE.md excerpt got shorter");

    // Antigravity reads `.agents/rules` itself; the rest has to come from here.
    let antigravity = build(&project, &home, "antigravity");
    for (name, _) in USER_RULES {
        assert!(whole(&antigravity, name), "{name} does not reach Antigravity whole");
    }
    assert!(whole(&antigravity, "user CLAUDE.md"), "~/.claude/CLAUDE.md does not reach Antigravity whole");
    assert!(whole(&antigravity, "codex AGENTS.md"), "~/.codex/AGENTS.md does not reach Antigravity");
    assert!(!antigravity.contains("<live-ppm-safety.md head>"));
}

#[test]
fn a_project_with_a_big_claude_md_and_no_rules_of_its_own_loses_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, home) = (tmp.path().join("nxsys"), tmp.path().join("home"));
    user_home(&home);
    put(&project, "CLAUDE.md", "project CLAUDE.md", 30_000);

    for recipient in ["codex", "antigravity"] {
        let context = build(&project, &home, recipient);
        assert!(context.contains("<project CLAUDE.md head>"), "{recipient}");
        assert!(context.contains("<project CLAUDE.md at3900>"), "{recipient}");
        assert!(context.contains("<user CLAUDE.md at3900>"), "{recipient}");
        for (name, _) in USER_RULES {
            assert!(whole(&context, name), "{recipient} {name}");
        }
    }
}

#[test]
fn rules_over_the_budget_never_starve_the_project_file_and_what_is_missing_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, home) = (tmp.path().join("proj"), tmp.path().join("home"));
    fs::create_dir_all(&home).unwrap();
    // Four rule files are more than the whole budget on their own.
    put(&project, "CLAUDE.md", "project CLAUDE.md", 6_000);
    for n in 1..=4 {
        put(&project, &format!(".agents/rules/r{n}.md"), &format!("r{n}"), 9_000);
    }

    let context = build(&project, &home, "codex");
    assert!(context.contains("<project CLAUDE.md at3900>"), "the project's own file lost its excerpt:\n{context}");
    assert!(context.contains("<r1 head>") && context.contains("<r2 head>"));

    let list = not_included(&context);
    let line = |file: &str| {
        list.lines()
            .find(|l| l.contains(file))
            .unwrap_or_else(|| panic!("{file} is not named in:\n{list}"))
            .to_owned()
    };
    assert!(line("r1.md").ends_with("first 8000 of 9000 bytes"), "{list}");
    assert!(line("CLAUDE.md").ends_with("first 4000 of 6000 bytes"), "{list}");
    assert!(line("r4.md").ends_with("left out (9000 bytes)"), "{list}");
}

fn not_included(context: &str) -> &str {
    context
        .split("\n\n")
        .find(|part| part.starts_with("Not included whole"))
        .unwrap_or_else(|| panic!("nothing says what is missing:\n{context}"))
}

/// The only outputs that match the reference byte for byte: no file over 4,000 bytes and a total under 12,000.
#[test]
fn a_file_over_4000_bytes_is_where_the_output_leaves_the_reference() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let with_rule = |size: usize| {
        let project = tmp.path().join(format!("p{size}"));
        put(&project, ".agents/rules/rule.md", "rule", size);
        build(&project, &home, "codex")
    };
    let at = with_rule(4_000);
    assert!(whole(&at, "rule") && !at.contains("[Excerpt") && !at.contains("Not included whole"), "{at}");
    // The reference cuts this one at 4,000 bytes.
    let over = with_rule(4_001);
    assert!(whole(&over, "rule") && !over.contains("[Excerpt"), "{over}");
}

#[test]
fn a_long_list_of_missing_files_stays_within_its_limit_and_counts_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, home) = (tmp.path().join("proj"), tmp.path().join("home"));
    fs::create_dir_all(&home).unwrap();
    for n in 0..60 {
        put(&project, &format!(".agents/rules/{}-{n:02}.md", "long-name".repeat(8)), "r", 9_000);
    }
    let context = build(&project, &home, "codex");
    let list = not_included(&context);
    assert!(list.encode_utf16().count() <= 1_500, "{}", list.len());
    assert!(list.lines().any(|l| l.starts_with("… ") && l.ends_with(" more")), "{list}");
    assert!(list.ends_with("More files were not looked at: the file limit was reached."), "{list}");
}

#[test]
fn an_empty_or_binary_file_is_not_reported_as_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, home) = (tmp.path().join("proj"), tmp.path().join("home"));
    fs::create_dir_all(&home).unwrap();
    put(&project, ".agents/rules/small.md", "small", 500);
    fs::write(project.join(".agents/rules/empty.md"), "  \n").unwrap();
    fs::write(project.join(".agents/rules/binary.md"), b"abc\0def").unwrap();
    assert!(!build(&project, &home, "codex").contains("Not included whole"));
}
