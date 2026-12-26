//! What must still hold when a paper is used: CI green at the head commit, the signed branches, a blind check where the
//! project or the signer asks for one, and a draft file unchanged.
use super::*;
use serde_json::json;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn locked() -> Value {
    json!({"tool": "shell", "kind": "merge", "repo": "nxsys/nxsys-backend", "pr": 412, "base": "develop", "head": "fix/tax", "blindCheck": false})
}

fn green() -> Value {
    json!([
        {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"},
        {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SKIPPED"},
        {"__typename": "StatusContext", "context": "ci/legacy", "state": "SUCCESS"},
    ])
}

fn pr(checks: Value) -> Value {
    json!({"state": "OPEN", "baseRefName": "develop", "headRefName": "fix/tax", "headRefOid": SHA.to_uppercase(), "statusCheckRollup": checks, "mergeStateStatus": "CLEAN", "files": [{"path": "src/api/users.ts"}]})
}

#[test]
fn ci_is_green_only_when_every_reported_check_passed() {
    assert_eq!(checks_green(&green()), Ok(()));
    assert!(checks_green(&json!([])).unwrap_err().contains("no checks"), "no CI is not green CI");
    assert!(checks_green(&Value::Null).is_err());
    for (bad, name) in [
        (json!({"__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS", "conclusion": null}), "test"),
        (json!({"__typename": "CheckRun", "name": "e2e", "status": "COMPLETED", "conclusion": "FAILURE"}), "e2e"),
        (json!({"__typename": "CheckRun", "name": "gate", "status": "COMPLETED", "conclusion": "CANCELLED"}), "gate"),
        (json!({"__typename": "StatusContext", "context": "ci/legacy", "state": "PENDING"}), "ci/legacy"),
    ] {
        let mut checks = green();
        checks.as_array_mut().unwrap().push(bad);
        assert!(checks_green(&checks).unwrap_err().contains(name), "{name}");
    }
}

#[test]
fn a_merge_is_ready_only_open_on_the_signed_branches_and_green() {
    assert_eq!(merge_ready(&locked(), &pr(green())), Ok(SHA.into()), "the head commit, lowercased");
    let mut closed = pr(green());
    closed["state"] = json!("MERGED");
    assert!(merge_ready(&locked(), &closed).unwrap_err().contains("merged"));
    let mut moved = pr(green());
    moved["baseRefName"] = json!("main");
    assert!(merge_ready(&locked(), &moved).unwrap_err().contains("branches"), "retargeted at main after signing");
    let mut renamed = pr(green());
    renamed["headRefName"] = json!("other");
    assert!(merge_ready(&locked(), &renamed).is_err());
    assert!(merge_ready(&locked(), &pr(json!([{"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE"}]))).is_err());
    let mut no_head = pr(green());
    no_head["headRefOid"] = json!("abc");
    assert!(merge_ready(&locked(), &no_head).is_err());
    for state in ["BLOCKED", "BEHIND", "DIRTY", "UNKNOWN", "UNSTABLE"] {
        let mut not_ready = pr(green());
        not_ready["mergeStateStatus"] = json!(state);
        assert!(merge_ready(&locked(), &not_ready).unwrap_err().contains("not ready to merge"), "{state}: a required check not started, a missing review, a conflict");
    }
    let mut unknown = pr(green());
    unknown.as_object_mut().unwrap().remove("mergeStateStatus");
    assert!(merge_ready(&locked(), &unknown).is_err(), "GitHub's word is required");
}

#[test]
fn a_blind_check_is_needed_when_signed_so_or_a_declared_path_changes() {
    let globs = vec!["src/payroll/**".to_owned(), "src/tax/*.ts".to_owned()];
    assert!(!needs_blind_check(&locked(), &pr(green()), &[]), "nothing declared, nothing marked");
    let mut marked = locked();
    marked["blindCheck"] = json!(true);
    assert!(needs_blind_check(&marked, &pr(green()), &[]), "the signer marked it");
    assert!(!needs_blind_check(&locked(), &pr(green()), &globs), "src/api is not declared");
    let mut payroll = pr(green());
    payroll["files"] = json!([{"path": "README.md"}, {"path": "src/payroll/net/pay.ts"}]);
    assert!(needs_blind_check(&locked(), &payroll, &globs));
    let mut many = pr(green());
    many["files"] = json!((0..100).map(|i| json!({"path": format!("docs/{i}.md")})).collect::<Vec<_>>());
    assert!(needs_blind_check(&locked(), &many, &globs), "GitHub stops listing at 100: it may change more");
    assert!(needs_blind_check(&locked(), &pr(green()), &["src/[".to_owned()]), "a pattern PPM cannot read counts as everything");
    let mut narrows = pr(green());
    narrows["files"] = json!([{"path": ".ppm/papers.json"}]);
    assert!(needs_blind_check(&locked(), &narrows, &globs), "a PR changing the declaration itself");
}

#[test]
fn a_project_declares_its_paths_in_ppm_papers_json() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    assert_eq!(declared_globs(&root), Ok(None), "no file, nothing declared");
    assert_eq!(declared_globs(""), Ok(None));
    std::fs::create_dir_all(dir.path().join(".ppm")).unwrap();
    std::fs::write(dir.path().join(PROJECT_FILE), "\u{feff}{\"blindCheck\": [\"src/payroll/**\"]}").unwrap();
    assert_eq!(declared_globs(&root), Ok(Some(vec!["src/payroll/**".to_owned()])));
    std::fs::write(dir.path().join(PROJECT_FILE), "{not json").unwrap();
    assert!(declared_globs(&root).is_err(), "a broken file is not read as nothing declared");
}

#[test]
fn a_draft_is_a_small_plain_text_file_named_by_its_full_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.md");
    std::fs::write(&file, "Ship it at 09:00").unwrap();
    let (sha, text) = read_draft(&file.to_string_lossy()).unwrap();
    assert_eq!((sha, text.as_str()), (crate::papers::store::sha256_hex("Ship it at 09:00"), "Ship it at 09:00"));
    assert!(read_draft("note.md").unwrap_err().contains("full path"));
    assert!(read_draft(&dir.path().to_string_lossy()).is_err(), "a folder");
    let big = dir.path().join("big.md");
    std::fs::write(&big, "x".repeat(64 * 1024 + 1)).unwrap();
    assert!(read_draft(&big.to_string_lossy()).unwrap_err().contains("64 KB"));
    let binary = dir.path().join("bin.md");
    std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
    assert!(read_draft(&binary.to_string_lossy()).unwrap_err().contains("UTF-8"));
}

#[test]
fn nxsys_repos_are_named_by_their_owner_or_name() {
    for yes in ["nxsys/nxsys-backend", "nxsys-tech/payroll", "acme/nxsys-frontend", "NXSYS/x"] {
        assert!(is_nxsys_repo(yes), "{yes}");
    }
    for no in ["hienlh/ppm", "acme/backend"] {
        assert!(!is_nxsys_repo(no), "{no}");
    }
}
