//! Which variants `design_screenshot` can name: the canvas shows five, design.json may list more.
use super::capture::capture_design_shots_with;
use std::time::Duration;

/// A design whose design.json lists ten variants; every file is on disk.
fn ten_variant_design() -> (tempfile::TempDir, std::path::PathBuf, crate::Server) {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    let design = proj.join("designs").join("wide");
    std::fs::create_dir_all(&design).unwrap();
    let names = ["index", "b", "c", "d", "e", "f", "g", "h", "i", "phone"];
    let listed: Vec<String> = names
        .iter()
        .map(|n| format!(r#"{{"file":"{n}.html","label":"{n}"}}"#))
        .collect();
    std::fs::write(
        design.join("design.json"),
        format!(r#"{{"title":"Wide","entry":"index.html","variants":[{}]}}"#, listed.join(",")),
    )
    .unwrap();
    for n in names {
        std::fs::write(design.join(format!("{n}.html")), "<html><h1>x</h1></html>").unwrap();
    }
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(&home);
    (dir, proj, server)
}

async fn capture(
    server: &crate::Server,
    proj: &std::path::Path,
    wanted: Option<&[String]>,
) -> Result<Vec<super::capture::CapturedShot>, String> {
    // No server port: a request that passes variant validation stops here, before any browser starts.
    capture_design_shots_with(
        server,
        proj.to_str().unwrap(),
        "wide",
        wanted,
        None,
        None,
        Duration::from_secs(5),
        Duration::from_millis(0),
    )
    .await
}

const NOT_LISTENING: &str = "PPM's server is not listening, so the design cannot be rendered.";

#[tokio::test]
async fn a_variant_past_the_canvas_cap_can_be_named() {
    let (_dir, proj, server) = ten_variant_design();
    for file in ["f.html", "phone.html"] {
        let err = capture(&server, &proj, Some(&[file.to_owned()])).await.unwrap_err();
        assert_eq!(err, NOT_LISTENING, "{file} must pass variant validation");
    }
}

#[tokio::test]
async fn default_selection_is_the_five_the_canvas_shows() {
    let (_dir, proj, server) = ten_variant_design();
    // Five pass validation (and stop at the missing port); a default of ten would be refused first.
    assert_eq!(capture(&server, &proj, None).await.unwrap_err(), NOT_LISTENING);
}

#[tokio::test]
async fn unknown_variant_error_lists_every_listed_file_and_the_cap_warning() {
    let (_dir, proj, server) = ten_variant_design();
    let err = capture(&server, &proj, Some(&["nope.html".to_owned()])).await.unwrap_err();
    assert!(err.contains(r#"has no variant "nope.html""#), "{err}");
    assert!(err.contains("index.html, b.html, c.html, d.html, e.html, f.html, g.html, h.html, i.html, phone.html"), "{err}");
    assert!(err.contains("design.json lists 10 variants; only the first 5 are shown."), "{err}");
}

#[test]
fn hidden_variants_are_the_listed_files_past_the_cap_that_exist() {
    let (_dir, proj, _server) = ten_variant_design();
    let design = proj.join("designs").join("wide");
    std::fs::remove_file(design.join("h.html")).unwrap();
    let hidden = crate::design_crud::store::hidden_variants(&design, "wide").unwrap();
    let files: Vec<&str> = hidden.iter().map(|(f, _)| f.as_str()).collect();
    assert_eq!(files, ["f.html", "g.html", "i.html", "phone.html"]);
}
