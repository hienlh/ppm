use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn git_in(repo: &Dir, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        // A global signing or hook config on the machine running the suite must not decide this test.
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

fn write(repo: &Dir, file: &str, content: impl AsRef<[u8]>) {
    let path = repo.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// `main` holds the base; `feature`, checked out, holds one commit of its own.
fn repository(repo: &Dir) {
    std::fs::create_dir_all(repo).unwrap();
    git_in(repo, &["init", "-q", "-b", "main"]);
    for (file, content) in [
        (".gitignore", "secret.env\nout/\n"),
        ("staged.txt", "one\n"),
        ("unstaged.txt", "one\n"),
        ("deleted.txt", "gone\n"),
        ("old-staged.txt", "a\nb\nc\nd\ne\n"),
        ("old-moved.txt", "f\ng\nh\ni\nj\n"),
    ] {
        write(repo, file, content);
    }
    git_in(repo, &["add", "-A"]);
    git_in(repo, &["commit", "-qm", "base"]);
    git_in(repo, &["checkout", "-qb", "feature"]);
    write(repo, "committed.txt", "branch\n");
    git_in(repo, &["add", "-A"]);
    git_in(repo, &["commit", "-qm", "feature"]);
}

/// Every kind of uncommitted change on top of [`repository`].
fn dirty(repo: &Dir) {
    write(repo, "staged.txt", "one\ntwo\n");
    git_in(repo, &["add", "--", "staged.txt"]);
    write(repo, "unstaged.txt", "one\ntwo\nthree\n");
    std::fs::remove_file(repo.join("deleted.txt")).unwrap();
    git_in(repo, &["mv", "old-staged.txt", "new-staged.txt"]);
    std::fs::rename(repo.join("old-moved.txt"), repo.join("new-moved.txt")).unwrap();
    write(repo, "new file é.txt", "untracked\n");
    write(repo, "line\nbreak", "newline\n");
    write(repo, "\"quoted", "quote\n");
    write(repo, "-dash", "dash\n");
    write(repo, "image.bin", [0u8, 1, 2, 3]);
    write(repo, "secret.env", "never\n");
    write(repo, "out/built.js", "never\n");
    symlink("unstaged.txt", repo.join("link")).unwrap();
}

fn server(home: &Dir, project: &Dir) -> Server {
    let server = crate::test_server(home);
    server
        ._db_anchor
        .lock()
        .unwrap()
        .execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)", [project.to_str().unwrap()])
        .unwrap();
    server
}

fn params(pairs: &[(&str, &str)]) -> Params {
    pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}

async fn compare(s: &Server, pairs: &[(&str, &str)]) -> Result<Value, Failure> {
    super::super::branch::compare(State(s.clone()), Path("demo".into()), Query(params(pairs)))
        .await
        .map(|reply| reply.0["data"].clone())
}

const ON: [(&str, &str); 3] = [("base", "main"), ("head", "feature"), ("uncommitted", "1")];

fn row<'a>(diff: &'a Value, path: &str) -> &'a Value {
    diff["files"].as_array().unwrap().iter().find(|f| f["path"] == path).unwrap_or_else(|| panic!("no row for {path:?} in {diff}"))
}

fn paths(diff: &Value) -> Vec<&str> {
    diff["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    server: Server,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    repository(&repo);
    let server = server(&dir.path().join("home"), &repo);
    Fixture { _dir: dir, repo, server }
}

#[tokio::test]
async fn staged_unstaged_and_untracked_files_are_listed_and_ignored_ones_never() {
    let f = fixture();
    dirty(&f.repo);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let status = git_in(&f.repo, &["status", "--porcelain", "--untracked-files=all"]);

    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(diff["uncommitted"], true);
    assert_eq!(diff["headCommit"], git_in(&f.repo, &["rev-parse", "HEAD"]));
    assert_eq!(diff["mergeBase"], git_in(&f.repo, &["rev-parse", "main"]));
    let mut listed = paths(&diff);
    listed.sort();
    let mut expected = vec![
        "committed.txt", "staged.txt", "unstaged.txt", "deleted.txt", "new-staged.txt", "new-moved.txt",
        "new file é.txt", "line\nbreak", "\"quoted", "-dash", "image.bin", "link",
    ];
    expected.sort();
    assert_eq!(listed, expected);

    for (file, status, additions, deletions) in [
        ("committed.txt", "A", 1, 0),
        ("staged.txt", "M", 1, 0),
        ("unstaged.txt", "M", 2, 0),
        ("deleted.txt", "D", 0, 1),
        ("new-staged.txt", "R", 0, 0),
        ("new-moved.txt", "R", 0, 0),
        ("new file é.txt", "A", 1, 0),
    ] {
        let r = row(&diff, file);
        assert_eq!((r["status"].as_str(), r["additions"].as_u64(), r["deletions"].as_u64()), (Some(status), Some(additions), Some(deletions)), "{file}");
    }
    assert_eq!(row(&diff, "new-moved.txt")["oldPath"], "old-moved.txt");
    assert_eq!(row(&diff, "new-staged.txt")["oldPath"], "old-staged.txt");
    assert_eq!(row(&diff, "image.bin")["binary"], true);
    assert_eq!(row(&diff, "deleted.txt")["blob"], "0".repeat(40));
    for file in ["committed.txt", "staged.txt", "unstaged.txt", "new file é.txt", "line\nbreak", "\"quoted", "-dash", "image.bin", "new-moved.txt"] {
        assert_eq!(row(&diff, file)["blob"], git_in(&f.repo, &["hash-object", "--", file]), "{file:?}");
    }
    // A link is the text it points at, not the file behind it.
    assert_ne!(row(&diff, "link")["blob"], git_in(&f.repo, &["hash-object", "--", "unstaged.txt"]));

    // Nothing of the user's was written: same index, same status, no untracked content in the object database.
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(git_in(&f.repo, &["status", "--porcelain", "--untracked-files=all"]), status);
    for file in ["new file é.txt", "-dash", "image.bin"] {
        let hash = git_in(&f.repo, &["hash-object", "--", file]);
        let object = std::process::Command::new("git").args(["cat-file", "-e", &hash]).current_dir(&f.repo).status().unwrap();
        assert!(!object.success(), "{file} was written to the object database");
    }
}

#[tokio::test]
async fn an_edited_file_gets_another_blob() {
    let f = fixture();
    write(&f.repo, "unstaged.txt", "two\n");
    let first = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    write(&f.repo, "unstaged.txt", "six\n");
    let second = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_ne!(row(&first, "unstaged.txt")["blob"], row(&second, "unstaged.txt")["blob"]);
}

#[tokio::test]
async fn without_the_parameter_the_answer_is_the_committed_one_and_has_no_new_field() {
    let f = fixture();
    dirty(&f.repo);
    let plain = compare(&f.server, &[("base", "main"), ("head", "feature")]).await.map_err(|e| e.1).unwrap();
    assert!(plain.get("uncommitted").is_none());
    assert_eq!(paths(&plain), ["committed.txt"]);
    for extra in [("uncommitted", "0"), ("mode", "two-dot")] {
        let mut pairs = vec![("base", "main"), ("head", "feature"), ("uncommitted", "1")];
        if extra.0 == "uncommitted" {
            pairs.pop();
        }
        pairs.push(extra);
        let off = compare(&f.server, &pairs).await.map_err(|e| e.1).unwrap();
        assert_eq!(off["uncommitted"], false, "{extra:?}");
        assert_eq!(paths(&off), ["committed.txt"]);
    }
}

#[tokio::test]
async fn a_head_that_is_not_checked_out_keeps_the_committed_comparison() {
    let f = fixture();
    git_in(&f.repo, &["checkout", "-q", "main"]);
    write(&f.repo, "untracked.txt", "x\n");
    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(diff["uncommitted"], false);
    assert_eq!(paths(&diff), ["committed.txt"]);
}

#[tokio::test]
async fn a_tag_named_like_the_branch_does_not_move_the_comparison() {
    let f = fixture();
    git_in(&f.repo, &["tag", "feature", "main"]);
    write(&f.repo, "untracked.txt", "x\n");
    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(paths(&diff), ["committed.txt", "untracked.txt"]);
}

#[tokio::test]
async fn a_project_folder_inside_a_repository_keeps_the_committed_comparison() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    repository(&repo);
    write(&repo, "packages/web/untracked.txt", "x\n");
    let s = server(&dir.path().join("home"), &repo.join("packages/web"));
    let diff = compare(&s, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(diff["uncommitted"], false);
}

#[tokio::test]
async fn each_repository_of_a_container_project_is_compared_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("work");
    for (name, file) in [("api", "only-api.txt"), ("web", "only-web.txt")] {
        repository(&project.join(name));
        write(&project.join(name), file, "x\n");
    }
    let s = server(&dir.path().join("home"), &project);
    for (name, file) in [("api", "only-api.txt"), ("web", "only-web.txt")] {
        let repo = project.join(name).canonicalize().unwrap();
        let mut pairs = ON.to_vec();
        pairs.push(("repo", repo.to_str().unwrap()));
        let diff = compare(&s, &pairs).await.map_err(|e| e.1).unwrap();
        assert_eq!(paths(&diff), ["committed.txt", file]);
    }
}

#[tokio::test]
async fn a_conflicted_file_is_one_modified_row() {
    let f = fixture();
    git_in(&f.repo, &["checkout", "-qb", "other", "main"]);
    write(&f.repo, "unstaged.txt", "other\n");
    git_in(&f.repo, &["commit", "-qam", "other"]);
    git_in(&f.repo, &["checkout", "-q", "feature"]);
    write(&f.repo, "unstaged.txt", "mine\n");
    git_in(&f.repo, &["commit", "-qam", "mine"]);
    let merge = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "merge", "-q", "other"])
        .current_dir(&f.repo)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    write(&f.repo, "untracked.txt", "x\n");
    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(paths(&diff).iter().filter(|p| **p == "unstaged.txt").count(), 1);
    assert_eq!(row(&diff, "unstaged.txt")["status"], "M");
    assert_eq!(row(&diff, "unstaged.txt")["blob"], git_in(&f.repo, &["hash-object", "--", "unstaged.txt"]));
}

#[tokio::test]
async fn the_index_copy_keeps_the_time_git_judges_files_by() {
    let f = fixture();
    let source = f.repo.join(".git/index");
    let then = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&source).unwrap().set_times(FileTimes::new().set_modified(then)).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let copy = scratch.path().join("index");
    copy_index(&f.repo, &copy).await.map_err(|e| e.1).unwrap();
    let modified = |p: &Dir| std::fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(modified(&copy), modified(&source));
}

#[tokio::test]
async fn a_same_size_edit_right_after_a_git_add_is_not_missed() {
    let f = fixture();
    write(&f.repo, "untracked.txt", "x\n");
    for i in 0..20 {
        write(&f.repo, "staged.txt", "aaa\n");
        git_in(&f.repo, &["add", "--", "staged.txt"]);
        write(&f.repo, "staged.txt", "bbb\n");
        let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
        assert_eq!(row(&diff, "staged.txt")["blob"], git_in(&f.repo, &["hash-object", "--", "staged.txt"]), "run {i}");
    }
}

#[tokio::test]
async fn a_path_that_vanished_does_not_stop_the_others_being_added() {
    let f = fixture();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    for name in names {
        write(&f.repo, name, "x\n");
    }
    let listed: Vec<Vec<u8>> = ["a.txt", "gone-1", "b.txt", "c.txt", "gone-2", "d.txt"].iter().map(|n| n.as_bytes().to_vec()).collect();
    let scratch = tempfile::tempdir().unwrap();
    let index = scratch.path().join("index");
    copy_index(&f.repo, &index).await.map_err(|e| e.1).unwrap();
    intend_to_add(&f.repo, &index, &listed).await.map_err(|e| e.1).unwrap();
    let added = text(&f.repo, Some(&index), &["ls-files"]).await.map_err(|e| e.1).unwrap();
    for name in names {
        assert!(added.lines().any(|l| l == name), "{name} missing from {added}");
    }
    assert!(!added.contains("gone"));
}

#[tokio::test]
async fn a_file_that_cannot_be_hashed_leaves_every_other_hash_on_its_own_row() {
    let f = fixture();
    for (name, content) in [("a.txt", "a\n"), ("locked.txt", "l\n"), ("z.txt", "z\n")] {
        write(&f.repo, name, content);
    }
    std::fs::set_permissions(f.repo.join("locked.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let zero = "0".repeat(40);
    let mut rows: Vec<Value> = ["a.txt", "locked.txt", "never-there", "z.txt"]
        .iter()
        .map(|p| json!({"path":p,"status":"A","blob":zero}))
        .collect();
    fill_blobs(&f.repo, &mut rows).await.map_err(|e| e.1).unwrap();
    assert_eq!(rows[0]["blob"], git_in(&f.repo, &["hash-object", "a.txt"]));
    assert_eq!(rows[1]["blob"], zero);
    assert_eq!(rows[2]["blob"], zero);
    assert_eq!(rows[3]["blob"], git_in(&f.repo, &["hash-object", "z.txt"]));
}

#[tokio::test]
async fn a_split_index_gets_no_second_shared_index() {
    let f = fixture();
    git_in(&f.repo, &["config", "core.splitIndex", "true"]);
    git_in(&f.repo, &["update-index", "--split-index"]);
    let shared = || {
        std::fs::read_dir(f.repo.join(".git"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("sharedindex."))
            .count()
    };
    let before = shared();
    assert!(before > 0);
    write(&f.repo, "untracked.txt", "x\n");
    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(paths(&diff), ["committed.txt", "untracked.txt"]);
    assert_eq!(shared(), before);
}

#[tokio::test]
async fn a_repository_without_an_index_file_is_still_compared() {
    let f = fixture();
    std::fs::remove_file(f.repo.join(".git/index")).unwrap();
    let diff = compare(&f.server, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(diff["uncommitted"], true);
    assert!(!f.repo.join(".git/index").exists());
    // Every file is untracked without an index; only what differs from the merge base is listed.
    assert_eq!(paths(&diff), ["committed.txt"]);
}

#[tokio::test]
async fn too_many_untracked_files_are_refused_with_a_message() {
    let f = fixture();
    for i in 0..=MAX_UNTRACKED {
        std::fs::write(f.repo.join(format!("u{i}")), "").unwrap();
    }
    let error = compare(&f.server, &ON).await.unwrap_err();
    assert_eq!(error.0, StatusCode::BAD_REQUEST);
    assert!(error.1.starts_with("10001 untracked files are too many"), "{}", error.1);
}

#[tokio::test]
async fn a_working_tree_file_is_read_from_disk_also_through_a_linked_project_folder() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("repo");
    repository(&real);
    dirty(&real);
    let linked = dir.path().join("linked");
    symlink(&real, &linked).unwrap();
    let s = server(&dir.path().join("home"), &linked);
    let diff = compare(&s, &ON).await.map_err(|e| e.1).unwrap();
    assert_eq!(diff["uncommitted"], true);
    let merge_base = diff["mergeBase"].as_str().unwrap().to_owned();
    for (file, original, modified) in [
        ("unstaged.txt", json!(4), json!(14)),
        ("new file é.txt", Value::Null, json!(10)),
        ("deleted.txt", json!(5), Value::Null),
    ] {
        let full = super::super::blob::full(State(s.clone()), Path("demo".into()), Query(params(&[("file", file), ("ref", &merge_base)])))
            .await
            .map(|r| r.0["data"].clone())
            .map_err(|e| e.1)
            .unwrap();
        assert_eq!((&full["originalSize"], &full["modifiedSize"]), (&original, &modified), "{file}: {full}");
    }
}

#[tokio::test]
async fn past_the_deadline_the_message_is_answered_and_the_work_is_dropped() {
    assert!(DEADLINE < Duration::from_secs(30), "the web client waits 30 s for an answer");
    let tries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let held = tries.clone();
    let failed = within::<()>(Duration::from_millis(20), async move {
        loop {
            held.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
    })
    .await
    .unwrap_err();
    assert_eq!(failed.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(failed.1.contains("longer than 25 seconds"), "{}", failed.1);
    assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(std::sync::Arc::strong_count(&tries), 1, "the work is dropped");
}
