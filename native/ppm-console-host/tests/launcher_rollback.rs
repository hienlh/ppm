//! The launcher against real processes: an install folder with versioned cores, where a "core" is
//! a small Windows program copied under the core's name. `whoami launched` fails at once (exit 1),
//! like a core that cannot start; `cmd launched` with no input ends cleanly (exit 0), like a run
//! ended by `off`. No service, no SCM, nothing installed: the launcher's loop is run directly.

#![cfg(windows)]

use ppm_console_host::launcher_state::LauncherState;
use ppm_console_host::lifecycle::StopSignal;
use ppm_console_host::windows::launcher::{core_exe, run_in};
use std::path::{Path, PathBuf};

fn temp_install(tag: &str) -> PathBuf {
    let mut n = [0u8; 6];
    getrandom::getrandom(&mut n).unwrap();
    let dir = std::env::temp_dir().join(format!("ppm-launcher-{tag}-{}", n.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put_core(program: &Path, version: &str, from: &str) {
    let exe = core_exe(program, version).unwrap();
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::copy(from, exe).unwrap();
}

const FAILS: &str = r"C:\Windows\System32\whoami.exe";
const ENDS_CLEANLY: &str = r"C:\Windows\System32\cmd.exe";

#[test]
fn a_new_core_that_keeps_failing_is_rolled_back_to_the_previous_one() {
    let program = temp_install("rollback");
    put_core(&program, "1.0.0", ENDS_CLEANLY);
    put_core(&program, "1.1.0", FAILS);
    let state_file = program.join("launcher.json");
    LauncherState { current: "1.0.0".into(), previous: None, pending: Some("1.1.0".into()), failures: 0 }.save(&state_file).unwrap();
    let code = run_in(&program, &state_file, &StopSignal::new(), &|| {});
    let after = LauncherState::load(&state_file).unwrap();
    assert_eq!(code, 0, "the previous core ran and ended cleanly");
    assert_eq!((after.current.as_str(), after.previous.as_deref(), after.pending.as_deref()), ("1.0.0", None, None), "back on 1.0.0, and 1.1.0 is never gone back to");
    std::fs::remove_dir_all(&program).unwrap();
}

#[test]
fn a_missing_core_with_nothing_to_go_back_to_stops_with_an_error() {
    let program = temp_install("missing");
    let state_file = program.join("launcher.json");
    LauncherState { current: "2.0.0".into(), previous: None, pending: None, failures: 0 }.save(&state_file).unwrap();
    assert_eq!(run_in(&program, &state_file, &StopSignal::new(), &|| {}), 1);
    std::fs::remove_dir_all(&program).unwrap();
}

#[test]
fn a_stop_request_ends_the_launcher_without_starting_anything_again() {
    let program = temp_install("stop");
    put_core(&program, "1.0.0", FAILS);
    let state_file = program.join("launcher.json");
    LauncherState { current: "1.0.0".into(), previous: None, pending: None, failures: 0 }.save(&state_file).unwrap();
    let signal = StopSignal::new();
    signal.request(ppm_console_host::lifecycle::StopReason::ServiceStop);
    assert_eq!(run_in(&program, &state_file, &signal, &|| {}), 0);
    std::fs::remove_dir_all(&program).unwrap();
}

#[test]
fn a_version_that_is_not_a_version_never_becomes_a_path() {
    let program = PathBuf::from(r"C:\Program Files\PPM Console Host");
    assert!(core_exe(&program, r"..\..\Windows").is_none());
    assert!(core_exe(&program, "1.0").is_none());
    assert_eq!(core_exe(&program, "1.2.3").unwrap(), program.join("core").join("1.2.3").join("ppm-console-host.exe"));
}
