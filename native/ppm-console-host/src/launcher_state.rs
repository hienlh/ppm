//! What the launcher does next (security design D15). The service the SCM knows is a small,
//! almost never changing launcher; it runs `core\<version>\ppm-console-host.exe launched` and decides,
//! from how that run ended, whether to start it again, switch to a newly staged core, go back to the
//! previous one, or stop. Kept free of Windows so every rule is tested here.
//!
//! - A staged core (`pending`, written by `stage-core`) becomes current at the next start; the one it
//!   replaces is kept as `previous`.
//! - A run that ends cleanly (`off`, `sc stop`, the end of a test run) stops the service.
//! - A run that fails is started again; three failures in a row, each within a minute of starting,
//!   go back to `previous`. A run that lasted a minute or more counts as having worked.
//! - With no previous to go back to, three quick failures stop the service with an error (the SCM's
//!   restart-after-failure then decides).

use serde::{Deserialize, Serialize};
use std::path::Path;

/// A run that lasts this long worked, whatever ends it.
pub const STABLE_SECS: u64 = 60;
/// Quick failures in a row before going back to the previous core.
pub const MAX_QUICK_FAILURES: u32 = 3;
/// The exit code `launched` uses for "a newer core is staged, start it".
pub const EXIT_UPDATE: i32 = 75;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherState {
    pub current: String,
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub pending: Option<String>,
    #[serde(default)]
    pub failures: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// Exit code 0: `off`, `sc stop`, the end of a test run.
    Clean,
    /// `EXIT_UPDATE`: a core was staged.
    Update,
    /// Anything else, after `ran_secs`.
    Failed { ran_secs: u64 },
    /// The core could not even be started (missing exe, refused by Windows).
    NotStarted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Start this core version.
    Start(String),
    /// Stop the service, cleanly.
    Stop,
    /// Stop the service with an error: nothing left to try.
    Fail(String),
}

impl RunEnd {
    pub fn from_exit(code: Option<i32>, ran_secs: u64) -> Self {
        match code {
            Some(0) => RunEnd::Clean,
            Some(EXIT_UPDATE) => RunEnd::Update,
            _ => RunEnd::Failed { ran_secs },
        }
    }
}

impl LauncherState {
    pub fn load(file: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(file).map_err(|e| format!("read {}: {e}", file.display()))?;
        serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", file.display()))
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, file).map_err(|e| format!("rename {}: {e}", file.display()))
    }

    /// The version to start when the service starts: a staged core first.
    pub fn on_service_start(&mut self) -> Next {
        self.apply_pending();
        Next::Start(self.current.clone())
    }

    fn apply_pending(&mut self) -> bool {
        match self.pending.take() {
            Some(p) if p != self.current => {
                self.previous = Some(std::mem::replace(&mut self.current, p));
                self.failures = 0;
                true
            }
            _ => false,
        }
    }

    /// What to do after a run ended.
    pub fn on_run_end(&mut self, end: RunEnd) -> Next {
        match end {
            RunEnd::Clean => {
                self.failures = 0;
                Next::Stop
            }
            RunEnd::Update => {
                self.apply_pending();
                Next::Start(self.current.clone())
            }
            RunEnd::Failed { ran_secs } if ran_secs >= STABLE_SECS => {
                // It worked for a while: a fresh failure count, and start it again.
                self.failures = 1;
                Next::Start(self.current.clone())
            }
            RunEnd::Failed { .. } | RunEnd::NotStarted => {
                self.failures += 1;
                if self.failures < MAX_QUICK_FAILURES {
                    return Next::Start(self.current.clone());
                }
                match self.previous.take() {
                    Some(prev) if prev != self.current => {
                        // The broken core is not kept as previous: it must never be gone back to.
                        self.current = prev;
                        self.failures = 0;
                        Next::Start(self.current.clone())
                    }
                    _ => Next::Fail(format!("core {} failed {} times in a row and there is no previous core", self.current, self.failures)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(current: &str, previous: Option<&str>) -> LauncherState {
        LauncherState { current: current.into(), previous: previous.map(Into::into), pending: None, failures: 0 }
    }

    #[test]
    fn a_staged_core_becomes_current_and_the_old_one_previous() {
        let mut s = state("1.0.0", None);
        s.pending = Some("1.1.0".into());
        assert_eq!(s.on_service_start(), Next::Start("1.1.0".into()));
        assert_eq!((s.current.as_str(), s.previous.as_deref(), s.pending.as_deref()), ("1.1.0", Some("1.0.0"), None));
        // The same while running: the core stages, exits for the update, the launcher switches.
        let mut s = state("1.1.0", Some("1.0.0"));
        s.pending = Some("1.2.0".into());
        assert_eq!(s.on_run_end(RunEnd::from_exit(Some(EXIT_UPDATE), 300)), Next::Start("1.2.0".into()));
        assert_eq!(s.previous.as_deref(), Some("1.1.0"));
    }

    #[test]
    fn three_quick_failures_go_back_to_the_previous_core_and_never_forward_again() {
        let mut s = state("1.1.0", Some("1.0.0"));
        assert_eq!(s.on_run_end(RunEnd::Failed { ran_secs: 2 }), Next::Start("1.1.0".into()));
        assert_eq!(s.on_run_end(RunEnd::NotStarted), Next::Start("1.1.0".into()));
        assert_eq!(s.on_run_end(RunEnd::Failed { ran_secs: 5 }), Next::Start("1.0.0".into()), "the third goes back");
        assert_eq!((s.current.as_str(), s.previous.as_deref(), s.failures), ("1.0.0", None, 0));
        // If the previous core fails too, there is nothing left: stop with an error.
        for _ in 0..2 {
            assert_eq!(s.on_run_end(RunEnd::Failed { ran_secs: 1 }), Next::Start("1.0.0".into()));
        }
        assert!(matches!(s.on_run_end(RunEnd::Failed { ran_secs: 1 }), Next::Fail(_)));
    }

    #[test]
    fn a_run_that_lasted_a_minute_worked_and_resets_the_count() {
        let mut s = state("1.1.0", Some("1.0.0"));
        s.on_run_end(RunEnd::Failed { ran_secs: 1 });
        s.on_run_end(RunEnd::Failed { ran_secs: 1 });
        assert_eq!(s.on_run_end(RunEnd::Failed { ran_secs: STABLE_SECS }), Next::Start("1.1.0".into()));
        assert_eq!(s.failures, 1, "counting starts again");
        assert_eq!(s.on_run_end(RunEnd::Failed { ran_secs: 1 }), Next::Start("1.1.0".into()));
        assert_eq!(s.current, "1.1.0");
    }

    #[test]
    fn a_clean_end_stops_the_service_and_an_update_without_a_staged_core_restarts_the_same() {
        let mut s = state("1.0.0", None);
        assert_eq!(s.on_run_end(RunEnd::from_exit(Some(0), 3)), Next::Stop);
        assert_eq!(s.on_run_end(RunEnd::Update), Next::Start("1.0.0".into()));
        assert_eq!(RunEnd::from_exit(None, 4), RunEnd::Failed { ran_secs: 4 });
    }

    #[test]
    fn the_state_survives_a_save_and_load() {
        let mut n = [0u8; 6];
        getrandom::getrandom(&mut n).unwrap();
        let file = std::env::temp_dir().join(format!("ppm-launcher-{}.json", n.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        let s = LauncherState { current: "1.0.0".into(), previous: Some("0.9.0".into()), pending: Some("1.1.0".into()), failures: 2 };
        s.save(&file).unwrap();
        assert_eq!(LauncherState::load(&file).unwrap(), s);
        std::fs::remove_file(&file).unwrap();
    }
}
