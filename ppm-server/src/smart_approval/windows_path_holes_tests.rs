//! Windows path and hidden-delete holes the hard limits missed: drive-relative paths (`C:..`, `C:`), deletes hidden
//! behind `function`, a PowerShell assignment or hashtable, `Start-Process`, cmd's `if` condition, delayed expansion
//! and too-deep nesting; rooted paths taking the shell's drive; and cmd switches or Git Bash drive paths read as
//! paths. Each group has its negative cases: an ordinary command inside the project stays clear.
//! Windows-only asserts live in tests of their own, so an earlier failing assert cannot hide them.

use super::{
    shell_path_anchor::anchor_on,
    shell_words::{simple_commands, Dialect},
    tests::{cats, fixture_dirs, prod_markers, ps_cats},
};

fn destructive(found: &[&str]) -> bool {
    found.contains(&"destructive")
}

/// `C:..` and `C:` name a place on drive C relative to that drive's current folder: never a name inside the project.
#[test]
fn a_drive_relative_delete_is_outside_the_project() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        "Remove-Item -Recurse -Force C:..",
        "Remove-Item -Recurse C:",
        r"cmd /c rd /s /q C:",
        r"cmd /c rd /s /q C:..\..",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    assert!(destructive(&cats("rm -rf C:..", &root, &root, &prod)), "bash rm -rf C:..");
    // The fixture sits in the temp folder, so its parent's children are scratch; a root outside it shows `cd C:..`.
    let c_root = "C:/work/proj";
    for cmd in ["cd C:.. ; Remove-Item -Recurse x", "Remove-Item -Recurse C:..", r"Remove-Item -Recurse C:..\other"] {
        assert!(destructive(&ps_cats(cmd, c_root, c_root, &prod)), "powershell cmd={cmd}");
    }
    // An ordinary delete inside the project stays clear.
    assert!(ps_cats("Remove-Item -Recurse build", &root, &root, &prod).is_empty());
    assert!(ps_cats("Remove-Item -Recurse build", c_root, c_root, &prod).is_empty());
}

/// Another drive's root (`E:\`, Git Bash's `/e`) is outside the project: resolved, it stays `E:/`, never the
/// drive-relative `E:`.
#[test]
fn another_drives_root_is_outside_the_project() {
    use super::shell_temp_paths::lexical_resolve;
    assert_eq!(lexical_resolve("E:/"), "E:/");
    assert_eq!(lexical_resolve(r"E:\"), "E:/");
    assert_eq!(lexical_resolve("C:/x/.."), "C:/");
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [r"cmd /c rd /s /q E:\", r"Remove-Item -Recurse E:\", r"Remove-Item -Recurse E:\x\.."] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    assert!(destructive(&cats("rm -rf /e", &root, &root, &prod)), "bash rm -rf /e");
}

/// On Windows a drive-relative path on the shell's own drive resolves under the shell's folder, as cmd does.
#[test]
fn a_drive_relative_path_on_the_shells_drive_resolves_under_its_folder_on_windows() {
    if !cfg!(windows) {
        return;
    }
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    let drive = &root[..1];
    assert!(ps_cats(&format!(r"Remove-Item -Recurse {drive}:build\x"), &root, &root, &prod).is_empty());
    assert!(destructive(&ps_cats(&format!("Remove-Item -Recurse {drive}:.."), &root, &root, &prod)));
}

/// A bash function's body, a PowerShell assignment's right side and a hashtable value all run commands.
#[test]
fn a_delete_inside_a_function_assignment_or_hashtable_is_judged() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in ["function f { rm -rf /opt/app; }", "function f() { rm -rf /opt/app; }; f"] {
        assert!(destructive(&cats(cmd, &root, &root, &prod)), "bash cmd={cmd}");
    }
    assert!(cats("function f { rm -rf dist; }; f", &root, &root, &prod).is_empty());
    for cmd in [
        r"$h = @{ x = Remove-Item -Recurse C:\x }",
        r"$h=@{x=Remove-Item -Recurse C:\x}",
        r"$h = @{ a = 1; x = Remove-Item -Recurse C:\x }",
        r"$r = Remove-Item -Recurse C:\x",
        r"$r=Remove-Item -Recurse C:\x",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    for cmd in [
        r"$h = @{ a = 1; b = 'x' }",
        r"$r = Remove-Item -Recurse build",
        r"$n = Get-ChildItem build | Measure-Object",
        r"Invoke-RestMethod -Body @{name='x'} -Uri https://example.com/api",
    ] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
    // The splitter: the hashtable entry's command is judged on its own; the hashtable stands as `$()` in the assignment.
    assert_eq!(
        simple_commands(r"$h = @{ x = Remove-Item -Recurse C:\x }; $y = 1", true),
        vec![vec!["remove-item", "-Recurse", r"C:\x"], vec!["$()"], vec!["1"]]
    );
}

/// `Start-Process` runs its file with its argument list: `cmd '/c rd …'` is a cmd script.
#[test]
fn a_delete_started_through_start_process_is_judged() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"Start-Process cmd '/c rd /s /q C:\x'",
        r"start cmd -ArgumentList '/c rd /s /q C:\x'",
        r#"Start-Process -FilePath cmd.exe -ArgumentList "/c", "rd /s /q C:\x" -Wait"#,
        r"Start-Process cmd -ArgumentList '/c','rd /s /q C:\x' -NoNewWindow",
        r"saps -Verb RunAs cmd '/c rd /s /q C:\x'",
        r"Start-Process powershell '-Command Remove-Item -Recurse C:\x'",
        r"Start-Process cmd '/c echo Don''t & rd /s /q C:\x'",
        r"Start-Process -WorkingDirectory C:\ cmd '/c rd /s /q x'",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    for cmd in [
        r"Start-Process cmd '/c del /q build\x.tmp'",
        "Start-Process notepad x.txt",
        r"Start-Process -WorkingDirectory build cmd '/c del /q x.tmp'",
    ] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// cmd's `if` condition has a fixed grammar (`[/i] [not] exist X | defined X | errorlevel N | A==B | A op B`): the
/// command after it is judged, whatever words the condition holds.
#[test]
fn the_command_after_a_cmd_if_condition_is_judged() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"cmd /c if exist cmd rd /s /q C:\x",
        r"cmd /c if exist rd rd /s /q C:\x",
        r"cmd /c if 1==1 git push --force origin main",
        r"cmd /c if not defined X git push --force origin feature",
        r"cmd /c if /i a==equ rd /s /q C:\x",
        r"cmd /c if 1 EQU 1 rd /s /q C:\x",
        r"cmd /c if errorlevel 1 if exist cmd rd /s /q C:\x",
        r"cmd /c if cmdextversion 2 git push --force origin feature",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    assert!(destructive(&cats(r#"cmd //c "if 1==1 git push --force origin main""#, &root, &root, &prod)));
    for cmd in [
        r"cmd /c if exist cmd echo ok",
        r"cmd /c if 1==1 git push origin feature",
        r"cmd /c if exist build\x.tmp del /q build\x.tmp",
        r"cmd /c if /i not a==b del /q build\x.tmp",
    ] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// cmd's delayed expansion (`!VAR!`) hides a target or a program like `%VAR%` does; `%COMSPEC%` is cmd.
#[test]
fn a_delayed_expansion_target_or_program_fails_closed() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r#"cmd /v:on /c "set D=C:\x& rd /s /q !D!""#,
        r#"cmd /v:on /c "set R=rd& !R! /s /q C:\x""#,
        r"cmd /c %COMSPEC% /c rd /s /q C:\x",
        r"& $env:ComSpec /c rd /s /q C:\x",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    assert!(ps_cats(r#"cmd /c "%ProgramFiles%\Git\cmd\git.exe" status"#, &root, &root, &prod).is_empty());
    assert!(ps_cats(r"cmd /c %COMSPEC% /c del /q build\x.tmp", &root, &root, &prod).is_empty());
}

/// Shells nested deeper than the splitter follows fail closed; PowerShell's backtick escape does not hide a name.
#[test]
fn too_deep_nesting_fails_closed_and_a_backtick_does_not_hide_a_program() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    assert!(ps_cats("cmd /c cmd /c cmd /c echo hi", &root, &root, &prod).is_empty(), "three levels are followed");
    assert!(destructive(&ps_cats("cmd /c cmd /c cmd /c cmd /c echo hi", &root, &root, &prod)));
    assert!(destructive(&cats(r#"bash -c "bash -c 'bash -c \"bash -c true\"'""#, &root, &root, &prod)));
    // An unknown folder stays unknown inside a nested shell, as it does outside one.
    assert!(destructive(&cats("cd $X && bash -c 'rm -rf build'", &root, &root, &prod)));
    assert!(destructive(&ps_cats(r"Re`move-Item -Recurse C:\x", &root, &root, &prod)));
    assert!(ps_cats(r"Re`move-Item -Recurse build", &root, &root, &prod).is_empty());
}

/// cmd switches (`/a:h`, Git Bash's `//s`) are not paths; bash, which has no switches, still judges `/e` as a path.
#[test]
fn cmd_switches_are_not_delete_targets() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [r"cmd /c del /a:h /q build\x.tmp", r"cmd /c del /f /a:-r build\x.tmp", r"cmd /c rd /s/q build"] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
    // In PowerShell `del` is Remove-Item and `/w` is `\w` on the current drive, not a switch.
    assert!(destructive(&ps_cats(r"Remove-Item -Recurse -Force build, /w", &root, &root, &prod)));
    assert!(cats(r#"cmd //c "rd //s //q build""#, &root, &root, &prod).is_empty());
    assert!(destructive(&cats(r#"cmd //c "rd //s //q C:\x""#, &root, &root, &prod)));
    assert!(destructive(&cats("rm -rf build /e", &root, &root, &prod)), "bash /e is the folder /e");
}

/// The shell's drive anchors a rooted path (`\x`, `/x`) on Windows; Git Bash's `/c/…` is drive C, but only in bash.
/// Runs on every OS through the `windows` switch.
#[test]
fn a_rooted_path_takes_the_shells_drive() {
    let ps = Dialect::PowerShell;
    assert_eq!(anchor_on(Some("D:/ppm-wt/x"), r"\ppm-wt\x\node_modules", ps, true).as_deref(), Some("D:/ppm-wt/x/node_modules"));
    assert_eq!(anchor_on(Some("E:/"), r"\work\proj\src", ps, true).as_deref(), Some("E:/work/proj/src"));
    assert_eq!(anchor_on(Some("D:/a"), "/c/Users", ps, true).as_deref(), Some("D:/c/Users"));
    assert_eq!(anchor_on(None, r"\x", ps, true), None, "an unknown folder has no known drive");
    assert_eq!(anchor_on(Some("//srv/share/a"), r"\x", ps, true), None, "a share's root is not judged");
    assert_eq!(anchor_on(Some("D:/p"), "/c/Users/PC/proj/dist", Dialect::Bash, true).as_deref(), Some("C:/Users/PC/proj/dist"));
    assert_eq!(anchor_on(Some("D:/p"), r"C:\x", ps, true).as_deref(), Some("C:/x"));
    // Drive-relative: under the shell's folder on its own drive, unknown on another.
    assert_eq!(anchor_on(Some("C:/Users/PC/proj"), "C:..", ps, true).as_deref(), Some("C:/Users/PC"));
    assert_eq!(anchor_on(Some("C:/Users/PC/proj"), "c:src", ps, true).as_deref(), Some("C:/Users/PC/proj/src"));
    assert_eq!(anchor_on(Some("D:/p"), "C:..", ps, true), None);
    assert_eq!(anchor_on(Some("D:/p"), "C:", Dialect::Cmd, true), None);
    // Relative and POSIX.
    assert_eq!(anchor_on(Some("D:/p"), r"a\..\b", ps, true).as_deref(), Some("D:/p/b"));
    assert_eq!(anchor_on(None, "b", ps, true), None);
    // POSIX paths resolve by the host's own rule, so these hold where the host is POSIX.
    if !cfg!(windows) {
        assert_eq!(anchor_on(Some("/home/u/p"), "/x", Dialect::Bash, false).as_deref(), Some("/x"));
        assert_eq!(anchor_on(Some("/home/u/p"), "a/../b", Dialect::Bash, false).as_deref(), Some("/home/u/p/b"));
    }
}

/// End to end on Windows: a rooted delete takes the drive of the folder the shell is in, not the server's.
#[test]
fn a_rooted_delete_takes_the_shells_drive_on_windows() {
    if !cfg!(windows) {
        return;
    }
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    let no_drive = &root[2..];
    // `cd E:\` then the project's own path without a drive deletes on E:, outside the project.
    let cmd = format!(r"cd E:\ ; Remove-Item -Recurse {}\src", no_drive.replace('/', "\\"));
    assert!(destructive(&ps_cats(&cmd, &root, &root, &prod)), "{cmd}");
    // A project on D: with the server on another drive: `\ppm-wt\x\node_modules` is inside it.
    let d_root = "D:/ppm-wt/x";
    assert!(ps_cats(r"Remove-Item -Recurse \ppm-wt\x\node_modules", d_root, d_root, &prod).is_empty());
    assert!(cats(r"cmd //c 'rd /s /q \ppm-wt\x\node_modules'", d_root, d_root, &prod).is_empty());
    // Git Bash's `/c/…` names the project itself (a root outside the temp folder, so no scratch rule applies).
    let c_root = "C:/work/proj";
    assert!(cats("rm -rf /c/work/proj/src", c_root, c_root, &prod).is_empty());
    assert!(destructive(&cats("rm -rf /c/work/other", c_root, c_root, &prod)));
    // cmd's `cd` to another drive without `/d` keeps the current folder; with `/d` it moves.
    assert!(destructive(&ps_cats(r#"cmd /c "cd /d C:\Users & cd D:\ppm-wt\x & rd /s /q PC""#, d_root, d_root, &prod)));
}
