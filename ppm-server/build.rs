fn main() {
    println!("cargo:rerun-if-env-changed=LIBSQLITE3_SYS_USE_PKG_CONFIG");
    println!("cargo:rustc-check-cfg=cfg(ppm_bundled_sqlite)");
    // `ppm-server` enables `rusqlite/bundled` on all targets, which compiles `libsqlite3-sys`'s
    // locked SQLite amalgamation unless `LIBSQLITE3_SYS_USE_PKG_CONFIG` overrides it to an
    // external system library. Only enable audited bundled-amalgamation descriptor inspection
    // when the locked bundled amalgamation is actually being compiled.
    let use_pkg_config = std::env::var_os("LIBSQLITE3_SYS_USE_PKG_CONFIG")
        .is_some_and(|v| v != "0");
    if !use_pkg_config {
        println!("cargo:rustc-cfg=ppm_bundled_sqlite");
    }
    embed_build_sha();
}

/// `PPM_BUILD_SHA`: the commit this binary was built from, so a dev build whose version was not bumped can still be told
/// apart from the release it shares a version with (restart news, `ppm_status`, `ppm --version`). A build with no git
/// (a source tarball) can pass it in the environment; with neither, the binary names no build.
fn embed_build_sha() {
    println!("cargo:rerun-if-env-changed=PPM_BUILD_SHA");
    let given = std::env::var("PPM_BUILD_SHA").ok().map(|s| s.trim().to_owned()).filter(|s| is_sha(s));
    let sha = given.or_else(|| git(&["rev-parse", "--short=9", "HEAD"]).filter(|s| is_sha(s)));
    if let Some(sha) = sha {
        println!("cargo:rustc-env=PPM_BUILD_SHA={sha}");
    }
    // Built again when HEAD moves: the files git keeps HEAD and its branch in (a worktree's HEAD is its own, the branch's
    // ref is shared), only those that exist, since cargo treats a missing path as always changed.
    let mut watched: Vec<String> = Vec::new();
    for name in ["HEAD", "packed-refs"] {
        watched.extend(git(&["rev-parse", "--git-path", name]));
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.extend(git(&["rev-parse", "--git-path", &branch]));
    }
    for path in watched {
        if std::path::Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}

fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}
