//! Keeps the 26/11 rules true in the code itself (security design D8): the spike never moves a
//! session to the console, never turns a display on or off or changes a display mode, never writes
//! the registry or its own service configuration while running, never starts another program
//! besides its own worker, and never logs off or shuts down the machine. It locks the console only
//! when a viewer asks (`lock`), from one function: the owner's decision of 02/12 (security design
//! D8), held by `the_lock_exception_is_one_call_in_one_function` and
//! `the_console_is_locked_only_when_a_viewer_sends_lock`.
//!
//! A second exception, approved by the owner 09/12 (card a185d048; ppm/204, security design D8): the relay may
//! bring the relay client's own session back to the console, from one function
//! (`bring_session_to_console` in `windows/console_reclaim.rs`), reached only from a viewer's sealed
//! `reclaim` after a fresh sign-in. Held by `the_reclaim_exception_is_one_call_in_one_function` and
//! `a_session_is_moved_to_the_console_only_when_a_viewer_sends_reclaim`.
//!
//! The scripts get the same treatment: registry writes only of `SoftwareSASGeneration`, only in the scripts that set or restore it
//! set or restored, start-mode changes only in the installers and `set-start-mode.ps1`, and service recovery
//! actions only for the real install (`-Real`, an owner decision), in one shared helper.

use std::fs;
use std::path::{Path, PathBuf};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files_under(dir: &Path, ext: &[&str], out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, ext, out);
        } else if path.extension().and_then(|e| e.to_str()).map(|e| ext.contains(&e)).unwrap_or(false) {
            out.push(path);
        }
    }
}

/// Things the running service and worker must never call or reference.
const FORBIDDEN_IN_RUNTIME: &[&str] = &[
    // moving sessions
    "tscon", "WTSConnectSession", "WinStationConnect", "WTSDisconnectSession", "WTSLogoffSession",
    // displays and desktops
    "ChangeDisplaySettings", "SetDisplayConfig", "DisplayConfig", "SwitchDesktop", "CreateDesktop",
    "SetupDiCallClassInstaller", "SetupDiChangeState", "CM_Enable_DevNode", "CM_Disable_DevNode", "pnputil", "devcon",
    // registry and service configuration
    "Win32_System_Registry", "RegSetValue", "RegSetKeyValue", "RegCreateKey", "RegDeleteKey", "RegDeleteValue",
    "RegOpenKey", "SHSetValue", "ChangeServiceConfig", "reg add", "reg.exe",
    // other programs
    "std::process::Command", "Command::new", "ShellExecute", "CreateProcessW", "WinExec", "powershell", "cmd.exe",
    // power and session state
    "ExitWindowsEx", "InitiateSystemShutdown", "LockWorkStation", "SetSuspendState",
];

#[test]
fn runtime_code_never_touches_sessions_displays_registry_or_other_programs() {
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    // Pages the exe embeds, when there are any (the viewer is now a separate signed package).
    if crate_dir().join("assets").is_dir() {
        files_under(&crate_dir().join("assets"), &["html", "js"], &mut files);
    }
    files.push(crate_dir().join("Cargo.toml"));
    assert!(files.len() > 20, "expected the whole crate, found {} files", files.len());
    let mut hits = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap().to_ascii_lowercase();
        // The launcher starts the installed core; `the_launcher_starts_only_an_installed_core` holds it to that.
        let is_launcher = file.ends_with("src/windows/launcher.rs") || file.ends_with("src\\windows\\launcher.rs");
        // The reclaim exception's own name contains "tscon": held by `reclaim_exception_holds`.
        let text = text.replace("wtsconnectsessionw", "");
        if let Err(e) = reclaim_exception_holds(file, &fs::read_to_string(file).unwrap()) {
            hits.push(e);
        }
        for word in FORBIDDEN_IN_RUNTIME {
            if is_launcher && matches!(*word, "std::process::Command" | "Command::new") {
                continue;
            }
            // Held to one call in one function by `lock_exception_holds` below, file by file.
            if *word == "WTSConnectSession" {
                continue;
            }
            if *word == "LockWorkStation" {
                if let Err(e) = lock_exception_holds(file, &fs::read_to_string(file).unwrap()) {
                    hits.push(e);
                }
                continue;
            }
            if text.contains(&word.to_ascii_lowercase()) {
                hits.push(format!("{} mentions {word}", file.display()));
            }
        }
    }
    assert!(hits.is_empty(), "forbidden calls:\n{}", hits.join("\n"));
}

/// `text` with every comment, string literal and character literal blanked to spaces, byte for byte
/// (line breaks kept), so that a search finds code only and offsets still point into `text`.
/// Handles `//` and nested `/* */` comments, `"..."` with escapes, raw strings `r#"..."#` (and their
/// `b` forms), and tells a character literal (`'a'`, `'\''`, `'\u{1F600}'`) from a lifetime (`'a`).
fn code_only(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to.min(b.len())] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        let next = b.get(i + 1).copied();
        match b[i] {
            b'/' if next == Some(b'/') => {
                let end = text[i..].find('\n').map_or(b.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if next == Some(b'*') => {
                let (mut depth, mut j) = (1, i + 2);
                while j < b.len() && depth > 0 {
                    if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                        depth += 1;
                        j += 2;
                    } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                blank(&mut out, i, j);
                i = j;
            }
            // A raw string: optional `b`, then `r`, any number of `#`, then `"`.
            b'r' | b'b' if i == 0 || !ident(b[i - 1]) => {
                let mut j = i + usize::from(b[i] == b'b');
                if b.get(j) != Some(&b'r') {
                    i += 1;
                    continue;
                }
                j += 1;
                let hashes = b[j..].iter().take_while(|&&c| c == b'#').count();
                j += hashes;
                if b.get(j) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let close = format!("\"{}", "#".repeat(hashes));
                let end = text[j + 1..].find(&close).map_or(b.len(), |n| j + 1 + n + close.len());
                blank(&mut out, i, end);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < b.len() {
                    match b[j] {
                        b'\\' => j += 2,
                        b'"' => {
                            j += 1;
                            break;
                        }
                        _ => j += 1,
                    }
                }
                blank(&mut out, i, j);
                i = j;
            }
            b'\'' if next == Some(b'\\') => {
                // An escaped character literal: skip the escaped character, then up to the quote.
                let end = text[i + 3..].find('\'').map_or(b.len(), |n| i + 3 + n + 1);
                blank(&mut out, i, end);
                i = end;
            }
            b'\'' => {
                // One character then a quote is a literal; anything else is a lifetime or label.
                let width = text[i + 1..].chars().next().map_or(0, char::len_utf8);
                if width > 0 && b.get(i + 1 + width) == Some(&b'\'') {
                    blank(&mut out, i, i + 2 + width);
                    i += 2 + width;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap()
}

/// Where `word` appears in `code` as a whole identifier path (not as part of a longer name).
fn word_positions(code: &str, word: &str) -> Vec<usize> {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = code.as_bytes();
    code.match_indices(word)
        .map(|(i, _)| i)
        .filter(|&i| (i == 0 || !ident(b[i - 1])) && b.get(i + word.len()).map_or(true, |&c| !ident(c)))
        .collect()
}

/// Whether the identifier at `at` is the name in a definition (`fn <name>`).
fn is_definition(code: &str, at: usize) -> bool {
    let before = code[..at].trim_end();
    code[..at].ends_with(' ') && before.ends_with("fn") && !before[..before.len() - 2].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
}

/// The `{ ... }` block that starts at the first `{` after `from` in code-only `code`, found by
/// counting braces (comments and literals are already blanked, so none of theirs count).
fn block_after(code: &str, from: usize) -> Result<std::ops::Range<usize>, String> {
    let open = code[from..].find('{').map(|n| from + n).ok_or("no block")?;
    let mut depth = 0usize;
    for (k, c) in code[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(open..open + k + 1);
                }
            }
            _ => {}
        }
    }
    Err("an unclosed block".into())
}

/// The body of the one function named `name` in code-only `code`.
fn fn_body(code: &str, name: &str) -> Result<std::ops::Range<usize>, String> {
    let defs: Vec<usize> = word_positions(code, name).into_iter().filter(|&i| is_definition(code, i)).collect();
    match defs.as_slice() {
        [at] => block_after(code, *at),
        _ => Err(format!("{} definitions of {name}", defs.len())),
    }
}

/// `LockWorkStation` stays forbidden everywhere but `src/windows/desktop.rs`, where it is declared
/// once and called exactly once, inside `lock_workstation` (the owner allowed the viewer's Lock
/// button on 02/12; security design D8). The name appears nowhere else, not even in comments.
fn lock_exception_holds(file: &Path, text: &str) -> Result<(), String> {
    let mentions = text.to_ascii_lowercase().matches("lockworkstation").count();
    let is_desktop = file.ends_with("src/windows/desktop.rs") || file.ends_with("src\\windows\\desktop.rs");
    if !is_desktop {
        return if mentions == 0 { Ok(()) } else { Err(format!("{} mentions LockWorkStation (only desktop.rs may)", file.display())) };
    }
    let code = code_only(text);
    let (declared, calls): (Vec<usize>, Vec<usize>) = word_positions(&code, "LockWorkStation").into_iter().partition(|&i| is_definition(&code, i));
    let declaration_ok = declared.len() == 1 && code[declared[0]..].starts_with("LockWorkStation() -> i32;");
    if mentions != 2 || !declaration_ok || calls.len() != 1 {
        return Err(format!("{}: LockWorkStation must be declared once and called once, and named nowhere else (mentions {mentions}, declared {}, called {})", file.display(), declared.len(), calls.len()));
    }
    let body = fn_body(&code, "lock_workstation").map_err(|e| format!("{}: lock_workstation: {e}", file.display()))?;
    if !body.contains(&calls[0]) {
        return Err(format!("{}: LockWorkStation is called outside lock_workstation", file.display()));
    }
    Ok(())
}

/// `WTSConnectSessionW` stays forbidden everywhere but `src/windows/console_reclaim.rs`, where it is
/// declared once and called exactly once, inside `bring_session_to_console` (security design D8,
/// second exception, approved 09/12). The name appears nowhere else, not even in
/// comments, and no other spelling of it (`WinStationConnect`, the command-line tool) anywhere.
fn reclaim_exception_holds(file: &Path, text: &str) -> Result<(), String> {
    let mentions = text.to_ascii_lowercase().matches("wtsconnectsession").count();
    let is_home = file.ends_with("src/windows/console_reclaim.rs") || file.ends_with("src\\windows\\console_reclaim.rs");
    if !is_home {
        return if mentions == 0 { Ok(()) } else { Err(format!("{} mentions WTSConnectSession (only console_reclaim.rs may)", file.display())) };
    }
    let code = code_only(text);
    let (declared, calls): (Vec<usize>, Vec<usize>) = word_positions(&code, "WTSConnectSessionW").into_iter().partition(|&i| is_definition(&code, i));
    let declaration_ok = declared.len() == 1 && code[declared[0]..].starts_with("WTSConnectSessionW(LogonId: u32, TargetLogonId: u32, pPassword: *const u16, bWait: i32) -> i32;");
    if mentions != 2 || !declaration_ok || calls.len() != 1 {
        return Err(format!("{}: WTSConnectSessionW must be declared once and called once, and named nowhere else (mentions {mentions}, declared {}, called {})", file.display(), declared.len(), calls.len()));
    }
    let body = fn_body(&code, "bring_session_to_console").map_err(|e| format!("{}: bring_session_to_console: {e}", file.display()))?;
    if !body.contains(&calls[0]) {
        return Err(format!("{}: WTSConnectSessionW is called outside bring_session_to_console", file.display()));
    }
    Ok(())
}

#[test]
fn the_reclaim_exception_is_one_call_in_one_function() {
    let home = crate_dir().join("src").join("windows").join("console_reclaim.rs");
    assert_eq!(reclaim_exception_holds(&home, &fs::read_to_string(&home).unwrap()), Ok(()), "the real file");
    let decl = "extern \"system\" {\n    fn WTSConnectSessionW(LogonId: u32, TargetLogonId: u32, pPassword: *const u16, bWait: i32) -> i32;\n}\n";
    let good = format!("{decl}pub fn bring_session_to_console(s: u32, c: u32) -> Result<(), String> {{\n    if unsafe {{ WTSConnectSessionW(s, c, std::ptr::null(), 1) }} != 0 {{ Ok(()) }} else {{ Err(String::new()) }}\n}}\n");
    assert_eq!(reclaim_exception_holds(&home, &good), Ok(()));
    let elsewhere = format!("{decl}pub fn bring_session_to_console(s: u32, c: u32) -> Result<(), String> {{\n    Ok(())\n}}\nfn sneaky() {{\n    unsafe {{ WTSConnectSessionW(1, 2, std::ptr::null(), 1) }};\n}}\n");
    assert!(reclaim_exception_holds(&home, &elsewhere).is_err(), "a call outside bring_session_to_console");
    let twice = good.replace("Err(String::new())", "{ unsafe { WTSConnectSessionW(s, c, std::ptr::null(), 1) }; Err(String::new()) }");
    assert!(reclaim_exception_holds(&home, &twice).is_err(), "a second call");
    let other = crate_dir().join("src").join("windows").join("worker.rs");
    assert!(reclaim_exception_holds(&other, "// calls WTSConnectSessionW\n").is_err(), "another file, even a comment");
    assert_eq!(reclaim_exception_holds(&other, "fn nothing() {}\n"), Ok(()));
}

/// Whether the identifier at `at` sits in a plain `use` declaration: an import names it and calls
/// nothing. An import that renames (`as`) counts as a use, so a call under another name cannot
/// slip past the count.
fn in_use_line(code: &str, at: usize) -> bool {
    let start = code[..at].rfind('\n').map_or(0, |n| n + 1);
    let end = code[at..].find(';').map_or(code.len(), |n| at + n);
    code[start..].trim_start().starts_with("use ") && !code[start..end].contains(" as ")
}

/// The chain from the viewer's `reclaim` to the console (ppm/204): `take_reclaim` (in the relay's
/// door only) checks the first sealed message is `ViewerMsg::Reclaim` before it calls
/// `host.bring_back()`, the one `bring_back` implementation calls `bring_session_to_console`, and
/// none of the three is reached from anywhere else.
fn reclaim_chain_holds(files: &[(String, String)]) -> Result<(), String> {
    let find = |name: &str| -> Vec<(String, usize)> {
        files.iter().flat_map(|(p, code)| word_positions(code, name).into_iter().filter(|&at| !is_definition(code, at)).map(move |at| (p.clone(), at))).collect()
    };
    let code_of = |path: &str| files.iter().find(|(p, _)| p == path).map(|(_, c)| c.as_str()).ok_or(format!("no {path}"));
    // bring_session_to_console: once, inside relay_pipe's `bring_back`.
    let uses = find("bring_session_to_console");
    let uses: Vec<_> = uses.into_iter().filter(|(p, at)| !in_use_line(code_of(p).unwrap(), *at)).collect();
    let [(path, at)] = uses.as_slice() else { return Err(format!("bring_session_to_console is used {} times; only once, in relay_pipe's bring_back", uses.len())) };
    if path != "windows/relay_pipe.rs" || !fn_body(code_of(path)?, "bring_back")?.contains(at) {
        return Err(format!("bring_session_to_console is used in {path}, outside relay_pipe's bring_back"));
    }
    // bring_back: called once, in reclaim.rs, inside take_reclaim and after the Reclaim check.
    let uses = find("bring_back");
    let [(path, at)] = uses.as_slice() else { return Err(format!("bring_back is called {} times; only once, in take_reclaim", uses.len())) };
    let code = code_of("reclaim.rs")?;
    let body = fn_body(code, "take_reclaim")?;
    if path != "reclaim.rs" || !body.contains(at) {
        return Err(format!("bring_back is called in {path}, outside take_reclaim"));
    }
    let check = code[body.clone()].find("ViewerMsg::Reclaim").map(|n| body.start + n).ok_or("take_reclaim never checks for ViewerMsg::Reclaim")?;
    if check > *at {
        return Err("take_reclaim calls bring_back before checking for ViewerMsg::Reclaim".into());
    }
    // take_reclaim: called once, from the relay's door.
    let uses = find("take_reclaim");
    let uses: Vec<_> = uses.into_iter().filter(|(p, at)| !in_use_line(code_of(p).unwrap(), *at)).collect();
    let [(path, _)] = uses.as_slice() else { return Err(format!("take_reclaim is called {} times; only once, from the relay", uses.len())) };
    if path != "windows/relay_pipe.rs" {
        return Err(format!("take_reclaim is called from {path}, not the relay"));
    }
    Ok(())
}

#[test]
fn a_session_is_moved_to_the_console_only_when_a_viewer_sends_reclaim() {
    let files = src_code();
    assert_eq!(reclaim_chain_holds(&files), Ok(()), "the real crate");
    let with = |path: &str, extra: &str| {
        let mut f = files.clone();
        f.iter_mut().find(|(p, _)| p == path).unwrap().1.push_str(extra);
        f
    };
    // The service bringing a session back on its own, say when a viewer connects: refused.
    assert!(reclaim_chain_holds(&with("windows/service.rs", "\nfn on_connect() { let _ = crate::windows::console_reclaim::bring_session_to_console(1, 2); }\n")).is_err());
    // Another path into the host's bring_back: refused.
    assert!(reclaim_chain_holds(&with("session_loop.rs", "\nfn on_timeout(h: &dyn ReclaimHost) { let _ = h.bring_back(); }\n")).is_err());
    // take_reclaim reached from anywhere but the relay: refused.
    assert!(reclaim_chain_holds(&with("windows/net.rs", "\nfn direct() { take_reclaim(); }\n")).is_err());
}

#[test]
fn code_only_blanks_comments_and_literals_and_keeps_code() {
    let src = "let a = \"x { // y\"; // z {\n/* a /* nested */ { */ let c = '{'; let d = '\\''; fn f<'a>(x: &'a str) {}\nlet r = r#\"raw \" { \"#; let e = b'}';";
    let code = code_only(src);
    assert_eq!(code.len(), src.len(), "offsets are kept");
    assert_eq!(code.matches('{').count(), 1, "only the code's own brace is left: {code}");
    assert_eq!(code.matches('}').count(), 1, "{code}");
    assert!(code.contains("fn f<'a>(x: &'a str)"), "lifetimes are code: {code}");
    assert_eq!(code.lines().count(), src.lines().count(), "line breaks are kept");
}

#[test]
fn the_lock_exception_is_one_call_in_one_function() {
    let desktop = crate_dir().join("src").join("windows").join("desktop.rs");
    assert_eq!(lock_exception_holds(&desktop, &fs::read_to_string(&desktop).unwrap()), Ok(()), "the real file");
    let decl = "extern \"system\" {\n    fn LockWorkStation() -> i32;\n}\n";
    let good = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    if unsafe {{ LockWorkStation() }} != 0 {{ Ok(()) }} else {{ Err(String::new()) }}\n}}\n");
    assert_eq!(lock_exception_holds(&desktop, &good), Ok(()));
    // Called from another function of desktop.rs: refused.
    let elsewhere = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    Ok(())\n}}\nfn sneaky() {{\n    unsafe {{ LockWorkStation() }};\n}}\n");
    assert!(lock_exception_holds(&desktop, &elsewhere).is_err(), "a call outside lock_workstation");
    // Moved into a helper whose header a line-based search would not see as a new function: refused.
    for header in ["unsafe fn raw_lock()", "pub(crate) fn raw_lock()", "const fn raw_lock()", "impl Locker { fn raw_lock()"] {
        let close = if header.starts_with("impl") { "}\n}\n" } else { "}\n" };
        let helper = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    if unsafe {{ raw_lock() }} != 0 {{ Ok(()) }} else {{ Err(String::new()) }}\n}}\n{header} -> i32 {{\n    unsafe {{ LockWorkStation() }}\n{close}");
        assert!(lock_exception_holds(&desktop, &helper).is_err(), "{header}");
    }
    // A brace inside a string or a character literal does not end lock_workstation early or late.
    let braces = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    let _ = (\"}}\", '}}');\n    if unsafe {{ LockWorkStation() }} != 0 {{ Ok(()) }} else {{ Err(String::new()) }}\n}}\n");
    assert_eq!(lock_exception_holds(&desktop, &braces), Ok(()));
    let early = format!("{decl}pub fn lock_workstation() -> Result<(), String> {{\n    let _ = \"{{\";\n    Ok(())\n}}\nfn sneaky() {{\n    unsafe {{ LockWorkStation() }};\n}}\n");
    assert!(lock_exception_holds(&desktop, &early).is_err(), "an unmatched brace in a string");
    // Called twice: refused.
    let twice = good.replace("Err(String::new())", "{ unsafe { LockWorkStation() }; Err(String::new()) }");
    assert!(lock_exception_holds(&desktop, &twice).is_err(), "a second call");
    // Any other file, even a comment: refused.
    let other = crate_dir().join("src").join("windows").join("worker.rs");
    assert!(lock_exception_holds(&other, "// calls LockWorkStation\n").is_err(), "another file");
    assert_eq!(lock_exception_holds(&other, "fn nothing() {}\n"), Ok(()));
}

/// Where each name in the chain from the viewer's `lock` to the console may appear in code (security
/// design D8: the console is locked only when a viewer asks): `ViewerMsg::Lock` → `lock_console()`
/// → `WorkerCommand::Lock` → `lock_workstation()`. Each step happens in one place only, inside the
/// step before it. Files are given as (path under `src`, code-only text).
fn lock_chain_holds(files: &[(String, String)]) -> Result<(), String> {
    // (name, the one file that may use it outside a definition, what the use must sit inside)
    // The block right after a match arm's `=>`.
    fn arm(code: &str, pattern: &str) -> Result<std::ops::Range<usize>, String> {
        let at = code.find(pattern).ok_or(format!("no `{pattern}` arm"))?;
        block_after(code, at + pattern.len())
    }
    let steps: [(&str, &str, &dyn Fn(&str) -> Result<std::ops::Range<usize>, String>); 3] = [
        ("lock_console", "session_loop.rs", &|code| arm(code, "ViewerMsg::Lock {} =>")),
        ("WorkerCommand::Lock", "windows/hub_screen.rs", &|code| fn_body(code, "lock_console")),
        ("lock_workstation", "windows/worker.rs", &|code| arm(code, "WorkerCommand::Lock =>")),
    ];
    for (name, home, inside) in steps {
        let mut uses = Vec::new();
        for (path, code) in files {
            for at in word_positions(code, name) {
                if is_definition(code, at) {
                    continue;
                }
                // The second exception (card 632ddb62, 09/12): the lock after a reclaim, held by
                // `auto_lock_holds` to `start_lock_watch` and `lock_before_stop`.
                if name == "lock_console" && path == "windows/reclaim_lock.rs" && ["start_lock_watch", "lock_before_stop"].iter().any(|f| fn_body(code, f).is_ok_and(|b| b.contains(&at))) {
                    continue;
                }
                // The worker's own match arm names the command; that is where it is handled, not sent.
                if name == "WorkerCommand::Lock" && path == "windows/worker.rs" && code[at..].starts_with("WorkerCommand::Lock =>") {
                    continue;
                }
                uses.push((path.clone(), at));
            }
        }
        let [(path, at)] = uses.as_slice() else {
            return Err(format!("{name} is used {} times outside its definitions ({:?}); only once, in {home}", uses.len(), uses.iter().map(|(p, _)| p).collect::<Vec<_>>()));
        };
        if path != home {
            return Err(format!("{name} is used in {path}, not {home}"));
        }
        let code = &files.iter().find(|(p, _)| p == home).unwrap().1;
        let range = inside(code).map_err(|e| format!("{home}: {e}"))?;
        if !range.contains(at) {
            return Err(format!("{home}: {name} is used outside the step that leads to it"));
        }
    }
    Ok(())
}

fn src_code() -> Vec<(String, String)> {
    let root = crate_dir().join("src");
    let mut files = Vec::new();
    files_under(&root, &["rs"], &mut files);
    files.iter().map(|f| (f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), code_only(&fs::read_to_string(f).unwrap()))).collect()
}

/// The lock after a reclaim (owner's decision 09/12, card 632ddb62). In `windows/reclaim_lock.rs`,
/// `lock_console` once in `start_lock_watch` and once in `lock_before_stop`, nowhere else. Then
/// the three ways in, and nothing more: `start_lock_watch` inside the relay's `if moved` block (the
/// `moved` `take_reclaim` returned) and inside the service's `reclaim_lock::init(` block (a lock
/// the last run owed), and `lock_before_stop` inside the worker supervisor.
fn auto_lock_holds(files: &[(String, String)]) -> Result<(), String> {
    let code_of = |path: &str| files.iter().find(|(p, _)| p == path).map(|(_, c)| c.as_str()).ok_or(format!("no {path}"));
    let home = code_of("windows/reclaim_lock.rs")?;
    let locks: Vec<usize> = word_positions(home, "lock_console").into_iter().filter(|&at| !is_definition(home, at)).collect();
    let (watch, stop) = (fn_body(home, "start_lock_watch")?, fn_body(home, "lock_before_stop")?);
    let in_watch = locks.iter().filter(|at| watch.contains(at)).count();
    let in_stop = locks.iter().filter(|at| stop.contains(at)).count();
    if locks.len() != 2 || in_watch != 1 || in_stop != 1 {
        return Err(format!("reclaim_lock.rs locks {} times ({in_watch} in start_lock_watch, {in_stop} in lock_before_stop); exactly once in each", locks.len()));
    }
    let calls = |name: &str| -> Vec<(String, usize)> {
        files.iter().flat_map(|(p, code)| word_positions(code, name).into_iter().filter(|&at| !is_definition(code, at) && !in_use_line(code, at)).map(move |at| (p.clone(), at))).collect()
    };
    let inside = |path: &str, opener: &str, at: usize| -> Result<bool, String> {
        let code = code_of(path)?;
        let from = code.find(opener).ok_or(format!("{path}: no `{opener}`"))?;
        Ok(block_after(code, from + opener.len())?.contains(&at))
    };
    let watches = calls("start_lock_watch");
    if watches.len() != 2 {
        return Err(format!("start_lock_watch is called {} times; twice (after a reclaim, and at a start that owes a lock)", watches.len()));
    }
    for (path, at) in &watches {
        let ok = match path.as_str() {
            "windows/relay_pipe.rs" => inside(path, "if moved", *at)? && code_of(path)?.contains("let (g, moved) = take_reclaim("),
            "windows/service.rs" => inside(path, "if let Some(session) = reclaim_lock::init(", *at)?,
            _ => false,
        };
        if !ok {
            return Err(format!("start_lock_watch is called in {path} outside the block that may start it"));
        }
    }
    let stops = calls("lock_before_stop");
    let [(path, at)] = stops.as_slice() else { return Err(format!("lock_before_stop is called {} times; once", stops.len())) };
    if path != "windows/worker_link.rs" || !fn_body(code_of(path)?, "supervise")?.contains(at) {
        return Err(format!("lock_before_stop is called in {path}, not in the worker supervisor"));
    }
    Ok(())
}

#[test]
fn the_console_is_locked_after_a_reclaim_only_by_the_watch_the_reclaim_started() {
    let files = src_code();
    assert_eq!(auto_lock_holds(&files), Ok(()), "the real crate");
    assert_eq!(lock_chain_holds(&files), Ok(()), "the viewer's own lock is unchanged");
    let with = |path: &str, extra: &str| {
        let mut f = files.clone();
        f.iter_mut().find(|(p, _)| p == path).unwrap().1.push_str(extra);
        f
    };
    // Started from anywhere else (say, at every session's end): refused.
    assert!(auto_lock_holds(&with("session_loop.rs", "\nfn on_end() { start_lock_watch(); }\n")).is_err());
    assert!(auto_lock_holds(&with("windows/relay_pipe.rs", "\nfn other() { start_lock_watch(); }\n")).is_err());
    // The relay's call moved out of `if moved`, i.e. after every relay sign-in: refused.
    let relay = files.iter().find(|(p, _)| p == "windows/relay_pipe.rs").unwrap().1.clone();
    let mut unguarded = files.clone();
    unguarded.iter_mut().find(|(p, _)| p == "windows/relay_pipe.rs").unwrap().1 = relay.replacen("if moved", "if true", 1);
    assert!(auto_lock_holds(&unguarded).is_err(), "started without a moved session");
    // A second lock in reclaim_lock.rs, or a stop-time lock from elsewhere: refused.
    assert!(auto_lock_holds(&with("windows/reclaim_lock.rs", "\nfn sneaky(s: &dyn Screen) { s.lock_console(); }\n")).is_err());
    assert!(auto_lock_holds(&with("windows/service.rs", "\nfn bye(h: &Hub) { lock_before_stop(h, &log::line); }\n")).is_err());
    // A lock outside both exceptions: refused by the viewer's chain.
    assert!(lock_chain_holds(&with("windows/relay_pipe.rs", "\nfn idle(s: &dyn Screen) { s.lock_console(); }\n")).is_err());
}

#[test]
fn the_console_is_locked_only_when_a_viewer_sends_lock() {
    let files = src_code();
    assert_eq!(lock_chain_holds(&files), Ok(()), "the real crate");
    let with = |path: &str, extra: &str| {
        let mut f = files.clone();
        f.iter_mut().find(|(p, _)| p == path).unwrap().1.push_str(extra);
        f
    };
    // The worker locking on its own, say when a session ends: refused.
    assert!(lock_chain_holds(&with("windows/worker.rs", "\nfn on_session_end() { let _ = super::desktop::lock_workstation(); }\n")).is_err());
    // Any other file calling it: refused.
    assert!(lock_chain_holds(&with("windows/service.rs", "\nfn expire() { let _ = crate::windows::desktop::lock_workstation(); }\n")).is_err());
    // The command sent from somewhere other than lock_console: refused.
    assert!(lock_chain_holds(&with("windows/hub_screen.rs", "\nfn idle(h: &Hub) { h.send(&WorkerCommand::Lock); }\n")).is_err());
    // lock_console called outside the viewer's lock message: refused.
    assert!(lock_chain_holds(&with("session_loop.rs", "\nfn on_timeout(s: &dyn Screen) { s.lock_console(); }\n")).is_err());
}

#[test]
fn the_only_program_the_service_starts_is_its_own_worker() {
    let session = fs::read_to_string(crate_dir().join("src/windows/session.rs")).unwrap();
    let calls = session.lines().filter(|l| l.contains("CreateProcessAsUserW(") && !l.contains("format!")).count();
    assert_eq!(calls, 1, "exactly one place starts a process");
    assert!(session.contains("\\\"{}\\\" worker {}"), "the worker is the spike's own exe with `worker`");
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    for file in files.iter().filter(|f| !f.ends_with("session.rs")) {
        let text = fs::read_to_string(file).unwrap();
        assert!(!text.contains("CreateProcessAsUser"), "{} starts a process", file.display());
    }
}

/// The launcher (security design D15) is the one other place that starts a program: exactly one
/// `Command::new`, of an installed core from `core\<version>\` (a version, never a free path), with
/// the single argument `launched` and no shell. Nothing else in the crate uses `std::process`.
#[test]
fn the_launcher_starts_only_an_installed_core() {
    let launcher = fs::read_to_string(crate_dir().join("src/windows/launcher.rs")).unwrap();
    assert_eq!(launcher.matches("Command::new(").count(), 1, "one place starts a program");
    assert!(launcher.contains(r#"Command::new(exe).arg("launched")"#), "the core, with `launched` only");
    assert!(launcher.contains(r#"program_dir.join("core").join(version).join(CORE_EXE)"#), "from core\\<version>\\");
    assert!(launcher.contains("compare_versions(version, \"0.0.0\")?"), "a version, never a path");
    let mut files = Vec::new();
    files_under(&crate_dir().join("src"), &["rs"], &mut files);
    for file in files.iter().filter(|f| !f.ends_with("launcher.rs")) {
        let text = fs::read_to_string(file).unwrap();
        assert!(!text.contains("std::process::Command") && !text.contains("Command::new"), "{} starts a program", file.display());
    }
}

/// Every PowerShell script under `packaging/`, named relative to it (`spike/install.ps1`,
/// `windows/install.ps1`), lower-cased.
fn scripts() -> Vec<(String, String)> {
    let root = crate_dir().join("packaging");
    let mut files = Vec::new();
    files_under(&root, &["ps1"], &mut files);
    files
        .iter()
        .map(|f| {
            let rel = f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            (rel, fs::read_to_string(f).unwrap().to_ascii_lowercase())
        })
        .collect()
}

fn script(name: &str) -> String {
    scripts().into_iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is missing")).1
}

/// The spike scripts (the time-limited test build) and the real install's scripts.
const SPIKE: &[&str] = &["windows/spike/install.ps1", "windows/spike/uninstall.ps1", "windows/spike/set-sas-policy.ps1", "windows/spike/set-start-mode.ps1"];
const REAL: &[&str] = &["windows/install.ps1", "windows/update.ps1", "windows/uninstall.ps1", "windows/set-sas-policy.ps1", "windows/console-host-common.ps1", "windows/tunnel-common.ps1", "windows/tunnel-install.ps1", "windows/set-tunnel.ps1", "windows/tunnel-uninstall.ps1"];

#[test]
fn every_script_is_one_of_the_known_ones() {
    let names: Vec<String> = scripts().into_iter().map(|(n, _)| n).collect();
    for n in &names {
        assert!(SPIKE.contains(&n.as_str()) || REAL.contains(&n.as_str()), "unknown script {n}: add it to SPIKE or REAL and to these rules");
    }
    for n in SPIKE.iter().chain(REAL) {
        assert!(names.iter().any(|x| x == n), "{n} is missing");
    }
}

#[test]
fn scripts_change_only_what_they_record() {
    let never = ["tscon", "displayswitch", "changedisplaysettings", "set-displayresolution", "disable-pnpdevice", "enable-pnpdevice", "pnputil", "devcon", "terminalservices", "fdenytsconnections", "teamviewer", "tailscale up", "tailscale set", "tailscale serve", "tailscale funnel", "stop-process -name", "taskkill"];
    let recovery = ["sc.exe failure", "sc failure", "sc.exe --% failure", "failureactions", "failureflag"];
    let registry_writes = ["set-itemproperty", "new-itemproperty", "remove-itemproperty", "reg add", "reg delete", "new-item -path 'hklm", "new-item -path \"hklm"];
    let start_mode = ["-startuptype", "sc.exe config", "sc config"];
    for (name, text) in scripts() {
        for word in never {
            assert!(!text.contains(word), "{name} mentions {word}");
        }
        // Restart-after-failure belongs to the real install only, set and held off in one place.
        if name != "windows/console-host-common.ps1" {
            for word in recovery {
                assert!(!text.contains(word), "{name} touches service recovery ({word})");
            }
        }
        // Registry writes: only SoftwareSASGeneration, only where it is set or restored.
        // The real installer never writes the registry: Ctrl+Alt+Del is a step (and a card) of its own.
        let may_write_registry = matches!(name.as_str(), "windows/spike/set-sas-policy.ps1" | "windows/spike/uninstall.ps1" | "windows/uninstall.ps1" | "windows/set-sas-policy.ps1");
        for line in text.lines() {
            for word in registry_writes {
                if line.contains(word) {
                    assert!(may_write_registry, "{name} writes the registry ({word})");
                    assert!(line.contains("softwaresasgeneration"), "{name} writes a registry value other than SoftwareSASGeneration: {line}");
                }
            }
        }
        // The tunnel door's service is created Manual and starts with Windows only while a door is set
        // up: set-tunnel.ps1 switches it to Automatic and -Clear back to Manual.
        if !matches!(name.as_str(), "windows/spike/install.ps1" | "windows/install.ps1" | "windows/spike/set-start-mode.ps1" | "windows/tunnel-install.ps1" | "windows/set-tunnel.ps1") {
            for word in start_mode {
                assert!(!text.contains(word), "{name} changes the start mode ({word})");
            }
        }
    }
}

/// Windows PowerShell 5.1 leaves `$PSScriptRoot` empty while it evaluates `param()` defaults, which
/// broke the first real install (`Join-Path` got an empty path). Script folders are resolved in the body.
#[test]
fn no_script_reads_its_own_folder_in_a_parameter_default() {
    for (name, text) in scripts() {
        let Some(start) = text.find("param(") else { continue };
        let rest = &text[start..];
        let end = rest.find("\n)").or_else(|| rest.find(")\n")).unwrap_or(rest.len());
        let params = &rest[..end];
        for word in ["$psscriptroot", "$pscommandpath", "$myinvocation"] {
            assert!(!params.contains(word), "{name} uses {word} in param()");
        }
    }
}

#[test]
fn installers_updaters_and_uninstallers_offer_a_check_only_mode() {
    for name in ["windows/spike/install.ps1", "windows/spike/uninstall.ps1", "windows/install.ps1", "windows/update.ps1", "windows/uninstall.ps1", "windows/set-sas-policy.ps1", "windows/tunnel-install.ps1", "windows/set-tunnel.ps1", "windows/tunnel-uninstall.ps1"] {
        let text = script(name);
        assert!(text.contains("[switch]$checkonly"), "{name} lacks -CheckOnly");
        let check = text.find("if ($checkonly) {").expect("a CheckOnly branch");
        let first_change = ["new-item", "new-adminonlydirectory", "new-service", "sc.exe stop", "stop-consolehost", "suspend-servicerecovery", "set-itemproperty", "move-item", "copy-item", "remove-item -literalpath $installdir"]
            .iter()
            .filter_map(|w| text.find(w))
            .min()
            .unwrap_or(usize::MAX);
        assert!(check < first_change, "{name}: the CheckOnly exit must come before the first change");
    }
}

/// People screenshot the installer's result to report it. The code gets its own screen, shown only
/// on Enter and wiped with Clear-Host before the summary they photograph is printed.
#[test]
fn the_spike_access_code_is_wiped_before_the_summary_people_screenshot() {
    let install = script("windows/spike/install.ps1");
    let shown = install.find("write-host \"  $code\"").expect("the code is shown once");
    let before = &install[..shown];
    assert!(before.rfind("read-host").is_some() && before.rfind("clear-host").is_some(), "Enter, then a clean screen, before the code");
    let after = &install[shown..];
    let wipe = after.find("clear-host").expect("the screen is wiped after the code");
    assert!(after[..wipe].contains("read-host"), "the code stays until Enter");
    let summary = after.find("installed. the service is not running").expect("summary");
    assert!(summary > wipe, "the summary comes after the wipe");
    assert!(!after[summary..].contains("$code\""), "the summary never prints the code");
    assert_eq!(install.matches("$code\"").count(), 1, "the code is printed exactly once");
}

/// The same rule for the real install's enrollment codes: shown in `Show-EnrollCodes` between an
/// Enter and a cleared screen, and the installer's summary comes after it and never names a code.
#[test]
fn enrollment_codes_are_wiped_before_the_summary_people_screenshot() {
    let common = script("windows/console-host-common.ps1");
    let body = &common[common.find("function show-enrollcodes").expect("Show-EnrollCodes")..];
    let body = &body[..body.find("\nfunction ").unwrap_or(body.len())];
    let shown = body.find("-f $code").expect("the code is shown");
    assert!(body[..shown].contains("read-host") && body[..shown].contains("clear-screen"), "Enter, then a clean screen, before the code");
    let after = &body[shown..];
    let wipe = after.find("clear-screen").expect("the screen is wiped after the code");
    assert!(after[..wipe].contains("read-host"), "the code stays until Enter");
    assert_eq!(common.matches("-f $code").count(), 1, "the code is printed exactly once");
    let install = script("windows/install.ps1");
    let codes = install.find("show-enrollcodes").expect("the installer shows the codes");
    let summary = install.find("installed ppm console host").expect("summary");
    assert!(summary > codes, "the summary comes after the codes");
    // `$code` as a whole variable name (`$codec` is the picture codec, something else).
    let names_code = install.match_indices("$code").any(|(i, _)| !install[i + 5..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
    assert!(!names_code, "the installer itself never handles a code");
}

#[test]
fn the_spike_installer_registers_a_manual_service_with_no_recovery() {
    let install = script("windows/spike/install.ps1");
    assert!(install.contains("-startuptype manual"));
    assert!(!install.contains("-startuptype automatic"));
    assert!(install.contains("install-record.json"));
}

/// A test install stays Manual with no restart-after-failure; only `-Real` makes it start with
/// Windows and restart, and the recovery change is recorded before it is made.
#[test]
fn only_a_real_install_starts_with_windows_and_restarts_after_failure() {
    let install = script("windows/install.ps1");
    assert!(install.contains("$startmode = if ($real) { 'automatic' } else { 'manual' }"));
    assert!(install.contains("-startuptype $startmode"));
    assert!(!install.contains("-startuptype automatic") && !install.contains("-startuptype 'automatic'"));
    let recovery = install.find("set-servicerecovery").expect("a real install sets recovery");
    let guard = install[..recovery].rfind("if ($real) {").expect("recovery only behind -Real");
    let recorded = install[guard..recovery].find("$state.recovery = $true").expect("recorded first");
    assert!(install[guard..recovery][recorded..].contains("save-record"), "the record is saved before the change");
    assert!(script("windows/console-host-common.ps1").contains("install-record.json"));
}