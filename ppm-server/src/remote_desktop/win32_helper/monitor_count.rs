//! How many monitors of its own this PC has, by exactly the helper's definition
//! (`hardware-monitor-count.ts`): the PowerShell `Get-HardwareMonitorCount`, run as PPM's own user (it
//! only reads devices). One definition on both sides, so "the PC has no monitor" never means two things.
//! A PowerShell start costs about 0.6 s, so the answer is cached.

use super::paths::powershell_exe;
use super::ps_text::encode_powershell;
use super::scripts::hardware_monitor_query;
use super::system::HelperSystem;
use std::sync::Mutex;
use std::time::Duration;

const CACHE_MS: i64 = 30_000;
const RUN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct MonitorCount {
    cached: Mutex<Option<(i64, Option<u32>)>>,
}

/// `Number.parseInt(text, 10)`: leading whitespace, a sign, then the leading digits.
fn js_parse_int(text: &str) -> Option<i64> {
    let t = text.trim_start();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(digits.len());
    let n: i64 = digits[..end].parse().ok()?;
    Some(if neg { -n } else { n })
}

/// The count from PowerShell's stdout: its last line, when it is a whole number of 0 or more.
pub(crate) fn parse_count(code: Option<i32>, stdout: &str) -> Option<u32> {
    if code != Some(0) {
        return None;
    }
    let last = stdout.trim().split('\n').last().map(|l| l.strip_suffix('\r').unwrap_or(l)).unwrap_or("");
    js_parse_int(last).filter(|n| *n >= 0).and_then(|n| u32::try_from(n).ok())
}

impl MonitorCount {
    pub(crate) async fn get(&self, sys: &dyn HelperSystem) -> Option<u32> {
        if sys.platform() != "win32" {
            return None;
        }
        if let Some((at, count)) = *self.cached.lock().unwrap() {
            if sys.now() - at < CACHE_MS {
                return count;
            }
        }
        let cmd = vec![powershell_exe(), "-NoProfile".into(), "-NonInteractive".into(), "-EncodedCommand".into(), encode_powershell(&hardware_monitor_query())];
        let r = sys.run(cmd, RUN_TIMEOUT).await;
        let count = parse_count(r.code, &r.stdout);
        *self.cached.lock().unwrap() = Some((sys.now(), count));
        count
    }
}
