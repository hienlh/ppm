use super::*;

fn put(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// A folder holding one build's parts, each file saying which build it is.
fn build(dir: &Path, tag: &str) {
    let [exe, walk, app, web] = parts();
    put(&dir.join(exe), tag);
    put(&dir.join(walk), tag);
    put(&dir.join(app).join("scripts/extension-host/main.js"), tag);
    put(&dir.join(web).join("index.html"), tag);
}

fn tag_of(dir: &Path) -> (String, String) {
    (read(&dir.join(parts()[0])), read(&dir.join("web/index.html")))
}

#[test]
fn a_staged_release_swaps_in_and_the_previous_build_is_kept_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    put(&live.join("node_modules/@anthropic-ai/claude-agent-sdk/package.json"), "{}");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    assert_eq!(staged(&live).map(|(_, f, t)| (f, t)), Some(("0.28.0".into(), "0.28.1".into())));
    assert_eq!(tag_of(&live), ("old".into(), "old".into()), "staging touches nothing live");

    assert_eq!(swap_in(&live, tmp.path()).unwrap(), Some(("0.28.0".into(), "0.28.1".into())));
    assert_eq!(tag_of(&live), ("new".into(), "new".into()));
    assert!(live.join("node_modules/@anthropic-ai/claude-agent-sdk/package.json").is_file(), "the SDK is not swapped");
    assert!(staged(&live).is_none() && !live.join(STAGE_DIR).exists());
    assert_eq!(previous_version(&live).as_deref(), Some("0.28.0"));
    let rec: Value = serde_json::from_str(&read(&live.join(PROBATION_FILE))).unwrap();
    assert_eq!((rec["from"].as_str(), rec["to"].as_str()), (Some("0.28.0"), Some("0.28.1")));
    assert_eq!(swap_in(&live, tmp.path()).unwrap(), None, "nothing staged any more");
}

#[test]
fn a_failed_new_build_is_swapped_back_and_its_parts_are_set_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    swap_in(&live, tmp.path()).unwrap();

    assert_eq!(swap_back(&live).unwrap(), "0.28.0");
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert!(!live.join(PROBATION_FILE).exists());
    assert_eq!(previous_version(&live), None, "nothing left to go back to");
    assert!(swap_back(&live).is_err());
}

#[test]
fn going_back_by_hand_stages_the_previous_build_and_keeps_the_one_it_leaves() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    swap_in(&live, tmp.path()).unwrap();

    let version = stage_previous(&live, tmp.path()).unwrap();
    assert_eq!(version, "0.28.0");
    assert_eq!(previous_version(&live).as_deref(), Some("0.28.0"), "copied, so the previous build stays whole until the swap");
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    // `VERSION` is what the running build calls itself; the stage recorded it as `from`.
    assert_eq!(previous_version(&live).as_deref(), Some(crate::ops::upgrade::VERSION));
}

#[test]
fn a_release_without_its_binary_or_web_is_not_staged() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    put(&pkg.join("web/index.html"), "new");
    assert!(lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap_err().contains("has no"));
}

#[test]
fn a_sweep_removes_old_builds_and_keeps_the_one_the_pointer_names() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    put(&live.join(".upgrade-prev-stale/ppm"), "x");
    put(&live.join(".upgrade-failed-stale/ppm"), "x");
    put(&live.join(".upgrade-something-else/keep"), "x");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert!(!live.join(".upgrade-prev-stale").exists() && !live.join(".upgrade-failed-stale").exists());
    assert!(live.join(".upgrade-something-else/keep").exists());
    assert_eq!(previous_version(&live).as_deref(), Some("0.28.0"));
}

#[test]
fn a_pointer_naming_a_folder_outside_is_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("bin");
    build(&live, "old");
    build(&tmp.path().join("elsewhere"), "x");
    write_json(&live.join(PREV_POINTER), &json!({ "dir": "../elsewhere", "version": "0.1.0" })).unwrap();
    assert_eq!(previous_version(&live), None);
}

#[test]
fn only_the_build_the_swap_named_serves_the_probation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_json(&dir.join(PROBATION_FILE), &json!({ "from": "0.0.1", "to": crate::ops::upgrade::VERSION })).unwrap();
    assert_eq!(on_probation(dir).map(|(f, _, n)| (f, n)), Some(("0.0.1".to_owned(), 1)));
    assert_eq!(on_probation(dir).map(|(_, _, n)| n), Some(2), "each start is counted");
    write_json(&dir.join(PROBATION_FILE), &json!({ "from": "0.0.1", "to": "9.9.9" })).unwrap();
    assert_eq!(on_probation(dir), None);
    end_probation(dir);
    assert!(!dir.join(PROBATION_FILE).exists());
}

#[test]
fn a_part_that_cannot_move_leaves_the_folder_whole_and_no_stage_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    let (stage, _, _) = staged(&live).unwrap();
    // `web` cannot go in: a file stands where the staged folder's index would be read from.
    fs::remove_dir_all(stage.join("web")).unwrap();
    fs::write(stage.join("web"), "not a folder").unwrap();
    assert_eq!(swap_in(&live, tmp.path()).unwrap(), None, "an incomplete stage is dropped, not applied");
    assert!(!live.join(STAGE_DIR).exists());
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
}

#[test]
fn an_exchange_that_cannot_start_moves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, incoming, outgoing) = (tmp.path().join("bin"), tmp.path().join("in"), tmp.path().join("out"));
    build(&live, "old");
    build(&incoming, "new");
    // `outgoing` is a file, so not even the first live part can be moved aside.
    fs::write(&outgoing, "not a folder").unwrap();
    assert!(exchange(&live, &incoming, &outgoing).is_err());
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert_eq!(tag_of(&incoming), ("new".into(), "new".into()));
}

#[test]
fn a_stage_older_than_its_lifetime_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    let stage = lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    write_json(&stage.join(STAGE_RECORD), &json!({ "from": "0.28.0", "to": "0.28.1", "at": 1 })).unwrap();
    assert_eq!(swap_in(&live, tmp.path()).unwrap(), None);
    assert!(!live.join(STAGE_DIR).exists());
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
}

#[test]
fn a_staged_app_records_the_version_it_belongs_to() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    let stage = lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", true).unwrap();
    assert_eq!(read(&stage.join("app").join(crate::install_parts::APP_VERSION_FILE)), "0.28.1");
}
