//! Whisper's GPU, as the Assistant's `settings_get`/`settings_set` see it (TS `whisper-gpu-state.ts`, Settings → Voice
//! → "Use GPU"). The switch is `<ppm dir>/whisper/gpu.json`'s `useGpu`, read by every transcription: off adds `-ng`, so
//! a CUDA or Metal build runs on the CPU; on (the default) lets a GPU run that fails be retried once on the CPU.
//!
//! - `voice.whisper.use_gpu` — the switch. Direct in both directions: it only trades speed (measured on an RTX 4070, a
//!   3 s clip took 0.85 s on the GPU and 5.6 s on the CPU) and touches nothing the user did not ask Whisper to read.
//! - the `gpu` part of `settings_get`'s `whisper` block (area `voice`), read-only: the build installed (`cuda`, `metal`,
//!   `cpu`), the backend whisper.cpp really chose when it was last probed and on which device, and the last GPU failure
//!   that sent a run to the CPU. Which build is installed changes with `settings_install` (component `whisper`).
use super::settings_catalog::{Entry, Spec, WriteCall};
use super::settings_entries::Base;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(crate) const USE_GPU_KEY: &str = "voice.whisper.use_gpu";
const GPU_ROUTE: &str = "/api/speech/gpu";

/// The PPM folder a settings connection belongs to: the database file sits at its top (`ppm-rs.db`, `ppm-rs.dev.db`).
/// `None` for an in-memory database, which reads the defaults.
fn home_of(db: &Connection) -> Option<PathBuf> {
    db.path().filter(|p| !p.is_empty()).and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
}

/// The `settings_set` row for "Use GPU".
pub(super) fn gpu_rows() -> Vec<Entry> {
    vec![Base::direct(USE_GPU_KEY, "voice", "Voice Input → Speech to text → Use GPU", Spec::Boolean).with(
        |db| json!(home_of(db).map_or(true, |home| crate::speech::gpu::gpu_preference(&home))),
        |_, v| WriteCall { method: "POST", path: GPU_ROUTE.into(), body: json!({ "useGpu": v }) },
    )]
}

/// The read-only GPU state for the `whisper` block. Never the binary's path: it would name the user's home folder.
pub(crate) fn gpu_block(home: &Path) -> Value {
    let file = crate::speech::gpu::read_gpu_file(home);
    let platform = crate::speech::catalog::current_platform();
    let binary = crate::speech::catalog::find_whisper_binary(home, platform);
    json!({
        "useGpu": file.use_gpu != Some(false),
        "setWith": USE_GPU_KEY,
        "installedBuild": crate::speech::gpu::installed_build(binary.as_ref()),
        "probe": file.probe.as_ref().map(|p| json!({"build": p.build, "backend": p.backend, "device": p.device, "at": p.at, "error": p.error})),
        "lastFailure": file.last_failure.as_ref().map(|f| json!({"at": f.at, "message": f.message})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn entry(db: &Connection) -> Box<Entry> {
        match lookup(db, USE_GPU_KEY) {
            Lookup::Setting(e) => e,
            _ => panic!("{USE_GPU_KEY} is not a setting"),
        }
    }

    fn file_db(home: &Path) -> Connection {
        let db = Connection::open(home.join("ppm-rs.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS projects(name TEXT, path TEXT, sort_order INTEGER);",
        )
        .unwrap();
        db
    }

    #[test]
    fn use_gpu_reads_gpu_json_beside_the_database_and_writes_the_panes_route() {
        let home = tempfile::tempdir().unwrap();
        let db = file_db(home.path());
        let e = entry(&db);
        assert_eq!((e.read)(&db), json!(true), "on until switched off");
        crate::speech::gpu::set_gpu_preference(home.path(), false);
        assert_eq!((e.read)(&db), json!(false));
        let call = (e.write)(&db, &json!(true));
        assert_eq!((call.method, call.path.as_str(), call.body), ("POST", GPU_ROUTE, json!({"useGpu": true})));
        assert!(crate::assistant::settings_route::SETTINGS_ROUTES.contains(&("POST", GPU_ROUTE)), "the write must be a route the Assistant may call");
    }

    #[test]
    fn use_gpu_is_direct_both_ways_and_an_in_memory_database_reads_the_default() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL); CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER);").unwrap();
        let e = entry(&db);
        assert_eq!((e.read)(&db), json!(true));
        assert_eq!(change_tier(&e, &json!(true), &json!(false)), Tier::Direct);
        assert_eq!(change_tier(&e, &json!(false), &json!(true)), Tier::Direct);
    }

    #[test]
    fn the_gpu_block_names_the_probe_and_the_failure_but_never_a_path() {
        let home = tempfile::tempdir().unwrap();
        let empty = gpu_block(home.path());
        // A whisper-cli on this host's PATH reads as the "system" build, so the expectation follows the host.
        let build = if crate::speech::catalog::find_system_binary().is_some() { json!("system") } else { Value::Null };
        assert_eq!((empty["useGpu"].clone(), empty["probe"].clone(), empty["installedBuild"].clone()), (json!(true), Value::Null, build));
        std::fs::create_dir_all(home.path().join("whisper")).unwrap();
        std::fs::write(
            home.path().join("whisper").join("gpu.json"),
            r#"{"useGpu":false,"probe":{"binary":"C:\\Users\\someone\\.ppm\\whisper\\bin\\whisper-cli.exe","build":"cuda","backend":"cuda","device":"NVIDIA GeForce RTX 4070","at":"2026-11-24T15:50:09.444Z"},"lastFailure":{"at":"2026-12-12T09:00:00Z","message":"CUDA error"}}"#,
        )
        .unwrap();
        let block = gpu_block(home.path());
        assert_eq!(block["useGpu"], json!(false));
        assert_eq!(block["probe"]["backend"], json!("cuda"));
        assert_eq!(block["probe"]["device"], json!("NVIDIA GeForce RTX 4070"));
        assert_eq!(block["lastFailure"]["message"], json!("CUDA error"));
        assert!(!block.to_string().contains("someone"), "no path in {block}");
    }
}
