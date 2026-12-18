use super::*;
use std::fs;

fn put(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Marks `dir` as owned by `home`, as `claim` does for the account's own data folder.
fn own(dir: &Path, home: &Path) {
    put(&dir.join(MARKER), &serde_json::json!({ "home": home }).to_string());
}

fn walk_name() -> &'static str {
    if cfg!(windows) { "ppm-walk.exe" } else { "ppm-walk" }
}

/// A release folder with every part in place for `platform`, as `scripts/npm-packages.ts --stage` lays one out.
fn full_folder(dir: &Path, platform: &str) {
    put(&dir.join("app/scripts/extension-host/main.js"), "");
    put(&dir.join(walk_name()), "");
    let sdk = format!(
        r#"{{"name":"@anthropic-ai/claude-agent-sdk","version":"{}","optionalDependencies":{{"@anthropic-ai/claude-agent-sdk-{platform}":"9.9.9"}}}}"#,
        ppm_sdk_host::SDK_VERSION
    );
    put(&sdk_dir(dir).join("package.json"), &sdk);
    put(&cli_dir(dir, platform).join("package.json"), r#"{"version":"9.9.9"}"#);
}

#[test]
fn only_a_folder_shown_to_be_ppms_from_a_release_build_is_completed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".ppm");
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    own(&bin, &home);
    assert!(completable(&bin, &home, true), "<home>/bin, where install.sh and install.ps1 put 0.27");
    assert!(!completable(&bin, &home, false), "a debug build");
    // Another data home (a scratch run from the same binary) never completes it.
    assert!(!completable(&bin, &dir.path().join("scratch/.ppm"), true));

    // A ppm.exe dropped into a project folder beside an app/ of its own: never PPM's to complete.
    let project = dir.path().join("project");
    put(&project.join("app/index.js"), "theirs");
    assert!(!completable(&project, &home, true));
    // Marked by PPM for this home, or holding PPM's own app/: PPM's.
    own(&project, &home);
    assert!(completable(&project, &home, true));
    let folder = dir.path().join("ppm-rs");
    put(&folder.join("app/scripts/sdk-host/main.js"), "");
    put(&folder.join("app/scripts/extension-host/main.js"), "");
    own(&folder, &home);
    assert!(completable(&folder, &home, true));
    // An unclaimed folder is claimed only by the account's default data folder, which a test's scratch home is not.
    let unclaimed = dir.path().join("unclaimed");
    put(&unclaimed.join("app/scripts/sdk-host/main.js"), "");
    put(&unclaimed.join("app/scripts/extension-host/main.js"), "");
    assert!(!may_act(&unclaimed, &home));
    assert_eq!(owner(&folder), Some(home.clone()));

    let npm = dir.path().join("node_modules/@hienlh/ppm-win32-x64");
    put(&npm.join(MARKER), "{}");
    assert!(!completable(&npm, &home, true), "npm owns it");
    let cargo = dir.path().join("target/release");
    put(&cargo.join(MARKER), "{}");
    assert!(!completable(&cargo, &home, true), "cargo's output");
    let checkout = dir.path().join("checkout");
    put(&checkout.join("scripts/sdk-host/main.ts"), "");
    put(&checkout.join(MARKER), "{}");
    assert!(!completable(&checkout, &home, true), "a checkout-shaped folder");
}

#[test]
fn an_app_folder_that_is_not_ppms_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (root, bin) = (dir.path().join("package"), dir.path().join("bin"));
    put(&root.join("app/scripts/sdk-host/main.js"), "new");
    put(&bin.join("app/index.js"), "theirs");
    assert!(take(&root, &bin, "app").unwrap_err().contains("not PPM's"));
    assert_eq!(fs::read_to_string(bin.join("app/index.js")).unwrap(), "theirs");
}

#[test]
fn a_folder_is_replaced_whole_through_a_move_aside() {
    let dir = tempfile::tempdir().unwrap();
    let (new, live) = (dir.path().join("new"), dir.path().join("live"));
    put(&new.join("a.js"), "new");
    put(&live.join("a.js"), "old");
    put(&live.join("b.js"), "old");
    replace(&new, &live).unwrap();
    assert_eq!(fs::read_to_string(live.join("a.js")).unwrap(), "new");
    assert!(!live.join("b.js").exists());
    assert!(fs::read_dir(dir.path()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".parts-old-")));
}

#[test]
fn only_a_part_that_was_absent_restarts_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    full_folder(&bin, "linux-x64");
    // Out of date: there, so chats may be running on it.
    assert!(!needs_restart(&absent_parts(&[Part::App, Part::Sdk, Part::ClaudeCli], &bin)));
    // Bun the SDK host refuses counts as absent: no chat ran on it.
    assert!(needs_restart(&absent_parts(&[Part::Bun], &bin)));
    fs::remove_dir_all(bin.join("app")).unwrap();
    assert!(needs_restart(&absent_parts(&[Part::App], &bin)));
}

#[test]
fn a_binary_with_only_web_beside_it_lacks_everything_and_a_full_folder_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    put(&bin.join("web/index.html"), "");
    assert_eq!(
        missing_parts(&bin, &home, "win32-x64", true, false, false),
        vec![Part::Bun, Part::App, Part::Sdk, Part::ClaudeCli]
    );
    full_folder(&bin, "win32-x64");
    assert_eq!(missing_parts(&bin, &home, "win32-x64", true, true, false), Vec::<Part>::new());
    // A Bun on PATH that is too old is replaced by the downloaded one once it is there.
    assert_eq!(missing_parts(&bin, &home, "win32-x64", true, false, false), vec![Part::Bun]);
    put(&bun::managed_path(&home), "");
    assert_eq!(missing_parts(&bin, &home, "win32-x64", true, false, false), Vec::<Part>::new());
}

#[test]
fn a_stale_sdk_or_cli_counts_as_missing_and_a_user_cli_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    full_folder(&bin, "linux-x64");
    put(&cli_dir(&bin, "linux-x64").join("package.json"), r#"{"version":"1.0.0"}"#);
    assert_eq!(missing_parts(&bin, &home, "linux-x64", true, true, false), vec![Part::ClaudeCli]);
    assert_eq!(missing_parts(&bin, &home, "linux-x64", true, true, true), Vec::<Part>::new(), "PPM_RS_CLAUDE_CLI set");

    put(&sdk_dir(&bin).join("package.json"), r#"{"version":"0.0.1"}"#);
    assert_eq!(missing_parts(&bin, &home, "linux-x64", true, true, true), vec![Part::Sdk]);
}

#[test]
fn a_folder_ppm_does_not_own_is_only_ever_given_bun() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    fs::create_dir_all(&bin).unwrap();
    assert_eq!(missing_parts(&bin, &home, "darwin-arm64", false, false, false), vec![Part::Bun]);
    assert_eq!(missing_parts(&bin, &home, "darwin-arm64", false, true, false), Vec::<Part>::new());
}

#[test]
fn the_cli_version_is_the_one_the_sdk_pins_for_this_platform() {
    let pkg: Value = serde_json::json!({ "optionalDependencies": {
        "@anthropic-ai/claude-agent-sdk-win32-x64": "0.3.322",
        "@anthropic-ai/claude-agent-sdk-linux-x64": "0.3.321"
    }});
    assert_eq!(pinned_cli_version(&pkg, "win32-x64").as_deref(), Some("0.3.322"));
    assert_eq!(pinned_cli_version(&pkg, "linux-x64").as_deref(), Some("0.3.321"));
    assert_eq!(pinned_cli_version(&pkg, "linux-arm64"), None);
}

#[test]
fn a_part_replaces_what_is_there_and_a_package_without_it_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (root, bin) = (dir.path().join("package"), dir.path().join("bin"));
    put(&root.join("app/new.js"), "new");
    put(&bin.join("app/old.js"), "old");
    put(&bin.join("app/scripts/sdk-host/main.js"), "old");
    put(&bin.join("app/scripts/extension-host/main.js"), "old");
    take(&root, &bin, "app").unwrap();
    assert!(bin.join("app/new.js").is_file());
    assert!(!bin.join("app/old.js").exists());

    take(&root, &bin, walk_name()).unwrap();
    assert!(!bin.join(walk_name()).exists());
}

#[test]
fn stale_stages_are_swept_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    put(&dir.path().join(".parts-stage-abc/x"), "");
    put(&dir.path().join("app/keep"), "");
    sweep_stale_stages(&[dir.path().to_path_buf()]);
    assert!(!dir.path().join(".parts-stage-abc").exists());
    assert!(dir.path().join("app/keep").exists());
}
