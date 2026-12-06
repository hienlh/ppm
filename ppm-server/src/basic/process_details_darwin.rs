//! The process Details dialog on macOS, which has no `/proc`. Port of `process-details-darwin.ts` (TS `d9655127`).
//!
//! Without it the route read `/proc/<pid>` on a Mac, found nothing, and answered "PID <n> is no longer running" for a
//! process the table showed alive. `ps` answers ten of the eleven fields; `cgroup` has no macOS equivalent and stays
//! null. Fields are taken by position: macOS `ps` has no delimiter, `lstart` is always five tokens (a single-digit day
//! pads with two spaces, which a whitespace split collapses), and `comm` is last because a path holds spaces.
#![cfg_attr(windows, allow(dead_code))]
use super::system_procs::redact_secrets;
use serde_json::{json, Value};

/// `DARWIN_PROCESS_STATES`: BSD's letters, not Linux's (uninterruptible wait is `U`, not `D`).
const STATES: [(char, &str); 6] = [
    ('R', "Running"),
    ('S', "Sleeping"),
    ('I', "Idle"),
    ('T', "Stopped"),
    ('U', "Uninterruptible sleep"),
    ('Z', "Zombie"),
];

#[derive(Debug, PartialEq)]
pub(crate) struct PsFields {
    pub ppid: i64,
    pub state: Option<&'static str>,
    pub nice: Option<f64>,
    /// Epoch ms, or 0 when `lstart` did not parse (the dialog draws 0 as an em dash).
    pub started_at: i64,
    pub user: Option<String>,
    pub exe: Option<String>,
}

/// `Date.parse` of `lstart`'s five tokens (`Tue Sep 8 10:05:03 2026`), in the host's zone; 0 when it does not parse.
fn lstart_ms(tokens: &[&str]) -> i64 {
    let Some(rest) = tokens.get(1..5) else { return 0 };
    jiff::fmt::strtime::parse("%b %d %H:%M:%S %Y", rest.join(" "))
        .and_then(|t| t.to_datetime())
        .and_then(|dt| dt.to_zoned(jiff::tz::TimeZone::system()))
        .map_or(0, |z| z.timestamp().as_millisecond())
}

/// `parsePsLine`: one line of `ps -o ppid=,stat=,nice=,lstart=,user=,comm=`.
pub(crate) fn parse_ps_line(text: &str) -> Option<PsFields> {
    let t: Vec<&str> = text.split_whitespace().collect();
    // ppid, stat, nice, five for lstart, user; comm may be empty.
    if t.len() < 9 {
        return None;
    }
    let ppid = t[0].parse::<f64>().ok().filter(|n| n.is_finite() && n.fract() == 0.0 && *n >= 0.0)? as i64;
    let nice = t[2].parse::<f64>().ok().filter(|n| n.is_finite());
    let exe = t[9..].join(" ");
    Some(PsFields {
        ppid,
        state: t[1].chars().next().and_then(|c| STATES.iter().find(|(l, _)| *l == c)).map(|(_, word)| *word),
        nice,
        started_at: lstart_ms(&t[3..8]),
        user: Some(t[8].to_string()).filter(|u| !u.is_empty()),
        exe: Some(exe).filter(|e| !e.is_empty()),
    })
}

/// `parseThreadCount`: a bare `ps -M -p <pid>` dump is one header line, then one line per thread.
pub(crate) fn parse_thread_count(text: &str) -> Option<i64> {
    let lines = text.split('\n').filter(|l| !l.trim().is_empty()).count();
    (lines > 1).then(|| lines as i64 - 1)
}

/// `parseLsofCwd`: the `n` field of `lsof -a -p <pid> -d cwd -Fn`. Another user's process answers nothing.
pub(crate) fn parse_lsof_cwd(text: &str) -> Option<String> {
    text.split('\n').find_map(|l| l.strip_prefix('n')).map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

/// The last path segment: macOS has no 15-character `comm` to take the name from.
fn base_name(exe: Option<&str>) -> Option<String> {
    let exe = exe?;
    let name = exe.rfind('/').map_or(exe, |cut| &exe[cut + 1..]);
    Some(name.to_string()).filter(|n| !n.is_empty())
}

/// A number as JavaScript prints it: integral values without a fraction.
fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `readProcessDetailsDarwin`. `run` answers a command's stdout when it exited 0, `None` otherwise. `None` when the pid
/// is gone, which `ps` reports as a non-zero exit, so "no longer running" is true when it is said.
pub(crate) fn read(pid: i64, run: impl Fn(&[&str]) -> Option<String> + Sync) -> Option<Value> {
    if pid <= 0 {
        return None;
    }
    let arg = pid.to_string();
    let a = arg.as_str();
    let fields = parse_ps_line(&run(&["ps", "-o", "ppid=,stat=,nice=,lstart=,user=,comm=", "-p", a])?)?;
    // Three independent reads, each allowed to fail on its own, run at once as the reference does.
    let (command, threads, cwd) = std::thread::scope(|s| {
        let command = s.spawn(|| run(&["ps", "-o", "command=", "-p", a]));
        let threads = s.spawn(|| run(&["ps", "-M", "-p", a]));
        let cwd = run(&["lsof", "-a", "-p", a, "-d", "cwd", "-Fn"]);
        (command.join().ok().flatten(), threads.join().ok().flatten(), cwd)
    });
    let command = command.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    Some(json!({
        "pid": pid,
        "ppid": fields.ppid,
        "name": base_name(fields.exe.as_deref()).unwrap_or_else(|| arg.clone()),
        "startedAt": fields.started_at,
        "command": command.map(|c| redact_secrets(&c)),
        "exe": fields.exe,
        "cwd": cwd.as_deref().and_then(parse_lsof_cwd),
        "user": fields.user,
        "state": fields.state,
        "threads": threads.as_deref().and_then(parse_thread_count),
        "nice": fields.nice.map(js_number),
        "cgroup": Value::Null,
    }))
}

/// The host's own `ps` / `lsof`: stdout when the command exited 0.
pub(crate) fn run(argv: &[&str]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `ps -o ppid=,stat=,nice=,lstart=,user=,comm= -p 559` printed for Finder on an M1 Max (the reference's fixture).
    const FINDER: &str = "    1 S     0 Tue Sep  8 10:05:03 2026     thawng /System/Library/CoreServices/Finder.app/Contents/MacOS/Finder";
    /// A Chrome renderer: six spaces inside the executable path.
    const CHROME: &str = "    1 S     0 Sat Sep 12 20:14:46 2026     thawng /Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/153.0.8010.36/Helpers/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)";

    fn local_ms(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> i64 {
        jiff::civil::date(y, mo, d).at(h, mi, s, 0).to_zoned(jiff::tz::TimeZone::system()).unwrap().timestamp().as_millisecond()
    }

    #[test]
    fn reads_every_field_off_a_line_a_mac_printed() {
        assert_eq!(
            parse_ps_line(FINDER),
            Some(PsFields {
                ppid: 1,
                state: Some("Sleeping"),
                nice: Some(0.0),
                started_at: local_ms(2026, 9, 8, 10, 5, 3),
                user: Some("thawng".into()),
                exe: Some("/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder".into()),
            })
        );
    }

    #[test]
    fn a_padded_day_and_a_path_with_spaces_shift_no_field() {
        let chrome = parse_ps_line(CHROME).unwrap();
        assert_eq!(chrome.user.as_deref(), Some("thawng"));
        assert_eq!(chrome.started_at, local_ms(2026, 9, 12, 20, 14, 46));
        assert_eq!(
            chrome.exe.as_deref(),
            Some("/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/153.0.8010.36/Helpers/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)")
        );
    }

    #[test]
    fn states_are_bsd_letters_and_only_the_first_counts() {
        let state = |line: &str| parse_ps_line(line).unwrap().state;
        assert_eq!(state("1747 Ss    0 Sat Sep 12 20:01:41 2026     thawng zsh"), Some("Sleeping"));
        assert_eq!(state("   1 Rs    0 Tue Sep  8 09:59:57 2026     _windowserver /x"), Some("Running"));
        assert_eq!(state("   1 Z     0 Tue Sep  8 09:59:57 2026     thawng /x"), Some("Zombie"));
        assert_eq!(state("   1 U     0 Tue Sep  8 09:59:57 2026     thawng /x"), Some("Uninterruptible sleep"));
        assert_eq!(state("   1 D     0 Tue Sep  8 09:59:57 2026     thawng /x"), None);
        assert_eq!(state("   1 Q     0 Tue Sep  8 09:59:57 2026     thawng /x"), None);
    }

    #[test]
    fn odd_lines() {
        let f = parse_ps_line("   1 S     0 Tue Sep  8 09:59:57 2026     root").unwrap();
        assert_eq!((f.ppid, f.exe), (1, None));
        assert_eq!(parse_ps_line("   1 S   -20 Tue Sep  8 09:59:57 2026     root /x").unwrap().nice, Some(-20.0));
        for bad in ["", "1 S 0 thawng /x", "x S     0 Tue Sep  8 09:59:57 2026     thawng /x"] {
            assert_eq!(parse_ps_line(bad), None, "{bad:?}");
        }
        assert_eq!(parse_ps_line("   1 S     0 Not a real date here     thawng /x").unwrap().started_at, 0);
    }

    #[test]
    fn thread_count_and_cwd() {
        let ps_m = "USER     PID   TT   %CPU STAT PRI     STIME     UTIME COMMAND\n\
                    thawng   559   ??    0.0 S    46T   0:48.13   1:14.78 /System/Library/CoreServices/Finder.app/Contents/MacOS/Finder\n\
                    \x20        559         0.0 S    46T   0:21.65   0:14.82 \n\
                    \x20        559         0.0 S    20T   0:00.12   0:00.49 \n\
                    \x20        559         0.0 S    46T   0:00.01   0:00.02 ";
        assert_eq!(parse_thread_count(ps_m), Some(4));
        assert_eq!(parse_thread_count("USER     PID   TT   %CPU STAT PRI     STIME     UTIME COMMAND"), None);
        assert_eq!(parse_thread_count(""), None);
        assert_eq!(parse_lsof_cwd("p1748\nfcwd\nn/Users/thawng\n").as_deref(), Some("/Users/thawng"));
        assert_eq!(parse_lsof_cwd("p9248\nfcwd\nn/\n").as_deref(), Some("/"));
        assert_eq!(parse_lsof_cwd(""), None);
        assert_eq!(parse_lsof_cwd("p164\n"), None);
    }

    fn fake(ps: Option<&'static str>, command: Option<&'static str>, threads: Option<&'static str>, lsof: Option<&'static str>) -> impl Fn(&[&str]) -> Option<String> + Sync {
        move |argv: &[&str]| {
            let out = if argv.contains(&"-M") {
                threads
            } else if argv[0] == "lsof" {
                lsof
            } else if argv.contains(&"command=") {
                command
            } else {
                ps
            };
            out.map(str::to_string)
        }
    }

    #[test]
    fn assembles_the_dialog_in_the_reference_key_order() {
        let d = read(
            559,
            fake(Some(FINDER), Some("/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder --token abc\n"), Some("HEADER\na\nb\nc\n"), Some("p559\nfcwd\nn/Users/thawng\n")),
        )
        .unwrap();
        let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["pid", "ppid", "name", "startedAt", "command", "exe", "cwd", "user", "state", "threads", "nice", "cgroup"]);
        assert_eq!(
            d,
            json!({
                "pid": 559, "ppid": 1, "name": "Finder", "startedAt": local_ms(2026, 9, 8, 10, 5, 3),
                "command": "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder --token [REDACTED]",
                "exe": "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder", "cwd": "/Users/thawng",
                "user": "thawng", "state": "Sleeping", "threads": 3, "nice": 0, "cgroup": null,
            })
        );
    }

    #[test]
    fn a_gone_pid_is_none_and_a_field_the_host_hides_is_null_alone() {
        assert_eq!(read(559, fake(None, None, None, None)), None);
        assert_eq!(read(0, fake(Some(FINDER), None, None, None)), None);
        let d = read(559, fake(Some("   1 S     0 Tue Sep  8 09:59:57 2026     root"), None, None, Some(""))).unwrap();
        assert_eq!((d["name"].clone(), d["command"].clone(), d["cwd"].clone(), d["threads"].clone()), (json!("559"), Value::Null, Value::Null, Value::Null));
    }
}
