//! PPM's password (the auth token) typed again to export secrets or approve a write, as the pinned `ppm-password.ts`:
//! constant-time, and five wrong guesses in a row lock every check, the right password included, for five minutes.
use sha2::{Digest, Sha256};
use std::sync::Mutex;

const MAX_FAILURES: u32 = 5;
const LOCK_MS: u128 = 5 * 60_000;

struct State {
    failures: u32,
    locked_until: u128,
}
static STATE: Mutex<State> = Mutex::new(State { failures: 0, locked_until: 0 });

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn digest(v: &str) -> [u8; 32] {
    Sha256::digest(v.as_bytes()).into()
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn locked_text(wait_secs: u128) -> String {
    format!("Too many wrong PPM passwords. Try again in {} min.", wait_secs.div_ceil(60).max(1))
}

/// Seconds until wrong guesses are accepted again; 0 when the password can be tried now.
fn lock_seconds(st: &State, now: u128) -> u128 {
    if st.locked_until > now { (st.locked_until - now).div_ceil(1000) } else { 0 }
}

/// `None` to go on; else the status and the words to answer. Like the pinned `ppmPasswordRefusal`: the lock is
/// looked at again after the check, so the fifth wrong guess already answers 429, not 403.
pub(crate) fn refusal(typed: Option<&serde_json::Value>, token: &str) -> Option<(u16, String)> {
    refusal_at(typed, token, now_ms())
}

fn refusal_at(typed: Option<&serde_json::Value>, token: &str, now: u128) -> Option<(u16, String)> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if lock_seconds(&st, now) == 0 {
        let right = typed
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty() && t.chars().count() <= 1_000 && constant_time_eq(&digest(t), &digest(token)));
        if right {
            st.failures = 0;
            return None;
        }
        st.failures += 1;
        if st.failures >= MAX_FAILURES {
            st.failures = 0;
            st.locked_until = now + LOCK_MS;
        }
    }
    let wait = lock_seconds(&st, now);
    Some(if wait > 0 { (429, locked_text(wait)) } else { (403, "Wrong PPM password".into()) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn the_fifth_wrong_guess_already_answers_429_and_the_right_one_is_locked_out_too() {
        *STATE.lock().unwrap() = State { failures: 0, locked_until: 0 };
        let t = 1_000_000u128;
        assert!(refusal_at(Some(&json!("tok")), "tok", t).is_none());
        for _ in 0..4 {
            assert_eq!(refusal_at(Some(&json!("x")), "tok", t).unwrap(), (403, "Wrong PPM password".into()));
        }
        let fifth = refusal_at(None, "tok", t).unwrap();
        assert_eq!(fifth, (429, "Too many wrong PPM passwords. Try again in 5 min.".into()));
        assert_eq!(refusal_at(Some(&json!("tok")), "tok", t + 1_000).unwrap().0, 429);
        // The lock ends after five minutes, and the right password clears the count.
        assert!(refusal_at(Some(&json!("tok")), "tok", t + LOCK_MS + 1).is_none());
        assert_eq!(refusal_at(Some(&json!("x")), "tok", t + LOCK_MS + 2).unwrap().0, 403);
        *STATE.lock().unwrap() = State { failures: 0, locked_until: 0 };
    }
}
