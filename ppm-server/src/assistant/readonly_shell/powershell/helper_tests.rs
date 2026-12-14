//! The long-lived parser helper against fake PowerShells that speak its protocol, and the pure
//! parts (which PowerShell, request framing). Port of the injectable-spawner cases of
//! `powershell-helper.windows.test.ts`; the real parser is exercised on Windows only.

use super::{
    ast::PsParseReply,
    helper::{encode_ast_request, find_powershell_executable, parse_reply_line, HelperOptions, PowerShellAstHelper},
    PsParser,
};
use base64::Engine as _;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[test]
fn a_request_carries_the_script_as_base64_of_utf16_on_one_line() {
    let line = encode_ast_request(7, "Get-Date\n'héllo 😀'");
    assert!(line.ends_with('\n'));
    assert_eq!(line.matches('\n').count(), 1);
    let (id, b64) = line.trim_end().split_once(' ').unwrap();
    assert_eq!(id, "7");
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(String::from_utf16(&units).unwrap(), "Get-Date\n'héllo 😀'");
}

#[test]
fn only_a_json_object_is_a_reply_line() {
    assert!(parse_reply_line(r#"{"id":"1","ok":true}"#).is_some());
    for line in ["[1]", "\"x\"", "not json", "", "{"] {
        assert!(parse_reply_line(line).is_none(), "{line}");
    }
}

#[test]
fn windows_prefers_powershell_7_then_preview_then_windows_powershell() {
    let env = |key: &str| match key {
        "ProgramFiles" => Some(r"D:\PF".to_owned()),
        "SystemRoot" => Some(r"E:\Win".to_owned()),
        _ => None,
    };
    let pf = PathBuf::from(r"D:\PF");
    let seven = pf.join("PowerShell").join("7").join("pwsh.exe");
    let preview = pf.join("PowerShell").join("7-preview").join("pwsh.exe");
    let legacy = PathBuf::from(r"E:\Win").join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    let only = |wanted: Vec<PathBuf>| move |p: &Path| wanted.iter().any(|w| w == p);
    assert_eq!(find_powershell_executable(&env, "win32", &only(vec![seven.clone(), legacy.clone()])), Some(seven));
    assert_eq!(find_powershell_executable(&env, "win32", &only(vec![preview.clone(), legacy.clone()])), Some(preview));
    assert_eq!(find_powershell_executable(&env, "win32", &only(vec![legacy.clone()])), Some(legacy));
    assert_eq!(find_powershell_executable(&env, "win32", &only(vec![])), None);
}

#[test]
fn a_helper_with_no_powershell_answers_a_failed_parse_without_starting_anything() {
    let helper = PowerShellAstHelper::new(HelperOptions { executable: Box::new(|| None), ..HelperOptions::default() });
    assert_eq!(helper.parse("Get-Date"), PsParseReply::err("no PowerShell is installed"));
    assert_eq!(helper.child_pid(), None);
}

#[cfg(unix)]
mod with_fake_powershell {
    use super::*;
    use crate::test_fakes::write_fake;

    /// A stand-in for the helper script: greets, then answers each request with a tiny tree that
    /// carries the decoded script back, behaving as `mode` says.
    fn fake(dir: &Path, mode: &str) -> PathBuf {
        let path = dir.join(format!("fake-pwsh-{mode}"));
        let source = format!(
            r#"#!/usr/bin/env python3
import sys, json, base64
mode = "{mode}"
if mode != "silent":
    print(json.dumps({{"ready": True, "ps": "7.4.0"}}), flush=True)
for line in sys.stdin:
    line = line.strip()
    if not line or mode == "silent":
        continue
    rid, b64 = line.split(" ", 1)
    script = base64.b64decode(b64).decode("utf-16-le")
    if mode == "hang":
        continue
    if mode == "garbage":
        print("not a reply", flush=True)
        continue
    if mode == "crash":
        sys.exit(3)
    if mode == "deep":
        print('{{"id":"' + rid + '","ok":true,"count":1,"ast":' + '[' * 200 + ']' * 200 + '}}', flush=True)
        continue
    if mode == "stale":
        print(json.dumps({{"id": "999", "ok": False, "error": "stale"}}), flush=True)
    ast = {{"t": "ScriptBlockAst", "Script": script}}
    print(json.dumps({{"id": rid, "ok": True, "count": 1, "ast": ast}}), flush=True)
"#
        );
        write_fake(&path, &source);
        path
    }

    fn helper(exe: PathBuf, request_timeout: Duration) -> PowerShellAstHelper {
        PowerShellAstHelper::new(HelperOptions {
            executable: Box::new(move || Some(exe.clone())),
            leading_args: Vec::new(),
            request_timeout,
            start_timeout: Duration::from_secs(10),
            max_restarts: 3,
            backoff_base: Duration::ZERO,
        })
    }

    fn script_of(reply: &PsParseReply) -> &str {
        match reply {
            PsParseReply::Ok { ast, .. } => ast["Script"].as_str().unwrap(),
            PsParseReply::Err(e) => panic!("expected a tree, got {e}"),
        }
    }

    #[test]
    fn one_child_answers_every_request_and_carries_any_text_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(fake(dir.path(), "ok"), Duration::from_secs(8));
        let first = helper.parse("Get-Date");
        assert_eq!(script_of(&first), "Get-Date");
        let pid = helper.child_pid();
        assert!(pid.is_some());
        let text = "'héllo 😀'\n\"two\" `lines`";
        assert_eq!(script_of(&helper.parse(text)), text);
        assert_eq!(helper.child_pid(), pid, "the same child serves every request");
        if let PsParseReply::Ok { ps_version, .. } = first {
            assert_eq!(ps_version, "7.4.0");
        }
        helper.stop();
        assert_eq!(helper.child_pid(), None);
    }

    #[test]
    fn a_reply_to_an_earlier_request_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(fake(dir.path(), "stale"), Duration::from_secs(8));
        assert_eq!(script_of(&helper.parse("Get-Date")), "Get-Date");
        helper.stop();
    }

    #[test]
    fn a_reply_too_deep_to_read_fails_only_that_request() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(fake(dir.path(), "deep"), Duration::from_secs(8));
        assert_eq!(helper.parse("Get-Date"), PsParseReply::err("PowerShell's tree for the script could not be read"));
        let pid = helper.child_pid();
        assert!(pid.is_some(), "the helper is kept");
        assert_eq!(helper.parse("Get-Date"), PsParseReply::err("PowerShell's tree for the script could not be read"));
        assert_eq!(helper.child_pid(), pid);
        assert!(!helper.is_disabled());
        helper.stop();
    }

    #[test]
    fn a_hung_request_fails_in_time_and_kills_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(fake(dir.path(), "hang"), Duration::from_secs(3));
        let started = Instant::now();
        let reply = helper.parse("Get-Date");
        assert_eq!(reply, PsParseReply::err("a parse took longer than 3000 ms"));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(helper.child_pid(), None, "the hung child is killed");
    }

    #[test]
    fn garbage_crashes_and_silence_fail_closed_and_the_helper_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let garbage = helper(fake(dir.path(), "garbage"), Duration::from_secs(8));
        assert_eq!(garbage.parse("Get-Date"), PsParseReply::err("PowerShell wrote a line that is not a reply"));

        let crash = helper(fake(dir.path(), "crash"), Duration::from_secs(8));
        let reply = crash.parse("Get-Date");
        assert!(matches!(reply, PsParseReply::Err(ref e) if e.contains("closed") || e.contains("exited")), "{reply:?}");

        let silent = helper(fake(dir.path(), "silent"), Duration::from_millis(400));
        let reply = silent.parse("Get-Date");
        assert!(matches!(reply, PsParseReply::Err(ref e) if e.contains("did not answer")), "{reply:?}");
        assert!(silent.child_pid().is_some(), "a slow start is left to finish for the next request");

        // Three failures (max_restarts) and the helper stops trying for good.
        for _ in 0..3 {
            let _ = garbage.parse("Get-Date");
        }
        assert!(garbage.is_disabled());
        assert_eq!(garbage.parse("Get-Date"), PsParseReply::err("the PowerShell parser was given up on after repeated failures"));
        silent.stop();
    }

    #[test]
    fn a_failure_holds_off_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let exe = fake(dir.path(), "garbage");
        let helper = PowerShellAstHelper::new(HelperOptions {
            executable: Box::new(move || Some(exe.clone())),
            backoff_base: Duration::from_secs(60),
            ..HelperOptions::default()
        });
        let _ = helper.parse("Get-Date");
        assert_eq!(helper.parse("Get-Date"), PsParseReply::err("the PowerShell parser is waiting to restart after a failure"));
    }
}
