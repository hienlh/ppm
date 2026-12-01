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

/// `None` to go on; else the status and the words to answer.
pub(crate) fn refusal(typed: Option<&serde_json::Value>, token: &str) -> Option<(u16, String)> {
    let now = now_ms();
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.locked_until > now {
        let wait = (st.locked_until - now).div_ceil(1000);
        return Some((429, format!("Too many wrong PPM passwords. Try again in {} min.", wait.div_ceil(60).max(1))));
    }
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
    Some((403, "Wrong PPM password".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn locks_after_five_wrong_guesses_even_for_the_right_one() {
        *STATE.lock().unwrap() = State { failures: 0, locked_until: 0 };
        assert!(refusal(Some(&json!("tok")), "tok").is_none());
        for _ in 0..4 {
            assert_eq!(refusal(Some(&json!("x")), "tok").unwrap().0, 403);
        }
        assert_eq!(refusal(None, "tok").unwrap().0, 403);
        let locked = refusal(Some(&json!("tok")), "tok").unwrap();
        assert_eq!(locked.0, 429);
        assert!(locked.1.starts_with("Too many wrong PPM passwords. Try again in "));
        *STATE.lock().unwrap() = State { failures: 0, locked_until: 0 };
    }
}
