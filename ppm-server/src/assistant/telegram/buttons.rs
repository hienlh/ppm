//! What an inline button stands for (`assistant-telegram-button-codes.ts`). A button carries only a random code:
//! anything in it comes back exactly as sent, so it is never trusted to carry a request id or a decision.
//! A code works only in the chat it was made for, expires after a day, and is spent with the other codes of its
//! group (pressing Allow takes Deny away too). After a restart every code is gone: nothing pressed on an old card runs.
use std::sync::{Arc, Mutex};

pub const CODE_PREFIX: &str = "a:";
pub const MAX_CODES: usize = 500;
pub const CODE_TTL_MS: i64 = 24 * 60 * 60_000;

struct Held<T> {
    code: String,
    chat_id: String,
    group: String,
    action: T,
    expires_at: i64,
}

pub enum Take<T> {
    Ok { action: T, group: String },
    No,
}

pub struct Codes<T> {
    codes: Mutex<Vec<Held<T>>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn random_code() -> String {
    use base64::Engine;
    use std::io::Read;
    let mut bytes = [0u8; 12];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).expect("no random source");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl<T: Clone> Codes<T> {
    pub fn new(now: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self { codes: Mutex::default(), now }
    }
    pub fn system_clock() -> Self {
        Self::new(Arc::new(|| jiff::Timestamp::now().as_millisecond()))
    }

    /// A fresh code for `action`, as the button's `callback_data`.
    pub fn mint(&self, chat_id: &str, group: &str, action: T) -> String {
        let now = (self.now)();
        let mut all = self.codes.lock().unwrap();
        all.retain(|h| h.expires_at > now);
        // Oldest first out, a whole card at a time: a card left with some of its buttons would be half usable.
        while all.len() >= MAX_CODES {
            let oldest = all[0].group.clone();
            if oldest == group {
                all.remove(0);
            } else {
                all.retain(|h| h.group != oldest);
            }
        }
        let code = random_code();
        all.push(Held { code: code.clone(), chat_id: chat_id.into(), group: group.into(), action, expires_at: now + CODE_TTL_MS });
        format!("{CODE_PREFIX}{code}")
    }

    /// The action behind a pressed button, if it is live and pressed in its own chat; not spent.
    pub fn peek(&self, data: Option<&str>, chat_id: &str) -> Take<T> {
        let Some(code) = data.and_then(|d| d.strip_prefix(CODE_PREFIX)) else { return Take::No };
        let now = (self.now)();
        let mut all = self.codes.lock().unwrap();
        let Some(i) = all.iter().position(|h| h.code == code && h.chat_id == chat_id) else { return Take::No };
        if all[i].expires_at <= now {
            all.remove(i);
            return Take::No;
        }
        Take::Ok { action: all[i].action.clone(), group: all[i].group.clone() }
    }

    /// Moves a group's codes to the newest end, so a card still being answered is the last whose buttons the store evicts when
    /// it is full (a step-by-step card makes all its codes up front).
    pub fn touch_group(&self, group: &str) {
        let mut all = self.codes.lock().unwrap();
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *all).into_iter().partition(|h| h.group == group);
        all.extend(others);
        all.extend(mine);
    }

    /// Gives a group's codes a fresh day and moves them to the newest end (cards listed on the pinned desk).
    pub fn renew_group(&self, group: &str) {
        let expires_at = (self.now)() + CODE_TTL_MS;
        let mut all = self.codes.lock().unwrap();
        let (mut mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *all).into_iter().partition(|h| h.group == group);
        for h in &mut mine {
            h.expires_at = expires_at;
        }
        all.extend(others);
        all.extend(mine);
    }

    pub fn drop_group(&self, group: &str) {
        self.codes.lock().unwrap().retain(|h| h.group != group);
    }
    pub fn drop_chat(&self, chat_id: &str) {
        self.codes.lock().unwrap().retain(|h| h.chat_id != chat_id);
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.codes.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn codes() -> (Codes<&'static str>, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(1_000));
        let c = clock.clone();
        (Codes::new(Arc::new(move || c.load(Ordering::Relaxed))), clock)
    }

    #[test]
    fn a_code_works_in_its_own_chat_only_and_a_group_is_spent_together() {
        let (codes, _) = codes();
        let allow = codes.mint("5", "g", "allow");
        let deny = codes.mint("5", "g", "deny");
        assert!(matches!(codes.peek(Some(&allow), "5"), Take::Ok { action: "allow", .. }));
        assert!(matches!(codes.peek(Some(&allow), "6"), Take::No));
        assert!(matches!(codes.peek(Some("x"), "5"), Take::No));
        codes.drop_group("g");
        assert!(matches!(codes.peek(Some(&deny), "5"), Take::No));
    }
    #[test]
    fn a_code_expires_after_a_day_and_the_store_is_bounded() {
        let (codes, clock) = codes();
        let old = codes.mint("5", "g", "a");
        clock.fetch_add(CODE_TTL_MS + 1, Ordering::Relaxed);
        assert!(matches!(codes.peek(Some(&old), "5"), Take::No));
        for i in 0..MAX_CODES + 20 {
            codes.mint("5", &format!("g{i}"), "x");
        }
        assert!(codes.len() <= MAX_CODES);
    }
}
