//! How the supervisor logs a refusal to start (ppm/462): every line of it under one prefix, so a single search of
//! ppm.log (`grep "Not starting:"`, the Logs window, an agent reading the log) finds the reason and the commands that
//! fix it together, not just the first line.
//!
//! Under systemd or launchd a refusing supervisor is started again every few seconds. Logging the whole refusal each
//! time would fill ppm.log with copies and rotate out the lines that explain how PPM got there, so while the full
//! refusal is still in the last part of the log, a repeat logs only its first line and says the rest is above. Once
//! rotation or other lines have pushed it out of that window, the full refusal is logged again.

use super::{state::log_file, write_log_line};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

/// How much of the end of ppm.log a repeat looks back through.
const RECENT_LOG_BYTES: u64 = 64 * 1024;
const PREFIX: &str = "Not starting: ";
const REPEAT_NOTE: &str = " (again; the steps to fix it are logged with the same line above)";

/// Logs `msg` as the reason this supervisor does not start.
pub(crate) fn log_refusal(home: &Path, msg: &str) {
    for line in refusal_lines(msg, recent_log(home).as_deref()) {
        write_log_line(home, "ERROR", &line);
    }
}

/// The log lines for `msg`, given the end of ppm.log as it is now (`recent`).
fn refusal_lines(msg: &str, recent: Option<&str>) -> Vec<String> {
    let mut lines = msg.lines();
    let first = format!("{PREFIX}{}", lines.next().unwrap_or_default());
    let rest: Vec<String> = lines.map(|l| format!("{PREFIX}{l}")).collect();
    // Only a refusal of several lines is shortened, and only while its full form is in the window: a repeat's short
    // line alone (no second line beside it) does not count as the full form.
    let full_logged = |r: &str| rest.first().is_some_and(|second| r.contains(&first) && r.contains(second.as_str()));
    if recent.is_some_and(full_logged) {
        return vec![format!("{first}{REPEAT_NOTE}")];
    }
    std::iter::once(first).chain(rest).collect()
}

/// The last [`RECENT_LOG_BYTES`] of ppm.log, `None` when it cannot be read.
fn recent_log(home: &Path) -> Option<String> {
    let mut f = fs::File::open(log_file(home)).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(RECENT_LOG_BYTES))).ok()?;
    let mut buf = Vec::new();
    f.take(RECENT_LOG_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &str = "both ppm.db and ppm-rs.db are in /h.\nppm.db has the most recent changes.\n    cd '/h' && \\\n    ppm start";

    #[test]
    fn every_line_carries_the_prefix_so_one_search_finds_all_of_it() {
        let lines = refusal_lines(MSG, None);
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|l| l.starts_with(PREFIX)), "{lines:?}");
        assert_eq!(lines[3], "Not starting:     ppm start");
        // A one-line refusal is one line, whatever the log holds.
        assert_eq!(refusal_lines("PPM 0.27's server is still running (PID 4)", Some("anything")).len(), 1);
    }

    #[test]
    fn a_repeat_logs_one_line_while_the_full_refusal_is_in_the_recent_log() {
        let full = refusal_lines(MSG, None).join("\n");
        let repeat = refusal_lines(MSG, Some(&full));
        assert_eq!(repeat, vec![format!("Not starting: both ppm.db and ppm-rs.db are in /h.{REPEAT_NOTE}")]);
        // Only the short lines of earlier repeats in the window (the full one rotated out): logged in full again.
        assert_eq!(refusal_lines(MSG, Some(&repeat.join("\n"))).len(), 4);
    }

    #[test]
    fn log_refusal_writes_the_full_refusal_once_then_one_line_per_repeat() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        log_refusal(home, MSG);
        log_refusal(home, MSG);
        log_refusal(home, MSG);
        let log = fs::read_to_string(log_file(home)).unwrap();
        let ours: Vec<&str> = log.lines().filter(|l| l.contains(PREFIX)).collect();
        assert_eq!(ours.len(), 4 + 2, "{log}");
        assert!(ours[4].ends_with(REPEAT_NOTE) && ours[5].ends_with(REPEAT_NOTE), "{log}");
        assert!(ours.iter().all(|l| l.contains("[ERROR] [supervisor] Not starting: ")), "{log}");
    }
}
