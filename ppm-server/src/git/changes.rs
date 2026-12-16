use super::*;
use std::path::Path as Dir;

pub(super) async fn pushed(path: &Dir, hash: &str) -> Result<bool, Failure> {
    if let Ok(count) = git(
        path,
        &["rev-list", "--count", &format!("@{{upstream}}..{hash}")],
    )
    .await
    {
        if let Ok(ahead) = count.trim().parse::<u64>() {
            return Ok(ahead == 0);
        }
    }
    Ok(!git(
        path,
        &[
            "for-each-ref",
            "--count=1",
            "--contains",
            hash,
            "--format=%(refname)",
            "refs/remotes",
        ],
    )
    .await?
    .trim()
    .is_empty())
}
async fn last(path: &Dir, oid: &Value) -> Result<Value, Failure> {
    let Some(hash) = oid.as_str() else {
        return Ok(Value::Null);
    };
    let raw = git(
        path,
        &["log", "-1", "--format=%H%x00%P%x00%an%x00%aI%x00%s", hash],
    )
    .await?;
    let fields = raw.trim_end_matches('\n').split('\0').collect::<Vec<_>>();
    if fields.len() != 5 {
        return Ok(Value::Null);
    }
    Ok(
        json!({"hash":hash,"subject":fields[4],"author":fields[2],"date":fields[3],"pushed":pushed(path,hash).await?,"hasParent":!fields[1].is_empty()}),
    )
}

fn file_row(name: &str, xy: &str, untracked: bool, conflict: bool) -> Value {
    json!({"path":name,"x":&xy[..1],"y":&xy[1..2],"untracked":untracked,"conflict":conflict,"staged":null,"unstaged":null})
}

async fn review(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let detail = uri.path().ends_with("/file");
    let mut args = vec![
        "--no-optional-locks",
        "--literal-pathspecs",
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--untracked-files=all",
    ];
    let file = q.get("path").map(String::as_str).unwrap_or("");
    if detail {
        if file.is_empty() {
            return Err(bad("Missing: path"));
        }
        hunks::check_path(file)?;
        args.extend(["--", file]);
        if let Some(old) = q.get("oldPath").filter(|s| !s.is_empty()) {
            hunks::check_path(old)?;
            args.push(old)
        }
    }
    // TS reports git's stderr trimmed here (it spawns git itself, not through simple-git).
    let raw = git(&path, &args)
        .await
        .map_err(|Failure(code, message)| Failure(code, message.trim().to_owned()))?;
    let mut branch = json!({"head":null,"oid":null,"upstream":null,"upstreamGone":false,"ahead":0,"behind":0,"hasRemote":false});
    let mut compared = false;
    let mut entries = Vec::new();
    let mut records = raw.split_terminator('\0');
    while let Some(r) = records.next() {
        if let Some(header) = r.strip_prefix("# branch.") {
            if let Some((key, v)) = header.split_once(' ') {
                match key {
                    "head" if v != "(detached)" => branch["head"] = json!(v),
                    "oid" if v != "(initial)" => branch["oid"] = json!(v),
                    "upstream" => branch["upstream"] = json!(v),
                    "ab" => {
                        if let Some((a, b)) = v.trim_start_matches('+').split_once(" -") {
                            branch["ahead"] = json!(a.parse::<u64>().unwrap_or(0));
                            branch["behind"] = json!(b.parse::<u64>().unwrap_or(0));
                            compared = true
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        if let Some(name) = r.strip_prefix("? ") {
            entries.push((file_row(name, "??", true, false), false));
            continue;
        }
        let parts = r
            .splitn(
                match r.as_bytes().first() {
                    Some(b'1') => 9,
                    Some(b'2') => 10,
                    Some(b'u') => 11,
                    _ => continue,
                },
                ' ',
            )
            .collect::<Vec<_>>();
        let mut row = file_row(parts.last().unwrap(), parts[1], false, parts[0] == "u");
        if parts[0] == "2" {
            row["oldPath"] = json!(records.next().unwrap_or(""))
        }
        entries.push((row, parts[2].starts_with('S')));
    }
    let truncated = entries.len() > 5000;
    entries.truncate(5000);
    let mut files = Vec::new();
    let mut untracked_count = 0;
    for (mut row, submodule) in entries {
        let filename = row["path"].as_str().unwrap().to_owned();
        if detail && filename != file {
            continue;
        }
        if row["conflict"] != true {
            for (side, key) in [("staged", "x"), ("unstaged", "y")] {
                let letter = row[key].as_str().unwrap_or(".");
                if letter == "." || (row["untracked"] == true && side == "staged") {
                    continue;
                }
                let mut reason = match letter {
                    "R" | "C" => Some("rename"),
                    "T" => Some("type"),
                    _ if submodule => Some("submodule"),
                    _ => None,
                };
                if row["untracked"] == true {
                    untracked_count += 1;
                    if filename.ends_with('/') || untracked_count > 400 {
                        reason = Some("unread")
                    } else if std::fs::symlink_metadata(path.join(&filename))
                        .is_ok_and(|m| m.is_file() && m.len() > 4 * 1024 * 1024)
                    {
                        reason = Some(if detail { "large" } else { "unread" })
                    }
                }
                let data = if let Some(why) = reason {
                    let mut v = hunks::whole(why, detail);
                    if why == "rename" && side == "staged" {
                        let stats = git(
                            &path,
                            &[
                                "--literal-pathspecs",
                                "diff",
                                "--cached",
                                "-M",
                                "--numstat",
                                "-z",
                                "--",
                                row["oldPath"].as_str().unwrap_or(""),
                                &filename,
                            ],
                        )
                        .await?;
                        let mut ns = stats.split('\t');
                        v["added"] =
                            json!(ns.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0));
                        v["removed"] =
                            json!(ns.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0))
                    }
                    v
                } else {
                    hunks::side(&path, &filename, side == "staged", detail).await?
                };
                row[side] = data;
            }
        }
        if detail {
            return Ok(api::ok(row));
        }
        files.push(row);
    }
    if detail {
        return Ok(api::ok(file_row(file, "..", false, false)));
    }
    branch["upstreamGone"] = json!(!branch["upstream"].is_null() && !compared);
    branch["hasRemote"] = json!(!git(&path, &["remote"]).await?.trim().is_empty());
    let last = last(&path, &branch["oid"]).await?;
    let stashes = git(
        &path,
        &["rev-list", "--walk-reflogs", "--count", "refs/stash"],
    )
    .await
    .unwrap_or_default()
    .trim()
    .parse::<usize>()
    .unwrap_or(0);
    Ok(api::ok(
        json!({"branch":branch,"operation":operation::current(&path).await,"files":files,"stashes":stashes,"lastCommit":last,"truncated":truncated}),
    ))
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/git/changes", get(review))
        .route("/api/project/{name}/git/changes/file", get(review))
}

/// A file whose name starts with `-` is an ordinary file. One of them used to make the whole
/// Source Control list answer 400 `Invalid file path: "-.png"`, because the name was refused
/// before git ever saw it. Git is still never allowed to read the name as an option: every call
/// puts it after `--` and under `--literal-pathspecs`, which these cases check with a name
/// (`--output=x`) that would otherwise write a file.
#[cfg(test)]
mod dash_named_files {
    use super::*;
    use axum::http::Uri;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";

    fn run_git(repo: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            // A global signing or hook config on the machine running the suite must not decide this test.
            .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A repository with a committed `-tracked`, then: `-tracked` edited, `--staged` staged,
    /// `-.png` and `--output=x` untracked.
    fn setup() -> (tempfile::TempDir, Server, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("-tracked"), "one\n").unwrap();
        run_git(&repo, &["add", "--", "-tracked"]);
        run_git(&repo, &["commit", "-qm", "base"]);
        std::fs::write(repo.join("-tracked"), "two\n").unwrap();
        std::fs::write(repo.join("--staged"), "s\n").unwrap();
        run_git(&repo, &["add", "--", "--staged"]);
        std::fs::write(repo.join("-.png"), PNG).unwrap();
        std::fs::write(repo.join("--output=x"), "hello\n").unwrap();
        let server = crate::test_server(&home);
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute(
                "INSERT INTO projects(name,path,sort_order) VALUES('demo',?,0)",
                [repo.to_str().unwrap()],
            )
            .unwrap();
        }
        (dir, server, repo)
    }

    /// `api::ok` wraps the answer as `{"ok":true,"data":…}`; the tests read the data.
    fn data(reply: axum::Json<Value>) -> Value {
        assert_eq!(reply.0["ok"], true, "{}", reply.0);
        reply.0["data"].clone()
    }

    fn q(pairs: &[(&str, &str)]) -> Params {
        pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }
    fn at(path: &str) -> OriginalUri {
        OriginalUri(Uri::try_from(path).unwrap())
    }

    #[tokio::test]
    async fn source_control_lists_files_named_with_a_leading_dash() {
        let (_dir, s, repo) = setup();
        let list = review(
            State(s.clone()),
            Path("demo".into()),
            Query(q(&[])),
            at("/api/project/demo/git/changes"),
        )
        .await
        .map(data)
        .unwrap();
        let files = list["files"].as_array().unwrap();
        let row = |name: &str| {
            files.iter().find(|f| f["path"] == name).unwrap_or_else(|| panic!("no row for {name}"))
        };
        assert_eq!(row("-tracked")["unstaged"]["added"], 1);
        assert_eq!(row("-tracked")["unstaged"]["removed"], 1);
        assert_eq!(row("--staged")["staged"]["added"], 1);
        assert_eq!(row("--output=x")["unstaged"]["added"], 1);
        assert_eq!(row("-.png")["unstaged"]["whole"], "binary");
        // `--output=x` read as an option would have written a file called `x`.
        assert!(!repo.join("x").exists());

        for name in ["-tracked", "--output=x", "-.png"] {
            let one = review(
                State(s.clone()),
                Path("demo".into()),
                Query(q(&[("path", name)])),
                at("/api/project/demo/git/changes/file"),
            )
            .await
            .map(data)
            .unwrap();
            assert_eq!(one["path"], name);
        }
        let detail = review(
            State(s),
            Path("demo".into()),
            Query(q(&[("path", "--output=x")])),
            at("/api/project/demo/git/changes/file"),
        )
        .await
        .map(data)
        .unwrap();
        assert_eq!(detail["unstaged"]["hunks"][0]["lines"][0]["text"], "hello");
        assert!(!repo.join("x").exists());
    }

    #[tokio::test]
    async fn hunks_blame_diff_and_the_editor_baseline_take_a_leading_dash() {
        let (_dir, s, repo) = setup();
        let p = |name: &str| q(&[("path", name)]);
        let hunks = super::super::hunks::list(State(s.clone()), Path("demo".into()), Query(p("--output=x")))
            .await
            .map(data)
            .unwrap();
        assert_eq!(hunks["hunks"][0]["lines"][0]["text"], "hello");

        let base = super::super::blob::index_base(State(s.clone()), Path("demo".into()), Query(p("-tracked")))
            .await
            .map(data)
            .unwrap();
        assert_eq!((base["state"].as_str(), base["content"].as_str()), (Some("ok"), Some("one\n")));
        let base = super::super::blob::index_base(State(s.clone()), Path("demo".into()), Query(p("-.png")))
            .await
            .map(data)
            .unwrap();
        assert_eq!(base, json!({"state":"none","reason":"untracked"}));

        let blame = super::super::blame::blame(State(s.clone()), Path("demo".into()), Query(p("-tracked"))).await;
        assert!(blame.is_ok(), "{:?}", blame.err().map(|e| e.1));

        let f = |name: &str| q(&[("file", name)]);
        let diff = super::super::blob::file_diff(State(s.clone()), Path("demo".into()), Query(f("--output=x")))
            .await
            .map(data)
            .unwrap();
        assert!(diff["diff"].as_str().unwrap().contains("+hello"));
        let full = super::super::blob::full(State(s.clone()), Path("demo".into()), Query(f("-tracked")))
            .await
            .map(data)
            .unwrap();
        assert_eq!((full["original"].as_str(), full["modified"].as_str()), (Some("one\n"), Some("two\n")));
        assert!(!repo.join("x").exists());
    }

    #[test]
    fn a_path_still_may_not_be_absolute_hold_a_control_character_or_leave_the_repository() {
        use super::super::hunks::check_path;
        for ok in ["-.png", "--output=x", "-", "a/-b", "./-x"] {
            assert!(check_path(ok).is_ok(), "{ok}");
        }
        for refused in ["", "/etc/passwd", "a\nb", "a\0b", "../x", "a/../../x", "-/../../x"] {
            assert!(check_path(refused).is_err(), "{refused:?}");
        }
    }
}
