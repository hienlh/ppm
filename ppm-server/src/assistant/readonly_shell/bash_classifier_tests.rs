//! Bash spellings a Windows chat writes every day (a double-quoted path with backslashes, `grep`'s
//! unquoted `--include=*.md`), and the look-alikes that must keep asking.
use super::{classify_bash_command, ShellVerdict, UNJUDGED_SYNTAX};
use crate::assistant::{
    private_paths::Places,
    tool_policy::{InstallRoot, PolicyContext},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    proj: PathBuf,
    ctx: PolicyContext,
}

/// A home with a project, a private `.ssh` and `.ppm`, and no vouched working directory (as every
/// Assistant shell call is judged).
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let canonical = tmp.path().canonicalize().unwrap();
    // Windows canonicalises to `\\?\C:\…`, which no command line names.
    let text = canonical.to_str().unwrap();
    let root = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text));
    let home = root.join("home");
    let proj = home.join("work").join("app");
    std::fs::create_dir_all(proj.join("plans")).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join(".ppm")).unwrap();
    std::fs::write(proj.join("plans").join("a.md"), "7137\n").unwrap();
    std::fs::write(home.join(".ssh").join("id_rsa"), "secret\n").unwrap();
    let ctx = PolicyContext {
        granted_files: Vec::new(),
        cwd: None,
        project_roots: vec![proj.clone()],
        places: Places {
            home: home.clone(),
            ppm_dir: home.join(".ppm"),
            backups: vec![home.join(".ppm-backups")],
            env: HashMap::new(),
        },
        install_root: InstallRoot::None,
        // `grep`'s options after its paths are only judged where getopt permutes them (not BSD).
        platform: Some(if cfg!(windows) { "win32" } else { "linux" }.into()),
    };
    Fixture { _tmp: tmp, home, proj, ctx }
}

fn show(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

#[track_caller]
fn assert_readonly(command: &str, ctx: &PolicyContext) {
    let verdict = classify_bash_command(command, ctx);
    assert!(matches!(verdict, ShellVerdict::Readonly(_)), "expected read-only: {command}\n{verdict:?}");
}

#[track_caller]
fn assert_asks(command: &str, ctx: &PolicyContext) {
    let verdict = classify_bash_command(command, ctx);
    assert!(verdict.is_ask(), "expected a card: {command}\n{verdict:?}");
}

/// The command as a chat on Windows sent it. Only Windows reads `D:\…` as an absolute path, so what
/// holds on every host is that its syntax is judged at all.
#[test]
fn windows_ls_then_grep_include_is_judged_past_its_syntax() {
    let mut f = fixture();
    f.ctx.project_roots = vec![PathBuf::from(r"D:\Projects\nxsys")];
    let command = r#"ls "D:\Projects\nxsys"; grep -E "umbrella-rate-calculator|7137" -rl "D:\Projects\nxsys\plans" --include=*.md | head -20"#;
    assert_ne!(classify_bash_command(command, &f.ctx), ShellVerdict::ask(UNJUDGED_SYNTAX));
}

#[test]
fn ls_then_grep_include_inside_a_project_is_readonly() {
    let f = fixture();
    let p = show(&f.proj);
    let plans = show(&f.proj.join("plans"));
    assert_readonly(
        &format!(r#"ls "{p}"; grep -E "umbrella-rate-calculator|7137" -rl "{plans}" --include=*.md | head -20"#),
        &f.ctx,
    );
    assert_readonly(&format!(r#"grep -rn --include=*.ts --include=*.tsx --exclude-dir=node_* "foo" "{p}""#), &f.ctx);
    assert_readonly(&format!(r#"grep -rn "\bfoo\.bar" "{p}""#), &f.ctx);
}

#[test]
fn private_and_outside_paths_still_ask_in_either_spelling() {
    let f = fixture();
    let (home, p) = (show(&f.home), show(&f.proj));
    let sep = std::path::MAIN_SEPARATOR;
    for bad in [
        format!(r#"ls "{home}""#),
        format!(r#"cat "{home}{sep}.ssh{sep}id_rsa""#),
        format!(r#"ls "{home}{sep}.ppm""#),
        format!(r#"cat "{p}{sep}..{sep}..{sep}.ssh{sep}id_rsa""#),
        format!(r#"grep -rl x "{home}" --include=*.md"#),
        format!(r#"grep -rl x "{home}{sep}.ssh" --include=*"#),
        format!(r#"grep -rl x "{p}{sep}..{sep}..{sep}.ppm" --include=*.md"#),
        r#"cat "C:\Windows\win.ini""#.to_owned(),
        r#"ls "\\server\share""#.to_owned(),
        // Single quotes take the doubled backslash past the lexer, to the path check.
        r"ls '\\server\share'".to_owned(),
        r#"ls "\\?\C:\Windows""#.to_owned(),
        r#"ls "..\secret""#.to_owned(),
    ] {
        assert_asks(&bad, &f.ctx);
    }
}

#[test]
fn double_quoted_escapes_and_expansions_still_ask() {
    let f = fixture();
    let p = show(&f.proj);
    for bad in [
        format!(r#"cat "{p}/\$x""#),
        format!(r#"cat "{p}/\`id\`""#),
        format!(r#"cat "{p}/a\\b""#),
        // The backslash escapes the quote, so the string runs on to the next one.
        format!(r#"ls "{p}\"; touch "x""#),
        format!(r#"ls "{p}\""#),
        format!(r#"cat "{p}/$HOME""#),
        format!(r#"cat "{p}/$(id)""#),
        format!(r#"cat "{p}/`id`""#),
        format!(r#"cat "{p}/a!b""#),
        // Outside quotes a backslash is always an escape.
        format!(r"cat {p}/a\ b"),
    ] {
        assert_eq!(classify_bash_command(&bad, &f.ctx), ShellVerdict::ask(UNJUDGED_SYNTAX), "{bad}");
    }
}

#[test]
fn an_unquoted_glob_asks_unless_it_is_a_grep_name_filter() {
    let f = fixture();
    let p = show(&f.proj).replace('\\', "/");
    for bad in [
        "ls *".to_owned(),
        format!("ls {p}/*"),
        format!("cat {p}/*.md"),
        format!("cat {p}/.*"),
        "ls ~/*".to_owned(),
        format!("grep x {p}/*.md"),
        format!("grep * {p}/a.md"),
        // The name before `=` is part of the glob, so it may expand into another option.
        format!("grep -r x {p} --in*=a.md"),
        format!("grep -r x {p} --*"),
        // After `--` the expanded names are files to read, in a directory nobody vouched for.
        format!("grep -r x {p} -- --include=*.md"),
        // Here the first name would be the pattern and every other one a file to read.
        format!("grep -r -- --include=*.md {p}"),
        // Taken as the value of the option before it: if it expands to nothing, that option takes
        // the next word instead.
        format!("grep -e --include=*.md {p}/a.md {p}/b.md"),
        format!("grep -re --include=*.md x {p}"),
        format!("grep -r x {p} --label=*.md"),
        format!("rg x {p} --glob=*.md"),
        format!("find {p} -name *.md"),
        format!("sort {p}/a.md --output=*.md"),
        // Other glob characters and brace expansion stay outside the grammar.
        format!("grep -r x {p} --include=?.md"),
        format!("grep -r x {p} --include=[ab].md"),
        format!("grep -r x {p} --include=*.{{ts,tsx}}"),
    ] {
        // The reason proves the glob itself was refused, not a path or an option beside it.
        assert_eq!(classify_bash_command(&bad, &f.ctx), ShellVerdict::ask(UNJUDGED_SYNTAX), "{bad}");
    }
}

#[test]
fn writes_beside_an_accepted_grep_still_ask() {
    let f = fixture();
    let p = show(&f.proj);
    let ok = format!(r#"grep -rl x "{p}" --include=*.md"#);
    assert_readonly(&ok, &f.ctx);
    for bad in [
        format!(r#"{ok} > "{p}/out.txt""#),
        format!(r#"{ok} >> "{p}/out.txt""#),
        format!("{ok} | xargs rm"),
        format!("{ok} | tee out.txt"),
        format!(r#"{ok}; rm "{p}/a.txt""#),
        format!("{ok} && echo $(id)"),
        format!("{ok} && echo `id`"),
        format!("{ok} &"),
        format!(r#"find "{p}" -name "*.md" -delete"#),
        format!(r#"find "{p}" -name "*.md" -exec rm {{}} +"#),
        // With no path, `grep -r` reads the working directory, which nobody vouched for.
        "grep -r x --include=*.md".to_owned(),
    ] {
        assert_asks(&bad, &f.ctx);
    }
}
