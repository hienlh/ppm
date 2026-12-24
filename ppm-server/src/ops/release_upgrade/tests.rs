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
    if tag == "old" {
        // The live folder, owned by the test's home (`tmp`, its parent).
        let home = dir.parent().unwrap();
        put(&dir.join(crate::install_parts::MARKER), &serde_json::json!({ "home": home }).to_string());
    }
    let [exe, walk, app, web, _viewer] = parts();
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
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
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
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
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
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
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
    assert!(lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap_err().contains("every part"));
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
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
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
    let home = dir.join(".ppm");
    put(&dir.join(crate::install_parts::MARKER), &serde_json::json!({ "home": home }).to_string());
    write_json(&dir.join(PROBATION_FILE), &json!({ "from": "0.0.1", "to": crate::ops::upgrade::VERSION })).unwrap();
    count_probation_start(dir, &home);
    count_probation_start(dir, &home);
    assert_eq!(on_probation(dir, &home).map(|(f, _, n)| (f, n)), Some(("0.0.1".to_owned(), 2)));
    // Another data home neither counts nor sees the probation.
    let scratch = dir.join("scratch");
    count_probation_start(dir, &scratch);
    assert_eq!(on_probation(dir, &scratch), None);
    assert_eq!(on_probation(dir, &home).map(|(_, _, n)| n), Some(2));
    write_json(&dir.join(PROBATION_FILE), &json!({ "from": "0.0.1", "to": "9.9.9" })).unwrap();
    assert_eq!(on_probation(dir, &home), None);
    end_probation(dir);
    assert!(!dir.join(PROBATION_FILE).exists());
}

#[test]
fn an_incomplete_stage_is_dropped_not_applied() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    let (stage, _, _) = staged(&live).unwrap();
    fs::remove_dir_all(stage.join("app")).unwrap();
    assert_eq!(swap_in(&live, tmp.path()).unwrap(), None);
    assert!(!live.join(STAGE_DIR).exists());
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
}

/// A move that fails half way puts every part moved before it back: the folder is whole and old.
#[test]
fn a_failure_half_way_puts_every_part_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, incoming, outgoing) = (tmp.path().join("bin"), tmp.path().join("in"), tmp.path().join("out"));
    build(&live, "old");
    build(&incoming, "new");
    fs::create_dir_all(&outgoing).unwrap();
    let fail_web_in = |a: &Path, b: &Path| {
        if a == incoming.join("web") {
            return Err("web is held".to_owned());
        }
        fs::rename(a, b).map_err(|e| e.to_string())
    };
    let err = exchange_with(&live, &incoming, &outgoing, &fail_web_in).unwrap_err();
    assert!(err.owed.is_empty(), "{err:?}");
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert_eq!(read(&live.join("app/scripts/extension-host/main.js")), "old");
    assert_eq!(tag_of(&incoming), ("new".into(), "new".into()));
}

/// When putting back fails too, the moves still owed are returned, and `swap_in` records them and deletes nothing:
/// the old parts stay where they are until `repair` brings them back.
#[test]
fn a_stuck_put_back_is_owed_and_repaired_never_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    // Inside the release folder, as a stage and a previous build are: `repair` makes no move that leaves it.
    let live = tmp.path().join("bin");
    let (incoming, outgoing) = (live.join(".upgrade-stage/0.28.1"), live.join(".upgrade-prev-x"));
    build(&live, "old");
    build(&incoming, "new");
    fs::create_dir_all(&outgoing).unwrap();
    // `web` cannot go in, and the new `app` cannot come back out of the live folder.
    let stuck = |a: &Path, b: &Path| {
        if a == incoming.join("web") || (a == live.join("app") && b == incoming.join("app")) {
            return Err("held".to_owned());
        }
        fs::rename(a, b).map_err(|e| e.to_string())
    };
    let err = exchange_with(&live, &incoming, &outgoing, &stuck).unwrap_err();
    assert_eq!(err.owed.len(), 2, "{err:?}");
    record_owed(&live, &err.owed, &err.message);
    assert_eq!(read(&outgoing.join("app/scripts/extension-host/main.js")), "old", "the old app/ is kept");
    sweep(&live);
    assert!(outgoing.exists());
    repair(&live).unwrap();
    assert_eq!(read(&live.join("app/scripts/extension-host/main.js")), "old");
    assert!(!live.join(BROKEN_FILE).exists());
}

#[test]
fn another_data_home_never_stages_or_swaps_this_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    let scratch = tmp.path().join("scratch");
    assert!(swap_in(&live, &scratch).unwrap_err().contains("another PPM's data folder"));
    assert!(staged(&live).is_some(), "the owner's stage is left alone");
    assert!(stage_previous(&live, &scratch).is_err());
}

#[test]
fn going_back_from_a_failed_probation_sets_the_failed_build_aside_with_no_probation() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(stage_after_failed_probation(&live, tmp.path()).unwrap(), "0.28.0");
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert!(!live.join(PROBATION_FILE).exists(), "no probation for the build gone back to");
    assert_eq!(previous_version(&live), None, "the failed build is never offered to go back to");
    // The failed version is not staged again within the day.
    assert!(refuse_failed_version(&live, crate::ops::upgrade::VERSION).is_err());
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
    let stage = lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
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
    let stage = lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    assert_eq!(read(&stage.join("app").join(crate::install_parts::APP_VERSION_FILE)), "0.28.1");
}

/// A repair that gets only half way stops at the move that fails and makes none after it: run later, it finishes in
/// order, and the old `app/` ends up in the live folder, never moved away again.
#[test]
fn a_repair_that_fails_half_way_keeps_its_order_and_loses_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("bin");
    let (stage, prev) = (live.join(".upgrade-stage/0.28.1"), live.join(".upgrade-prev-x"));
    build(&live, "new");
    build(&prev, "old");
    fs::create_dir_all(&stage).unwrap();
    // Owed, in order: the new app/ back into the stage, then the old one into the live folder.
    let owed = vec![(live.join("app"), stage.join("app")), (prev.join("app"), live.join("app"))];
    record_owed(&live, &owed, "test");
    // Something sits where the first move goes: it fails, and the second must not run.
    put(&stage.join("app/blocker"), "x");
    assert!(repair(&live).is_err());
    assert_eq!(read(&live.join("app/scripts/extension-host/main.js")), "new", "the second move did not run");
    assert_eq!(read(&prev.join("app/scripts/extension-host/main.js")), "old", "the old app/ is untouched");
    assert!(live.join(BROKEN_FILE).exists());
    // A swap meanwhile leaves the stage alone: the owed move still has somewhere to go.
    assert_eq!(swap_in(&live, tmp.path()).unwrap(), None);
    assert!(stage.exists());
    // The blocker gone, the next repair makes both moves in order.
    fs::remove_dir_all(stage.join("app")).unwrap();
    repair(&live).unwrap();
    assert_eq!(read(&live.join("app/scripts/extension-host/main.js")), "old");
    assert!(!live.join(BROKEN_FILE).exists());
    // And once more, with nothing owed: nothing moves.
    repair(&live).unwrap();
    assert_eq!(read(&live.join("app/scripts/extension-host/main.js")), "old");
}

/// The record cannot send a move outside the folder, `..` included.
#[test]
fn repair_ignores_a_move_that_leaves_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("bin");
    build(&live, "old");
    let escape = live.join("..").join("elsewhere");
    record_owed(&live, &[(live.join("web"), escape.clone())], "test");
    repair(&live).unwrap();
    assert!(live.join("web/index.html").exists());
    assert!(!tmp.path().join("elsewhere").exists());
}

/// A viewer page the way a build carries it (`console-host/ui/`), saying which build it is.
fn viewer(dir: &Path, tag: &str) {
    put(&dir.join(viewer_package::PART).join("ui/index.html"), tag);
}

fn viewer_tag(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(viewer_package::PART).join("ui/index.html")).ok()
}

#[test]
fn the_viewer_page_is_a_part_and_optional() {
    assert_eq!(parts()[4], "console-host");
    assert!(optional("console-host") && parts()[..4].iter().all(|p| !optional(p)));
}

/// The viewer goes in with the other parts and the one it replaces is kept with the previous build.
#[test]
fn a_release_carrying_the_viewer_swaps_it_in_with_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    viewer(&live, "old");
    build(&pkg, "new");
    viewer(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(viewer_tag(&live).as_deref(), Some("new"));
    let (prev, _) = previous(&live).unwrap();
    assert_eq!(viewer_tag(&prev).as_deref(), Some("old"), "kept to go back to");
    // Going back brings the old viewer back with the old build.
    stage_previous(&live, tmp.path()).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(viewer_tag(&live).as_deref(), Some("old"));
}

/// A release without the viewer (another platform, or one from before it carried it), or a stage whose viewer failed
/// its check, swaps the rest and leaves the folder's viewer where it is.
#[test]
fn a_release_without_the_viewer_leaves_the_folders_own() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    viewer(&live, "old");
    build(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(tag_of(&live), ("new".into(), "new".into()));
    assert_eq!(viewer_tag(&live).as_deref(), Some("old"));
    // And a folder that never had one gets none from a release without one.
    let (bare, pkg2) = (tmp.path().join("bare"), tmp.path().join("package2"));
    let home = tmp.path().join("home2");
    put(&bare.join(crate::install_parts::MARKER), &serde_json::json!({ "home": home }).to_string());
    build(&bare, "x");
    build(&pkg2, "new");
    lay_out_stage(&bare, &pkg2, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    swap_in(&bare, &home).unwrap();
    assert_eq!(viewer_tag(&bare), None);
}

/// The viewer moves with the others: when a later part cannot go in, the viewer already exchanged is put back too.
#[test]
fn a_failure_after_the_viewer_puts_the_old_viewer_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, incoming, outgoing) = (tmp.path().join("bin"), tmp.path().join("in"), tmp.path().join("out"));
    build(&live, "old");
    viewer(&live, "old");
    build(&incoming, "new");
    viewer(&incoming, "new");
    fs::create_dir_all(&outgoing).unwrap();
    // The viewer is the last part: fail it, so every part before it is put back as well.
    let fail_viewer_in = |a: &Path, b: &Path| {
        if a == incoming.join(viewer_package::PART) {
            return Err("console-host is held".to_owned());
        }
        fs::rename(a, b).map_err(|e| e.to_string())
    };
    let err = exchange_with(&live, &incoming, &outgoing, &fail_viewer_in).unwrap_err();
    assert!(err.owed.is_empty(), "{err:?}");
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert_eq!(viewer_tag(&live).as_deref(), Some("old"));
    assert_eq!(viewer_tag(&incoming).as_deref(), Some("new"));
}
/// A folder first laid out without the viewer (`install_parts` completes `app/` and `ppm-walk` only) gets it from the
/// next release that carries it; going back to the build without one leaves it (the viewer does not depend on PPM's
/// version, and the service only takes a newer one anyway).
#[test]
fn a_folder_without_the_viewer_gets_it_from_the_next_release() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    build(&pkg, "new");
    viewer(&pkg, "new");
    lay_out_stage(&live, &pkg, "0.28.0", "0.28.1", Kind::Upgrade, true).unwrap();
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(viewer_tag(&live).as_deref(), Some("new"));
    assert_eq!(swap_back(&live).unwrap(), "0.28.0");
    assert_eq!(tag_of(&live), ("old".into(), "old".into()));
    assert_eq!(viewer_tag(&live).as_deref(), Some("new"), "a build without one leaves the folder's own");
}
/// The signed viewer package this repository carries, copied into `<dir>/console-host/ui`.
fn signed_viewer(dir: &Path) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../native/ppm-console-host/ui");
    let ui = dir.join(viewer_package::PART).join("ui");
    fs::create_dir_all(&ui).unwrap();
    for e in fs::read_dir(&src).unwrap().flatten() {
        fs::copy(e.path(), ui.join(e.file_name())).unwrap();
    }
}

/// What `stage` does after laying out: the viewer is checked, and one that fails is left out and noted.
fn check_viewer(stage: &Path) -> Option<String> {
    let why = viewer_package::keep_only_if_signed(stage)?;
    note_viewer_skipped(stage, &why).unwrap();
    Some(why)
}

/// A viewer that fails its check: the reason names the file (it goes into the WARN line), the swap leaves the notice
/// the next start's restart news carries, word for word, once, and only for the build the swap put in place.
#[test]
fn a_viewer_that_fails_its_check_is_named_and_the_person_is_told_after_the_swap() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, pkg) = (tmp.path().join("bin"), tmp.path().join("package"));
    build(&live, "old");
    viewer(&live, "old");
    build(&pkg, "new");
    signed_viewer(&pkg);
    fs::write(pkg.join("console-host/ui/viewer-DISK1l6A.css"), "body{}").unwrap();
    let to = crate::ops::upgrade::VERSION;
    let stage = lay_out_stage(&live, &pkg, "0.0.1", to, Kind::Upgrade, true).unwrap();
    let why = check_viewer(&stage).expect("the changed file fails");
    assert!(why.contains("viewer-DISK1l6A.css"), "{why}");
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(viewer_tag(&live).as_deref(), Some("old"), "the folder keeps its viewer");
    // Another data home is told nothing and takes nothing away.
    assert_eq!(take_notice(&live, &tmp.path().join("scratch")), None);
    assert_eq!(take_notice(&live, tmp.path()).as_deref(), Some(VIEWER_NOT_UPDATED));
    assert_eq!(VIEWER_NOT_UPDATED, "Console viewer not updated: signature check failed; it keeps the previous version");
    assert_eq!(take_notice(&live, tmp.path()), None, "told once");
}

/// A manifest whose signature does not match is named too.
#[test]
fn a_viewer_with_a_changed_manifest_names_the_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    signed_viewer(tmp.path());
    let manifest = tmp.path().join("console-host/ui/manifest.json");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("1.0.3", "1.0.4")).unwrap();
    let why = viewer_package::keep_only_if_signed(tmp.path()).unwrap();
    assert!(why.contains("manifest.json"), "{why}");
}

/// A notice left for another version (a swap whose build never started, then a different one) is dropped, not told.
#[test]
fn a_notice_for_another_version_is_not_told() {
    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("bin");
    build(&live, "old");
    write_json(&live.join(NOTICE_FILE), &json!({ "to": "0.0.0-other", "notice": VIEWER_NOT_UPDATED })).unwrap();
    assert_eq!(take_notice(&live, tmp.path()), None);
    assert!(!live.join(NOTICE_FILE).exists());
}

/// Nothing remembers a failed viewer: the next release's viewer is checked afresh and goes in when it passes, and
/// that swap tells nothing.
#[test]
fn the_next_upgrade_tries_the_viewer_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (live, bad, good) = (tmp.path().join("bin"), tmp.path().join("bad"), tmp.path().join("good"));
    build(&live, "old");
    viewer(&live, "old");
    build(&bad, "new");
    signed_viewer(&bad);
    fs::write(bad.join("console-host/ui/index.html"), "x").unwrap();
    let stage = lay_out_stage(&live, &bad, "0.0.1", "0.0.2", Kind::Upgrade, true).unwrap();
    assert!(check_viewer(&stage).is_some());
    swap_in(&live, tmp.path()).unwrap();
    assert_eq!(viewer_tag(&live).as_deref(), Some("old"));

    build(&good, "newer");
    signed_viewer(&good);
    let to = crate::ops::upgrade::VERSION;
    let stage = lay_out_stage(&live, &good, "0.0.2", to, Kind::Upgrade, true).unwrap();
    assert_eq!(check_viewer(&stage), None, "the signed viewer passes");
    swap_in(&live, tmp.path()).unwrap();
    assert!(viewer_package::verify(&live.join("console-host/ui")).is_ok(), "the signed viewer is in place");
    assert_eq!(take_notice(&live, tmp.path()), None, "a swap that kept nothing back tells nothing");
}
