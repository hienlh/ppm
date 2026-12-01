//! Rate limits from the design (D4): at most 120 input events a second, 2048 typed characters a
//! minute, one Ctrl+Alt+Del every 5 seconds. Times are milliseconds from any monotonic origin, so
//! tests drive the clock directly.

pub const MAX_EVENTS_PER_SEC: u32 = 120;
pub const MAX_TEXT_CHARS_PER_MIN: usize = 2048;
pub const SAS_INTERVAL_MS: u64 = 5_000;
/// Releases are never dropped by the event cap (nothing may stay held), but a flood of them is.
pub const MAX_RELEASES_PER_SEC: u32 = 240;

#[derive(Default)]
pub struct InputLimiter {
    window_start_ms: u64,
    events_in_window: u32,
    text_log: Vec<(u64, usize)>,
    last_sas_ms: Option<u64>,
    release_window_ms: u64,
    releases_in_window: u32,
}

impl InputLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// One pointer/wheel/key/text event. False = drop it.
    pub fn allow_event(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.window_start_ms) >= 1_000 {
            self.window_start_ms = now_ms;
            self.events_in_window = 0;
        }
        if self.events_in_window >= MAX_EVENTS_PER_SEC {
            return false;
        }
        self.events_in_window += 1;
        true
    }

    /// Typed text of `chars` characters (also counts as one event).
    pub fn allow_text(&mut self, now_ms: u64, chars: usize) -> bool {
        self.text_log.retain(|(t, _)| now_ms.saturating_sub(*t) < 60_000);
        let used: usize = self.text_log.iter().map(|(_, n)| n).sum();
        if used + chars > MAX_TEXT_CHARS_PER_MIN || !self.allow_event(now_ms) {
            return false;
        }
        self.text_log.push((now_ms, chars));
        true
    }

    pub fn allow_release(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.release_window_ms) >= 1_000 {
            self.release_window_ms = now_ms;
            self.releases_in_window = 0;
        }
        self.releases_in_window += 1;
        self.releases_in_window <= MAX_RELEASES_PER_SEC
    }

    pub fn allow_sas(&mut self, now_ms: u64) -> bool {
        if let Some(last) = self.last_sas_ms {
            if now_ms.saturating_sub(last) < SAS_INTERVAL_MS {
                return false;
            }
        }
        self.last_sas_ms = Some(now_ms);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_events_per_second_then_recovers() {
        let mut l = InputLimiter::new();
        for _ in 0..MAX_EVENTS_PER_SEC {
            assert!(l.allow_event(10));
        }
        assert!(!l.allow_event(500));
        assert!(l.allow_event(1_010));
    }

    #[test]
    fn caps_typed_characters_per_minute() {
        let mut l = InputLimiter::new();
        for i in 0..8 {
            assert!(l.allow_text(i * 1_000, 256));
        }
        assert!(!l.allow_text(9_000, 1));
        assert!(l.allow_text(60_001, 256));
    }

    #[test]
    fn releases_have_their_own_higher_cap() {
        let mut l = InputLimiter::new();
        for _ in 0..MAX_EVENTS_PER_SEC {
            assert!(l.allow_event(10));
        }
        for _ in 0..MAX_RELEASES_PER_SEC {
            assert!(l.allow_release(10), "the event cap does not stop releases");
        }
        assert!(!l.allow_release(10));
        assert!(l.allow_release(1_010));
    }

    #[test]
    fn one_sas_per_five_seconds() {
        let mut l = InputLimiter::new();
        assert!(l.allow_sas(0));
        assert!(!l.allow_sas(4_999));
        assert!(l.allow_sas(5_000));
    }
}
