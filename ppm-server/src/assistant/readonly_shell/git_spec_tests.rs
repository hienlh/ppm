//! `git` commands that look like reads but write a file, start a program or read outside the
//! repository, and the everyday reads that must go on without asking.
use super::{classify_bash_command, classify_bash_command_smart, ShellVerdict, UNJUDGED_SYNTAX};
use crate::assistant::{
    private_paths::Places,
    tool_policy::{InstallRoot, PolicyContext},
};
use std::{collections::HashMap, path::PathBuf};

type Classify = fn(&str, &PolicyContext) -> ShellVerdict;

const ASSISTANT: Classify = classify_bash_command;
const SMART: Classify = classify_bash_command_smart;

/// A repository inside a project, vouched for as the working directory.
fn repository() -> (tempfile::TempDir, PolicyContext) {
    let tmp = tempfile::tempdir().unwrap();
    let canonical = tmp.path().canonicalize().unwrap();
    // Windows canonicalises to `\\?\C:\…`, which no command line names.
    let text = canonical.to_str().unwrap();
    let home = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)).join("home");
    let proj = home.join("work").join("app");
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    let ctx = PolicyContext {
        granted_files: Vec::new(),
        cwd: Some(proj.clone()),
        project_roots: vec![proj],
        places: Places {
            ppm_dir: home.join(".ppm"),
            backups: vec![home.join(".ppm-backups")],
            home,
            env: HashMap::new(),
        },
        install_root: InstallRoot::None,
        platform: None,
    };
    (tmp, ctx)
}

/// Lists every command that got the wrong verdict, so one run shows them all.
#[track_caller]
fn assert_readonly(classify: Classify, commands: &[&str]) {
    let (_tmp, ctx) = repository();
    let wrong: Vec<_> = commands
        .iter()
        .map(|command| (command, classify(command, &ctx)))
        .filter(|(_, verdict)| verdict.is_ask())
        .collect();
    assert!(wrong.is_empty(), "expected read-only:\n{wrong:#?}");
}

/// Also refuses a command that asks only because of its shell syntax: it would prove nothing about
/// `git`.
#[track_caller]
fn assert_asks(classify: Classify, commands: &[&str]) {
    let (_tmp, ctx) = repository();
    let wrong: Vec<_> = commands
        .iter()
        .map(|command| (command, classify(command, &ctx)))
        .filter(|(_, verdict)| !verdict.is_ask() || *verdict == ShellVerdict::ask(UNJUDGED_SYNTAX))
        .collect();
    assert!(wrong.is_empty(), "expected to ask about git:\n{wrong:#?}");
}

#[test]
fn smart_asks_before_git_writes_a_file() {
    assert_asks(SMART, &[
        "git rev-list --output=made HEAD",
        "git rev-list '--output=made' HEAD",
        r#"git rev-list "--output=made" HEAD"#,
        "git rev-list --output='made' HEAD",
        r#"git rev-list --out"put=made" HEAD"#,
        "git rev-list --'output'=made HEAD",
        "git rev-list --output made HEAD",
        "git rev-list HEAD --output=made",
        "git rev-list -n 1 --output=made HEAD",
        "git rev-list --count --output=/tmp/made HEAD",
        "git --no-pager rev-list --output=made HEAD",
        "git status; git rev-list --output=made HEAD",
        // `--format` and `--pretty` take no separate word, so git reads the next one as an option.
        "git rev-list --format '--output=made%x' HEAD",
        "git rev-list --pretty '--output=made%x' HEAD",
        // Shortened, as git accepts in many of its subcommands.
        "git rev-list --outp=made HEAD",
    ]);
}

#[test]
fn smart_asks_before_git_starts_a_program() {
    assert_asks(SMART, &[
        "git grep -O vim foo",
        "git grep -Ovim foo",
        "git grep --open-files-in-pager=vim foo",
        "git grep --open=vim foo",
        "git grep --ope=vim foo",
        "git grep '--open=vim' foo",
        r#"git grep "--open=vim" foo"#,
        "git grep -iOvim foo",
        "git grep -nOvim foo",
        "git grep '-iOvim' foo",
        "git grep --textconv foo",
        "git grep --textc foo",
        "git grep --ext-grep foo",
        "git cat-file --textconv HEAD:a.txt",
        "git cat-file --textc HEAD:a.txt",
        "git cat-file --filters HEAD:a.txt",
        "git cat-file --filt HEAD:a.txt",
        "git cat-file --batch --textconv",
        "git cat-file --batch-command",
    ]);
}

#[test]
fn smart_asks_before_git_runs_gpg() {
    assert_asks(SMART, &[
        "git rev-list '--format=%G?' HEAD",
        "git rev-list '--format=%H %G?' HEAD",
        "git rev-list '--pretty=format:%GS' HEAD",
        "git rev-list '--format=%-G?' HEAD",
        "git rev-list --show-signature --pretty HEAD",
        // A format named in the git config may hold any placeholder.
        "git rev-list --pretty=mine HEAD",
        "git rev-list --format=mine HEAD",
        "git for-each-ref '--format=%(signature)'",
        "git for-each-ref '--format=%(signature:grade)'",
        "git for-each-ref --format '%(*signature:grade)'",
        "git for-each-ref '--form=%(signature)'",
        "git for-each-ref '--format=%(if)%(signature)%(then)y%(end)'",
        "git for-each-ref --sort=signature",
        "git for-each-ref --sort=-signature:grade",
        "git for-each-ref '--sort=*signature'",
        "git tag -l '--format=%(*signature)'",
        "git tag -l '--sort=*signature'",
        "git tag -l --sort signature",
    ]);
}

#[test]
fn smart_asks_before_git_reads_outside_the_repository() {
    assert_asks(SMART, &[
        "git grep foo -- ../other",
        "git grep foo /etc/passwd",
        "git grep -e foo ../other",
        "git grep -e foo -- src ../other",
        "git grep --no-index foo",
        "git grep --no-index foo ../other",
        "git grep --no-ind foo",
        "git grep -f ../patterns",
        "git grep -f/etc/passwd",
        "git grep --file=../patterns",
        "git grep --recurse-submodules foo",
        "git ls-tree HEAD ../other",
        "git rev-list HEAD -- ../other",
        "git cat-file --batch-check --follow-symlinks",
        // Fetching a local folder copies another repository's commits into this one.
        "git fetch ../other",
        "git fetch /srv/other main",
        "git fetch ~/other",
        "git fetch --multiple origin ../other",
    ]);
}

#[test]
fn smart_asks_before_a_tag_is_made_moved_or_deleted() {
    assert_asks(SMART, &[
        "git tag",
        "git tag v1",
        "git tag -d v1",
        "git tag -l -d v1",
        "git tag -ld v1",
        "git tag -dl v1",
        "git tag -l -- -d",
        "git tag --del v1",
        "git tag -l --del v1",
        "git tag --forc v1",
        "git tag -l --forc v1",
        "git tag -l --mes=x v1",
        "git tag -l --edit v1",
        "git tag -l --cleanup=verbatim v1",
        "git tag -l --trailer=a:b v1",
        "git tag -i v1",
        "git tag --sort=refname v1",
        "git tag --no-list v1",
        "git tag -l --no-list v1",
        // The listing option here is another option's value.
        "git tag --sort -l v1",
    ]);
}

#[test]
fn smart_asks_about_an_option_it_does_not_know() {
    assert_asks(SMART, &[
        "git grep --unknown foo",
        "git merge-base --unknown A B",
        "git rev-list --unknown HEAD",
        "git rev-list --stdin",
        "git ls-tree --unknown HEAD",
        "git describe --unknown",
        "git show-ref --unknown",
        "git show-ref --exclude-existing",
        "git for-each-ref --unknown",
        "git for-each-ref --stdin",
        "git cat-file --unknown X",
        "git name-rev --unknown HEAD",
        "git name-rev --annotate-stdin",
        "git tag -l --unknown",
        // Git takes these shortened; only the full names are known here.
        "git grep --ignore foo",
        "git merge-base --is-anc A B",
        "git for-each-ref --coun=5",
    ]);
}

#[test]
fn smart_still_runs_everyday_reads() {
    assert_readonly(SMART, &[
        "git grep foo",
        "git grep -n foo -- src",
        "git grep -in foo",
        "git grep -rn -A3 -B 2 foo src/web",
        "git grep -5 foo",
        r"git grep -nE '(a|b)\.\./c' -- src '*.ts'",
        "git grep -n '/api/users' -- src",
        "git grep -l -e foo --and -e bar HEAD -- src",
        "git grep -c foo origin/main -- docs",
        "git grep --cached -w --heading --break foo",
        "git merge-base A B",
        "git merge-base main HEAD",
        "git merge-base --is-ancestor A B",
        "git merge-base --fork-point origin/main HEAD",
        "git rev-list --count A..B",
        "git rev-list --count HEAD",
        "git rev-list --left-right --count origin/main...HEAD",
        "git rev-list -n 1 HEAD",
        "git rev-list -5 HEAD '^origin/main'",
        "git rev-list --max-count=1 --no-merges HEAD -- src",
        "git rev-list --all --objects",
        "git rev-list --format=%s --no-commit-header HEAD",
        "git rev-list --pretty=oneline --since=yesterday HEAD",
        "git ls-tree HEAD",
        "git ls-tree -r --name-only HEAD src",
        "git ls-tree -l HEAD:src",
        "git describe",
        "git describe --tags --abbrev=0",
        "git describe --tags --always --dirty",
        "git describe --match 'v*' HEAD",
        "git show-ref",
        "git show-ref --heads",
        "git show-ref --verify --quiet refs/heads/main",
        "git show-ref --hash=8 main",
        "git for-each-ref",
        "git for-each-ref refs/heads/",
        "git for-each-ref --sort=-committerdate --count=5 '--format=%(refname:short) %(contents:subject)' refs/heads",
        "git for-each-ref --merged main",
        "git for-each-ref '--format=%(contents:signature)' refs/tags",
        "git cat-file -p X",
        "git cat-file -p HEAD:src/a.rs",
        "git cat-file -t HEAD",
        "git cat-file -s HEAD:a.txt",
        "git cat-file -e HEAD",
        "git cat-file commit HEAD",
        "git cat-file --batch-all-objects --batch-check",
        "git name-rev HEAD",
        "git name-rev --name-only --tags HEAD",
        "git tag -l",
        "git tag -l 'v*'",
        "git tag --list 'v*' --sort=-v:refname",
        "git tag -l -n1",
        "git tag -l --contains HEAD",
        "git tag -l --merged main '--format=%(refname:short)'",
        "git fetch",
        "git fetch --prune origin",
        "git fetch origin feature/x pull/12/head",
    ]);
}

#[test]
fn both_checks_ask_before_a_log_writes_a_file() {
    for classify in [ASSISTANT, SMART] {
        assert_asks(classify, &[
            "git log --output=made HEAD",
            "git log --format '--output=made%x' HEAD",
            "git show --format '--output=made%x' HEAD",
            "git log --pretty '--output=made%x' HEAD",
            "git shortlog --format '--output=made%x' HEAD",
            "git log --format --stat HEAD",
        ]);
    }
}

/// Git does not know these joined options, goes on to the next word and writes the file.
#[test]
fn both_checks_ask_when_an_option_stands_as_another_options_value() {
    for classify in [ASSISTANT, SMART] {
        assert_asks(classify, &[
            "git log -iS --output=made HEAD",
            "git log -EG --output=made HEAD",
            "git log -pL --output=made HEAD",
            "git show -wL --output=made HEAD",
            "git show -FS --output=made HEAD",
            "git blame -ML --output=made a.txt",
            "git blame -CL --output=made -- a.txt",
            "git log --grep --output=made HEAD",
            "git log -iS --show-signature HEAD",
            "git shortlog --since -- --output=made HEAD",
        ]);
    }
    assert_asks(SMART, &["git rev-list -in --output=made HEAD", "git rev-list --grep --output=made HEAD"]);
}

/// `git blame -- <file> <revision>` is an old form that still works: git moves the word after the file
/// to the front and reads it as an option.
#[test]
fn both_checks_ask_about_an_option_after_the_double_dash() {
    for classify in [ASSISTANT, SMART] {
        assert_asks(classify, &[
            "git blame -- a.txt --output=made",
            "git blame -s -- a.txt --output=C:/made",
            "git --no-pager blame -L1,1 -- a.txt --output=made",
            "git log -- a.txt --output=made",
            "git diff -- a.txt --output=made",
        ]);
    }
    assert_asks(SMART, &["git grep foo -- --output=made", "git rev-list HEAD -- --output=made"]);
    // The pattern of a `git grep` may start with a dash.
    assert_readonly(SMART, &["git grep -n -- --output src"]);
}

/// `tag <name>` means `refs/tags/<name>:refs/tags/<name>`: with `--prune` (or `fetch.prune`) it deletes
/// the local tags the remote does not have.
#[test]
fn smart_asks_before_a_fetch_that_writes_local_tags() {
    assert_asks(SMART, &[
        "git fetch --prune origin tag '*'",
        "git fetch -p origin tag 'keep*'",
        "git fetch origin tag v1",
    ]);
    assert_readonly(SMART, &["git fetch --prune --tags origin", "git fetch origin main"]);
}

#[test]
fn both_checks_ask_before_git_runs_gpg() {
    for classify in [ASSISTANT, SMART] {
        assert_asks(classify, &[
            "git log '--format=%G?'",
            "git log '--format=%-G?'",
            "git log '--format=%+GS'",
            "git log '--format=% G?'",
            "git show '--pretty=format:%-GK' HEAD",
            "git shortlog '--format=%+G?' HEAD",
            "git shortlog -s '--group=format:%G?' HEAD",
            "git shortlog -s --group '%G?' HEAD",
            "git shortlog -s '--group=%-G?' HEAD",
            "git branch '--format=%(signature)'",
            "git branch '--format=%(*signature:grade)'",
            "git branch --sort=signature",
            "git branch --sort -signature:grade",
            "git tag -l '--format=%(*signature)'",
            "git tag -l '--sort=*signature'",
        ]);
    }
}

#[test]
fn both_checks_still_run_everyday_logs_and_listings() {
    for classify in [ASSISTANT, SMART] {
        assert_readonly(classify, &[
            "git status --short",
            "git log --oneline -5",
            "git log '--format=%h %an %s' -n 3",
            "git log --pretty=format:%H --since yesterday -- src",
            "git log --format=fuller --grep fix",
            "git log --grep=-x -S-y -n -1 --since -1.week",
            "git log -i -S foo -- src",
            "git blame -L 1,5 HEAD -- a.txt",
            "git blame -- a.txt",
            "git show --format=%b HEAD",
            "git diff main HEAD -- src",
            "git shortlog -sn HEAD",
            "git shortlog -s --group=author HEAD",
            "git shortlog -s --group=trailer:co-authored-by HEAD",
            "git shortlog -s --group=format:%an HEAD",
            "git branch --sort=-committerdate '--format=%(refname:short)'",
            "git branch -a --contains HEAD --list",
            "git tag -l 'v*' --sort -creatordate",
        ]);
    }
}
