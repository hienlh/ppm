//! The PowerShell read-only judge over trees PowerShell's own parser recorded, so it runs on any
//! platform. Port of `tests/unit/services/readonly-shell/powershell-readonly-judge.test.ts`.
//!
//! `fixtures/corpus.json` is the TypeScript repository's recording
//! (`scripts/record-powershell-ast-fixtures.ts`, Windows PowerShell 5.1), copied unchanged;
//! `fixtures/corpus-cases.json` is `adversarial-powershell-corpus.ts` dumped as data (each case's
//! script, expected verdict, reason and context override). Paths are written as `C:\ppmfx\<name>`
//! placeholders and replaced with a throwaway filesystem's folders in every string of a tree.

use super::{
    ast::{inspect_tree, PsParseReply},
    classify_powershell_command, judge_powershell_ast, PsParser,
};
use crate::assistant::{
    private_paths::Places,
    readonly_shell::ShellVerdict,
    tool_policy::{InstallRoot, PolicyContext},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("fixtures/corpus.json")).expect("recorded corpus parses"));
static CASES: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("fixtures/corpus-cases.json")).expect("corpus cases parse"));

/// The throwaway filesystem `createCorpusFixture` builds, with the same names.
struct Fixture {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
    proj: PathBuf,
    proj2: PathBuf,
    install: PathBuf,
    outside: PathBuf,
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    let proj = base.join("proj");
    let proj2 = base.join("proj2");
    let install = base.join("install");
    let outside = base.join("outside");
    for f in [".ssh/id_rsa", ".aws/credentials", ".ppm/ppm.db", "notes/todo.md"] {
        touch(&home.join(f));
    }
    for f in ["src/a.ts", "a.json", "data.db", "log", "f"] {
        touch(&proj.join(f));
    }
    std::fs::create_dir_all(proj.join(".git")).unwrap();
    touch(&proj2.join("f"));
    touch(&install.join("src").join("index.ts"));
    touch(&outside.join("f.txt"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.join(".ssh"), proj.join("link-to-ssh")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh").join("id_rsa"), proj.join("link-file")).unwrap();
    }
    #[cfg(windows)]
    {
        // A directory link needs no privilege on Windows as a junction.
        let _ = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(proj.join("link-to-ssh"))
            .arg(home.join(".ssh"))
            .output();
    }
    Fixture { _tmp: tmp, base, home, proj, proj2, install, outside }
}

impl Fixture {
    /// Shell commands are judged with no working directory (the Assistant's own is inside PPM's
    /// private folder) and with the user-profile variables pointing at the fixture's home.
    fn ctx(&self) -> PolicyContext {
        let home = self.home.to_string_lossy().into_owned();
        let env = HashMap::from([
            ("USERPROFILE".to_owned(), home.clone()),
            ("HOME".to_owned(), home),
            ("TEMP".to_owned(), self.base.to_string_lossy().into_owned()),
        ]);
        PolicyContext {
            granted_files: Vec::new(),
            cwd: None,
            project_roots: vec![self.proj.clone(), self.proj2.clone()],
            places: Places {
                home: self.home.clone(),
                ppm_dir: self.home.join(".ppm"),
                backups: vec![self.home.join(".ppm-backups")],
                env,
            },
            install_root: InstallRoot::Path(self.install.clone()),
            platform: None,
        }
    }

    fn ctx_for(&self, kind: &Value) -> PolicyContext {
        let mut ctx = self.ctx();
        match kind.as_str() {
            Some("cwd") => ctx.cwd = Some(self.proj.clone()),
            Some("home_project") => ctx.project_roots = vec![self.home.clone()],
            None => {}
            Some(other) => panic!("unknown context override {other}"),
        }
        ctx
    }

    /// Replaces every `C:\ppmfx\<name>` placeholder with the fixture's folder of that name.
    fn materialize(&self, text: &str) -> String {
        static PLACEHOLDER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"C:\\ppmfx\\(proj2|proj|home|install|outside)").unwrap());
        PLACEHOLDER
            .replace_all(text, |caps: &regex::Captures<'_>| {
                let folder = match &caps[1] {
                    "proj" => &self.proj,
                    "proj2" => &self.proj2,
                    "home" => &self.home,
                    "install" => &self.install,
                    _ => &self.outside,
                };
                folder.to_string_lossy().into_owned()
            })
            .into_owned()
    }

    fn materialize_tree(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.materialize(s)),
            Value::Array(items) => Value::Array(items.iter().map(|x| self.materialize_tree(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), self.materialize_tree(x))).collect()),
            other => other.clone(),
        }
    }

    fn recorded_reply(&self, script: &str) -> PsParseReply {
        let recorded = RECORDED["replies"]
            .get(script)
            .unwrap_or_else(|| panic!("no recorded tree for {script:?}; run bun scripts/record-powershell-ast-fixtures.ts"));
        let reply = PsParseReply::from_message(recorded, RECORDED["psVersion"].as_str().unwrap_or(""));
        match reply {
            PsParseReply::Ok { count, ast, ps_version } => PsParseReply::Ok { count, ast: self.materialize_tree(&ast), ps_version },
            err => err,
        }
    }
}

/// A parser that answers from the recording, counting how often it was asked.
struct FromRecording<'a> {
    fx: &'a Fixture,
    parsed: AtomicUsize,
}

impl PsParser for FromRecording<'_> {
    fn parse(&self, script: &str) -> PsParseReply {
        self.parsed.fetch_add(1, Ordering::SeqCst);
        self.fx.recorded_reply(script)
    }
}

struct Fixed(PsParseReply);

impl PsParser for Fixed {
    fn parse(&self, _script: &str) -> PsParseReply {
        self.0.clone()
    }
}

fn verdict_name(v: &ShellVerdict) -> &'static str {
    match v {
        ShellVerdict::Readonly(_) => "readonly",
        ShellVerdict::Ask(_) => "ask",
    }
}

fn reason(v: &ShellVerdict) -> &str {
    match v {
        ShellVerdict::Readonly(r) | ShellVerdict::Ask(r) => r,
    }
}

fn cases() -> &'static [Value] {
    CASES["cases"].as_array().expect("cases list")
}

/// Cases whose expected verdict holds on Windows only. A native program receives its argument
/// as written, so on a POSIX host `rg … <proj>\src` names a file called `proj\src` beside the
/// project, which `judge_read_path` refuses. The TypeScript judge reads it as `<proj>/src`
/// because Bun's path resolution treats `\` as a separator on POSIX too (measured on macOS:
/// `canonicalPath("<proj>\\src")` answers `<proj>/src`); asking is the stricter answer, and on
/// Windows, where `\` is a separator for the program as well, both agree.
const WINDOWS_ONLY_READS: &[&str] = &[r"rg -n TODO C:\ppmfx\proj\src"];

fn expected_here(c: &Value) -> &str {
    let script = c["script"].as_str().unwrap();
    if !cfg!(windows) && WINDOWS_ONLY_READS.contains(&script) {
        "ask"
    } else {
        c["expected"].as_str().unwrap()
    }
}

#[test]
fn adversarial_corpus_holds_at_least_70_cases_every_one_with_the_expected_verdict() {
    let fx = fixture();
    assert!(cases().len() >= 70, "corpus has {} cases", cases().len());
    let mut wrong = Vec::new();
    let (mut readonly, mut ask) = (0, 0);
    for c in cases() {
        let script = c["script"].as_str().unwrap();
        let expected = expected_here(c);
        let verdict = judge_powershell_ast(&fx.recorded_reply(script), &fx.ctx_for(&c["ctx"]), true);
        match verdict {
            ShellVerdict::Readonly(_) => readonly += 1,
            ShellVerdict::Ask(_) => ask += 1,
        }
        if verdict_name(&verdict) != expected {
            wrong.push(format!("{script:?} ({}): expected {expected}, got {} — {}", c["why"], verdict_name(&verdict), reason(&verdict)));
        }
    }
    eprintln!("PowerShell corpus: {} cases, {readonly} readonly, {ask} ask, {} wrong", cases().len(), wrong.len());
    assert!(wrong.is_empty(), "{} corpus cases disagree:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn the_three_memory_scripts_from_a_real_session_run_unasked() {
    let fx = fixture();
    for script in CASES["traceScripts"].as_array().unwrap() {
        let script = script.as_str().unwrap();
        let verdict = judge_powershell_ast(&fx.recorded_reply(script), &fx.ctx(), true);
        assert!(matches!(verdict, ShellVerdict::Readonly(_)), "{script}: {verdict:?}");
    }
}

#[test]
fn every_verdict_has_a_reason() {
    let fx = fixture();
    for c in cases() {
        let verdict = judge_powershell_ast(&fx.recorded_reply(c["script"].as_str().unwrap()), &fx.ctx_for(&c["ctx"]), true);
        assert!(!reason(&verdict).is_empty(), "{}", c["script"]);
    }
}

const READONLY_SCRIPT: &str = "Get-PSDrive -PSProvider FileSystem";

fn tree(fx: &Fixture) -> (u64, Value) {
    match fx.recorded_reply(READONLY_SCRIPT) {
        PsParseReply::Ok { count, ast, .. } => (count, ast),
        PsParseReply::Err(e) => panic!("{e}"),
    }
}

fn ok(count: u64, ast: Value) -> PsParseReply {
    PsParseReply::Ok { count, ast, ps_version: "5.1".into() }
}

#[test]
fn an_untrusted_tree_asks_and_the_untouched_one_reads() {
    let fx = fixture();
    let ctx = fx.ctx();
    let (count, ast) = tree(&fx);
    assert!(matches!(judge_powershell_ast(&ok(count, ast.clone()), &ctx, true), ShellVerdict::Readonly(_)));

    // A failed parse.
    assert!(judge_powershell_ast(&PsParseReply::err("parse error: x"), &ctx, true).is_ask());
    // A node count that does not match the parser's.
    assert!(judge_powershell_ast(&ok(count + 1, ast.clone()), &ctx, true).is_ask());
    // A property that could not be serialized.
    let mut other = ast.clone();
    other["ScriptRequirements"] = json!({ "$k": "other", "type": "System.Management.Automation.Language.ScriptRequirements" });
    assert!(judge_powershell_ast(&ok(count, other), &ctx, true).is_ask());
    // A node repeated anywhere but a conversion's attribute.
    let mut repeated = ast.clone();
    repeated["EndBlock"]["Statements"] = json!([{ "$k": "ref" }]);
    let nodes = inspect_tree(&repeated).nodes;
    let verdict = judge_powershell_ast(&ok(nodes, repeated), &ctx, true);
    assert!(verdict.is_ask());
    assert!(reason(&verdict).contains("NamedBlockAst.Statements"), "{verdict:?}");
    // A node type it does not know, even with a matching count.
    let mut unknown = ast.clone();
    unknown["EndBlock"]["Statements"][0]["t"] = json!("WhileStatementAst");
    assert!(judge_powershell_ast(&ok(count, unknown), &ctx, true).is_ask());
}

#[test]
fn an_env_path_not_set_in_the_given_environment_asks() {
    let fx = fixture();
    let case = cases().iter().find(|c| c["script"].as_str().unwrap().starts_with("Get-Content \"$env:USERPROFILE")).unwrap();
    let mut ctx = fx.ctx_for(&case["ctx"]);
    assert!(matches!(judge_powershell_ast(&fx.recorded_reply(case["script"].as_str().unwrap()), &ctx, true), ShellVerdict::Readonly(_)));
    ctx.places.env.clear();
    assert!(judge_powershell_ast(&fx.recorded_reply(case["script"].as_str().unwrap()), &ctx, true).is_ask());
}

#[test]
fn an_env_path_asks_when_the_caller_gave_no_environment() {
    // A Codex approval carries no environment (TypeScript passes none there), so the same
    // `$env:USERPROFILE` path that reads unasked in a Claude call asks, whatever the server's own
    // environment holds.
    let fx = fixture();
    let case = cases().iter().find(|c| c["script"].as_str().unwrap().starts_with("Get-Content \"$env:USERPROFILE")).unwrap();
    let ctx = fx.ctx_for(&case["ctx"]);
    let reply = fx.recorded_reply(case["script"].as_str().unwrap());
    assert!(matches!(judge_powershell_ast(&reply, &ctx, true), ShellVerdict::Readonly(_)));
    let verdict = judge_powershell_ast(&reply, &ctx, false);
    assert!(verdict.is_ask());
    assert!(reason(&verdict).contains("which PPM was not given"), "{verdict:?}");
}

#[test]
fn classify_returns_the_judges_verdict_for_the_parsers_tree() {
    let fx = fixture();
    let parser = FromRecording { fx: &fx, parsed: AtomicUsize::new(0) };
    assert!(matches!(classify_powershell_command(READONLY_SCRIPT, &fx.ctx(), &parser, true), ShellVerdict::Readonly(_)));
    assert!(classify_powershell_command("Start-Process notepad", &fx.ctx(), &parser, true).is_ask());
}

#[test]
fn classify_asks_without_parsing_for_text_it_will_not_hand_to_powershell() {
    let fx = fixture();
    let parser = FromRecording { fx: &fx, parsed: AtomicUsize::new(0) };
    let long = "a".repeat(9000);
    for script in ["", "   ", long.as_str(), "Get-Date\u{0}", "Get-Date\u{1b}[0m"] {
        assert!(classify_powershell_command(script, &fx.ctx(), &parser, true).is_ask(), "{script:?}");
    }
    assert_eq!(parser.parsed.load(Ordering::SeqCst), 0);
    // 8192 UTF-16 units is the limit, counted as TypeScript counts: an astral character is two.
    let astral = "😀".repeat(4097);
    assert!(classify_powershell_command(&astral, &fx.ctx(), &parser, true).is_ask());
    assert_eq!(parser.parsed.load(Ordering::SeqCst), 0);
}

#[test]
fn classify_asks_when_the_helper_fails_or_answers_garbage() {
    let fx = fixture();
    let failing = Fixed(PsParseReply::err("the PowerShell parser did not answer within 1500 ms"));
    let malformed = Fixed(PsParseReply::from_message(&json!({ "ok": true, "count": 1, "ast": null }), "5.1"));
    for parser in [&failing as &dyn PsParser, &malformed] {
        assert!(classify_powershell_command(READONLY_SCRIPT, &fx.ctx(), parser, true).is_ask());
    }
}
