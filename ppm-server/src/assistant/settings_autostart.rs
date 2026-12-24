//! Auto-start, for the PPM Assistant: read only. It is turned on and off with `ppm autostart enable|disable` and
//! nothing else (docs/deviations.md: no Settings pane, no route), so the row reads and every write is refused with the
//! command.
//!
//! The read is two small files and nothing more: PPM's own record of the registration (`autostart.json`, written by
//! `ppm autostart enable`) and the file the system starts PPM from (the launchd plist, the systemd user unit, or the
//! Task Scheduler launcher). No `launchctl`, `systemctl` or `schtasks` is run, so it says "registered", not "running":
//! a unit removed by hand outside PPM still reads as off, one disabled by hand outside PPM may still read as on.
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::{put, Base};
use crate::supervisor::autostart::{self as autostart, AutoStartPlatform};
use rusqlite::Connection;
use serde_json::json;
use std::path::Path;

const CLI: &str = "Auto-start is turned on and off only with `ppm autostart enable` or `ppm autostart disable` on this machine: give the user the command, never run it yourself.";

/// Whether PPM recorded an auto-start registration in `user_home` and the file the system starts it from is there.
pub(crate) fn registered(user_home: &Path, platform: AutoStartPlatform) -> bool {
    let recorded = autostart::load_metadata(user_home).is_some_and(|m| m.enabled);
    let unit_there = match platform {
        AutoStartPlatform::Darwin => autostart::get_plist_path(user_home).is_file(),
        AutoStartPlatform::Linux => autostart::get_service_path(user_home).is_file(),
        AutoStartPlatform::Win32 => autostart::get_launcher_path(user_home).is_file() || autostart::get_vbs_path(user_home).is_file(),
    };
    recorded && unit_there
}

fn read_now() -> bool {
    match (autostart::user_home_dir(), AutoStartPlatform::current()) {
        (Ok(home), Some(platform)) => registered(&home, platform),
        _ => false,
    }
}

pub(super) fn rows(_db: &Connection) -> Vec<Entry> {
    vec![Base::direct("general.autostart", "general", "General → Start PPM when this computer starts (read only: `ppm autostart`)", Spec::Boolean)
        // Never called: `never` refuses every value first. Kept off the settings route's allowlist all the same.
        .with(|_| json!(read_now()), |_, v| put("/api/autostart", json!({"enabled": v})))
        .never(|_| Some("Auto-start has no Settings pane: it is changed only from the command line."))
        .reached_by(CLI.to_owned())
        .noted("Read from the files PPM registered, not from the system: registered, not necessarily running.")]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::Lookup;
    use crate::assistant::settings_entries::lookup;

    #[test]
    fn registered_needs_both_ppms_record_and_the_unit_file() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for p in [AutoStartPlatform::Darwin, AutoStartPlatform::Linux, AutoStartPlatform::Win32] {
            assert!(!registered(h, p), "nothing registered");
        }
        let meta = autostart::metadata_path(h);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        let record = |enabled: bool| {
            json!({"enabled": enabled, "platform": "linux", "servicePath": "x", "createdAt": "2026-12-25T00:00:00Z",
                   "config": {"port": 8080, "host": "0.0.0.0", "share": false, "profile": null, "minimal": false}})
        };
        std::fs::write(&meta, record(true).to_string()).unwrap();
        assert!(autostart::load_metadata(h).is_some(), "the test's record parses as PPM writes it");
        assert!(!registered(h, AutoStartPlatform::Linux), "a record alone, with no unit file");
        let unit = autostart::get_service_path(h);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "[Unit]\n").unwrap();
        assert!(registered(h, AutoStartPlatform::Linux));
        assert!(!registered(h, AutoStartPlatform::Darwin), "another platform's file is not this one's");
        std::fs::write(&meta, record(false).to_string()).unwrap();
        assert!(!registered(h, AutoStartPlatform::Linux), "the record says disabled");
    }

    #[test]
    fn the_row_reads_and_never_writes() {
        let db = Connection::open_in_memory().unwrap();
        let Lookup::Setting(row) = lookup(&db, "general.autostart") else { panic!("a setting") };
        assert!((row.read)(&db).is_boolean());
        for v in [json!(true), json!(false)] {
            assert!((row.never.unwrap())(&v).is_some(), "{v} is refused");
        }
        assert!(row.after_never().contains("ppm autostart enable"));
        assert!(!crate::assistant::settings_route::SETTINGS_ROUTES.iter().any(|(_, p)| p.contains("autostart")), "no route to change it");
    }
}
