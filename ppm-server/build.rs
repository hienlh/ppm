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
}
