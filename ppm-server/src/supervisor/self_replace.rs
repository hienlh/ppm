//! Self-replace wait helper (`b22b8718:src/services/supervisor-self-replace-wait.ts`).
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub const PLIST_LABEL: &str = "com.hienlh.ppm";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplacementOutcome {
    Replaced(u32),
    Exited(Option<i32>),
    Timeout,
}

/// Wait for a replacement supervisor to either exit (failure) or publish a new `supervisorPid`
/// in `status.json`. Checks exit BEFORE reading `status.json` so a replacement that wrote its
/// PID and immediately died is never mistaken for a successful takeover.
pub async fn wait_for_replacement<FRead, FExit, FSleep, Fut>(
    old_pid: u32,
    mut read_supervisor_pid: FRead,
    mut exited: FExit,
    timeout: Duration,
    poll: Duration,
    mut sleep_fn: FSleep,
) -> ReplacementOutcome
where
    FRead: FnMut() -> Option<u32>,
    FExit: FnMut() -> Option<Option<i32>>,
    FSleep: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let start = Instant::now();
    while start.elapsed() < timeout {
        sleep_fn(poll).await;
        if let Some(code) = exited() {
            return ReplacementOutcome::Exited(code);
        }
        if let Some(pid) = read_supervisor_pid() {
            if pid > 0 && pid != old_pid {
                return ReplacementOutcome::Replaced(pid);
            }
        }
    }
    ReplacementOutcome::Timeout
}

/// Under systemd (Linux `INVOCATION_ID`) or launchd (macOS `XPC_SERVICE_NAME == com.hienlh.ppm`),
/// self-replace exits 0 so the service manager restarts the unit cleanly instead of spawning a
/// detached duplicate alongside it.
pub fn service_manager_kind() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty()) {
            return Some("systemd");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if std::env::var("XPC_SERVICE_NAME").ok().as_deref() == Some(PLIST_LABEL) {
            return Some("launchd");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[tokio::test]
    async fn reports_replacement_once_status_names_new_pid() {
        let mut pids = VecDeque::from([Some(100), Some(100), Some(200)]);
        let r = wait_for_replacement(
            100,
            || pids.pop_front().flatten(),
            || None,
            Duration::from_secs(5),
            Duration::from_millis(1),
            |_| async {},
        )
        .await;
        assert_eq!(r, ReplacementOutcome::Replaced(200));
    }

    #[tokio::test]
    async fn gives_up_at_once_when_replacement_exits() {
        let mut polls = 0usize;
        let start = Instant::now();
        let r = wait_for_replacement(
            100,
            || Some(100),
            || {
                polls += 1;
                if polls >= 2 { Some(Some(3)) } else { None }
            },
            Duration::from_secs(30),
            Duration::from_millis(10),
            tokio::time::sleep,
        )
        .await;
        assert_eq!(r, ReplacementOutcome::Exited(Some(3)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn does_not_trust_status_pid_from_exited_replacement() {
        let r = wait_for_replacement(
            100,
            || Some(200),
            || Some(Some(1)),
            Duration::from_secs(5),
            Duration::from_millis(1),
            |_| async {},
        )
        .await;
        assert_eq!(r, ReplacementOutcome::Exited(Some(1)));
    }

    #[tokio::test]
    async fn times_out_when_nothing_happens() {
        let r = wait_for_replacement(
            100,
            || None,
            || None,
            Duration::from_millis(60),
            Duration::from_millis(10),
            tokio::time::sleep,
        )
        .await;
        assert_eq!(r, ReplacementOutcome::Timeout);
    }
}
