use super::*;
use std::path::PathBuf;

/// The viewer package this repository carries (`native/ppm-console-host/ui`, signed with the release key), copied
/// into `to` so a test may change it.
fn real_viewer(to: &Path) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../native/ppm-console-host/ui");
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(&src).unwrap().flatten() {
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
    to.to_path_buf()
}

#[test]
fn the_viewer_this_repository_carries_passes_the_services_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let ui = real_viewer(&tmp.path().join("ui"));
    assert_eq!(verify(&ui).unwrap(), "1.0.3");
}

#[test]
fn a_changed_manifest_fails_the_signature_before_anything_else() {
    let tmp = tempfile::tempdir().unwrap();
    let ui = real_viewer(&tmp.path().join("ui"));
    let manifest = fs::read_to_string(ui.join(MANIFEST)).unwrap();
    fs::write(ui.join(MANIFEST), manifest.replace("1.0.3", "9.0.0")).unwrap();
    assert!(verify(&ui).unwrap_err().contains("not signed"));
}

#[test]
fn a_changed_file_an_unlisted_file_or_a_missing_signature_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let ui = real_viewer(&tmp.path().join("a"));
    fs::write(ui.join("index.html"), "<p>not the signed page</p>").unwrap();
    assert!(verify(&ui).unwrap_err().contains("index.html"));

    let ui = real_viewer(&tmp.path().join("b"));
    fs::write(ui.join("extra.js"), "alert(1)").unwrap();
    assert!(verify(&ui).unwrap_err().contains("not in the manifest"));

    let ui = real_viewer(&tmp.path().join("c"));
    fs::remove_file(ui.join(SIGNATURE)).unwrap();
    assert!(verify(&ui).is_err());
}

#[test]
fn a_stage_keeps_a_signed_viewer_and_drops_one_that_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let good = tmp.path().join("good");
    real_viewer(&good.join(PART).join("ui"));
    assert_eq!(keep_only_if_signed(&good), None);
    assert!(good.join(PART).join("ui").join(MANIFEST).is_file());

    let bad = tmp.path().join("bad");
    let ui = real_viewer(&bad.join(PART).join("ui"));
    fs::write(ui.join("index.html"), "x").unwrap();
    assert!(keep_only_if_signed(&bad).is_some());
    assert!(!bad.join(PART).exists(), "the failing viewer is out of the stage");

    let extra = tmp.path().join("extra");
    real_viewer(&extra.join(PART).join("ui"));
    fs::write(extra.join(PART).join("run.ps1"), "x").unwrap();
    assert!(keep_only_if_signed(&extra).unwrap().contains("more than ui"));
    assert!(!extra.join(PART).exists());

    // A stage with no viewer (another platform, or a release from before it carried one) is left as it is.
    assert_eq!(keep_only_if_signed(&tmp.path().join("none")), None);
}
