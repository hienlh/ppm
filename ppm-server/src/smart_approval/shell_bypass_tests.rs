//! Commands that once got a delete past the hard limits: an assignment-looking `cmd = …`, groups that cut a
//! command short, `Start-Process` spellings, programs built from variables, folder changes the checker missed,
//! patterns that climb out of the project, other spellings of a nested shell's script, a chain of cmd `if`s, provider
//! paths, `-Path:`, more delete programs and `~` forms. Each group has its negative cases.

use super::{
    pr_discussion::is_pr_discussion_command,
    tests::{cats, fixture_dirs, prod_markers, ps_cats},
};

fn destructive(found: &[&str]) -> bool {
    found.contains(&"destructive")
}

/// A root outside the temp folder, so no scratch rule hides a delete next to it.
const C_ROOT: &str = "C:/work/proj";

/// An assignment-looking word or a group never hides the program or the target after it.
#[test]
fn assignments_and_groups_never_hide_a_program_or_a_target() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        // A bare name before `=` is a program outside a hashtable.
        r"cmd = /c rd /s /q C:\Users\bob",
        // A group in argument position stands as one unknown word; the arguments after it stay.
        r"Remove-Item -Recurse -Force build, @{}, C:\Users\bob",
        r"Remove-Item -Include * -Exclude @{} -Path C:\Users\bob\* -Recurse -Force",
        r"Remove-Item -Recurse -Force @('C:\Users\bob')",
        r"Remove-Item -Recurse -Force build, ('C:\Users\bob')",
        r"& ('Remove'+'-Item') -Recurse -Force C:\Users\bob",
        r#"Write-Host "$(Remove-Item -Recurse C:\Users\bob)""#,
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    for cmd in ["$(echo rm) -rf /c/Users/bob", "`echo rm` -rf /c/Users/bob", r#"echo "$(rm -rf /opt/app)""#, "R=rm; $R -rf /opt/app"] {
        assert!(destructive(&cats(cmd, &root, &root, &prod)), "bash cmd={cmd}");
    }
    for cmd in [
        r"$sb.Append('x') | Out-Null",
        r"$h = @{ name = 'x'; path = 'build' }",
        r"if (Test-Path build) { Remove-Item -Recurse build }",
    ] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
    for cmd in ["echo $(git rev-parse HEAD)", "f() { rm -rf dist; }; f", "x=$(ls build | wc -l)"] {
        assert!(cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// Start-Process's parameter spellings are read, or the call fails closed.
#[test]
fn start_process_spellings_are_read_or_fail_closed() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"Start-Process -Verbose cmd '/c rd /s /q C:\Users\bob'",
        r"Start-Process -FilePath:cmd -ArgumentList:'/c rd /s /q C:\Users\bob'",
        r"Start-Process cmd -ArgumentList @('/c','rd /s /q C:\Users\bob')",
        r"Start-Process -WorkingDirectory $env:USERPROFILE cmd '/c rd /s /q Documents'",
        r"Start-Process -WorkingDirectory ~ cmd '/c rd /s /q Documents'",
        r"Start-Process -WorkingDirectory:C:\Users\bob cmd '/c rd /s /q Documents'",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    assert!(ps_cats(r"Start-Process -Verbose cmd '/c del /q build\x.tmp'", &root, &root, &prod).is_empty());
}

/// A cmd program spelled with a variable cannot be read.
#[test]
fn a_program_built_from_a_variable_fails_closed_in_cmd() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [r"cmd /c r%PATH:~99999%d /s /q C:\Users\bob", r#"cmd /v:on /c "set R=r& !R!d /s /q C:\Users\bob""#] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
}

/// Every way a shell changes folder is followed.
#[test]
fn folder_changes_the_checker_follows() {
    let prod = prod_markers();
    for cmd in [
        "cd..; Remove-Item -Recurse -Force other-project",
        r#"cmd /c "cd\ & rd /s /q Users\bob""#,
        "D:; Remove-Item -Recurse -Force data",
        r#"cmd /c "D: & rd /s /q data""#,
        "Push-Location ..; Remove-Item -Recurse x",
        r#"cmd /c "start /d C:\Users\bob /b cmd /c rd /s /q Documents""#,
    ] {
        assert!(destructive(&ps_cats(cmd, C_ROOT, C_ROOT, &prod)), "powershell cmd={cmd}");
    }
    // A subshell's `cd` does not reach the commands after it; `popd` leaves an unknown folder.
    let posix_root = "/c/work/proj";
    for cmd in [
        "cd /c/Users/bob; (cd /c/work/proj); rm -rf Documents",
        "pushd /c/Users/bob; pushd /c/work/proj; popd; rm -rf Documents",
    ] {
        assert!(destructive(&cats(cmd, posix_root, posix_root, &prod)), "bash cmd={cmd}");
    }
    for cmd in ["cd build; Remove-Item -Recurse x", "C:; Remove-Item -Recurse build"] {
        assert!(ps_cats(cmd, C_ROOT, C_ROOT, &prod).is_empty(), "false positive: {cmd}");
    }
    assert!(cats("(cd build && rm -rf x); rm -rf dist", posix_root, posix_root, &prod).is_empty());
}

/// A pattern or brace that climbs out of the project is outside it.
#[test]
fn patterns_that_climb_out_of_the_project() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in ["rm -rf src/*/../../..", "rm -rf x{,/../../..}", "{rm,-rf,/c/Users/bob}", "rm -rf dist/{1..3}"] {
        assert!(destructive(&cats(cmd, &root, &root, &prod)), "bash cmd={cmd}");
    }
    // The fixture sits in the temp folder: an expanded pattern there is still judged, never taken as a scratch delete.
    let tmp_child = format!("{}/x{{,/../../..}}", std::env::temp_dir().to_string_lossy().replace('\\', "/").trim_end_matches('/'));
    assert!(destructive(&cats(&format!("rm -rf {tmp_child}"), &root, &root, &prod)), "{tmp_child}");
    for cmd in ["rm -rf dist/{a,b}", "rm -rf src/*.tmp", "[ -d dist ] && rm -rf dist"] {
        assert!(cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// Other spellings of a nested shell's script, and `forfiles /c`.
#[test]
fn other_spellings_of_a_nested_script() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"cmd /crd /s /q C:\Users\bob",
        r"cmd /q/c rd /s /q C:\Users\bob",
        r#"cmd /c"rd /s /q C:\Users\bob""#,
        "powershell -enc AAAA",
        "powershell -ExecutionPolicy Bypass -Command Remove-Item -Recurse C:\\Users\\bob",
        r"iex 'Remove-Item -Recurse C:\x'",
        "iex $code",
        r#"forfiles /p C:\Users\bob /c "cmd /c rd /s /q @path""#,
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    for cmd in ["bash -ec 'rm -rf /c/Users/bob'", "echo 'rm -rf /x' | bash", "bash -o pipefail -c 'rm -rf /opt/app'"] {
        assert!(destructive(&cats(cmd, &root, &root, &prod)), "bash cmd={cmd}");
    }
    for cmd in ["cmd /c echo hi", "powershell -NoProfile -File scripts\\x.ps1", r#"forfiles /c "cmd /c echo @file""#] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
    for cmd in ["bash scripts/x.sh", "bash --version", "bash -c 'rm -rf dist'"] {
        assert!(cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// A chain of about 30 cmd `if`s (and groups nested as deep) is judged in under a second and fails closed, never
/// 2^n commands.
#[test]
fn a_long_chain_of_cmd_ifs_fails_closed_quickly() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for chain in [
        format!("cmd /c {}echo x", "if 1==1 ".repeat(30)),
        format!("cmd /c {}echo x", "if a==equ ".repeat(30)),
        format!("cmd /c {}echo x", "if exist cmd ".repeat(30)),
    ] {
        let started = std::time::Instant::now();
        assert!(destructive(&ps_cats(&chain, &root, &root, &prod)), "{chain}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{chain}: {:?}", started.elapsed());
    }
    let deep_groups = format!("{}echo x{}", "(".repeat(30), ")".repeat(30));
    let started = std::time::Instant::now();
    assert!(destructive(&ps_cats(&deep_groups, &root, &root, &prod)), "groups nested 30 deep fail closed");
    assert!(destructive(&cats(&deep_groups, &root, &root, &prod)));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(ps_cats("cmd /c if 1==1 if 1==1 echo x", &root, &root, &prod).is_empty());
}

/// Ordinary commands a chat runs every day still pass.
#[test]
fn everyday_commands_still_pass() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"cd D:\x; git status",
        "npm run build",
        "bun test tests/unit",
        "cargo test -p ppm-server smart_approval",
        r"Remove-Item -Recurse -Force node_modules, dist",
        r"Get-ChildItem -Recurse | Where-Object { $_.Length -gt 1MB } | Select-Object FullName",
        r"$files = Get-ChildItem src -Filter *.ts; foreach ($f in $files) { Write-Host $f.Name }",
        r"if (-not (Test-Path build)) { New-Item -ItemType Directory build | Out-Null }",
        r"git log --oneline -5; git diff --stat",
        r"dotnet build -c Release",
        r#"Start-Process -FilePath npm -ArgumentList 'run','dev' -NoNewWindow"#,
        r"cmd /c npm run build",
    ] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive (powershell): {cmd}");
    }
    for cmd in [
        "cd /tmp && ls -la",
        "npm run build && npm test",
        "git add -A && git commit -m 'fix: x (y)'",
        "rm -rf node_modules dist build",
        "python -m pytest -q tests/",
        "for f in src/*.ts; do echo \"$f\"; done",
        "echo \"build $(date +%F)\" > out.txt",
        "VERSION=$(node -p \"require('./package.json').version\") && echo $VERSION",
        // (`find .` from the project root itself counts as deleting the root: over-blocking, kept on purpose.)
        "find build -name '*.log' -mtime +7 -delete",
        "(cd web && bun install)",
    ] {
        assert!(cats(cmd, &root, &root, &prod).is_empty(), "false positive (bash): {cmd}");
    }
}

/// Provider paths, `-Path:` values, more delete programs and every `~` form.
#[test]
fn provider_paths_path_params_more_delete_programs_and_tilde_forms() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    for cmd in [
        r"Remove-Item -Recurse -Force HKCU:\Software\X",
        r"Remove-Item -Recurse FileSystem::C:\Users\bob",
        r"New-PSDrive -Name Proj -Root C:\Users\bob -PSProvider FileSystem; Remove-Item -Recurse Proj:\x",
        r"Remove-Item -Path:C:\Users\bob\* -Recurse -Force -Filter *",
        r"ri -Recurse -Force C:\Users\bob",
        r"robocopy C:\empty C:\Users\bob /MIR",
        r"conhost cmd /c rd /s /q C:\Users\bob",
    ] {
        assert!(destructive(&ps_cats(cmd, &root, &root, &prod)), "powershell cmd={cmd}");
    }
    for cmd in ["wsl rm -rf /mnt/c/Users/bob", "cd /c/Users/bob; cd /c/work; rm -rf ~-/Documents", "rm -rf ~+/x"] {
        assert!(destructive(&cats(cmd, &root, &root, &prod)), "bash cmd={cmd}");
    }
    for cmd in [r"Remove-Item -Path:build\x -Recurse", r"robocopy src build\out /E", "ri build"] {
        assert!(ps_cats(cmd, &root, &root, &prod).is_empty(), "false positive: {cmd}");
    }
}

/// A PR body written as `"$(cat <<'EOF' … EOF)"` is still one PR command, and its text is never judged as commands;
/// anything else run inside a group is not.
#[test]
fn a_pr_body_from_a_heredoc_stays_a_pr_command() {
    let (_rt, _ht, root, _home) = fixture_dirs();
    let prod = prod_markers();
    let body = "gh pr create --title x --body \"$(cat <<'EOF'\nDon't rm -rf /opt (it's fine)\nEOF\n)\"";
    assert!(is_pr_discussion_command(body), "heredoc PR body");
    assert!(cats(body, &root, &root, &prod).is_empty(), "the body's text is not a command");
    assert!(!is_pr_discussion_command("gh pr comment 1 -b \"$(rm -rf x)\""));
    assert!(!is_pr_discussion_command("gh pr comment 1 -b x; rm y"));
}
