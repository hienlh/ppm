//! Request budgets of the public share routes and the client a request is counted against.
//! Shared by every `/s` route (comments today; `/info` and assets use the same budgets).
//!
//! Per client key: `assets` 1200 a minute, `api` (page, link info, comment reads) 120 a minute,
//! writes one per 500 ms and 20 a minute per reviewer key on that address. Per link, whoever
//! writes: 30 writes a minute, so forging client keys gains nothing. Each map keeps at most
//! 2048 keys, dropping the least recently used (TS `design-share-rate-limit.ts`,
//! `sliding-window-limiter.ts`, `design-share-client-key.ts`).
use axum::http::HeaderMap;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

const MINUTE: i64 = 60_000;
pub const MAX_CLIENT_KEYS: usize = 2048;

#[derive(Clone, Copy)]
pub struct Rule {
    pub window_ms: i64,
    pub max: i64,
    pub min_interval_ms: i64,
    pub granularity_ms: i64,
}
pub const ASSETS: Rule = Rule { window_ms: MINUTE, max: 1200, min_interval_ms: 0, granularity_ms: 1000 };
pub const API: Rule = Rule { window_ms: MINUTE, max: 120, min_interval_ms: 0, granularity_ms: 1000 };
pub const CLIENT_WRITES: Rule = Rule { window_ms: MINUTE, max: 20, min_interval_ms: 500, granularity_ms: 0 };
pub const LINK_WRITES: Rule = Rule { window_ms: MINUTE, max: 30, min_interval_ms: 0, granularity_ms: 0 };

struct Slot {
    t: i64,
    n: i64,
}
struct KeyState {
    slots: VecDeque<Slot>,
    count: i64,
    last: i64,
}

/// A keyed sliding window with a bounded number of keys.
pub struct Window {
    rule: Rule,
    keys: HashMap<String, KeyState>,
    /// Least recently used first.
    order: VecDeque<String>,
}

impl Window {
    pub fn new(rule: Rule) -> Self {
        Self { rule, keys: HashMap::new(), order: VecDeque::new() }
    }
    fn live(&mut self, key: &str, now: i64) -> bool {
        let rule = self.rule;
        let Some(state) = self.keys.get_mut(key) else { return false };
        while state.slots.front().is_some_and(|s| now - s.t >= rule.window_ms) {
            state.count -= state.slots.pop_front().unwrap().n;
        }
        if state.slots.is_empty() && now - state.last >= rule.min_interval_ms {
            self.keys.remove(key);
            self.order.retain(|k| k != key);
            return false;
        }
        true
    }
    /// How long until the same hit would be allowed, or 0.
    pub fn check(&mut self, key: &str, now: i64) -> i64 {
        if !self.live(key, now) {
            return 0;
        }
        let (rule, state) = (self.rule, &self.keys[key]);
        if rule.min_interval_ms > 0 && now - state.last < rule.min_interval_ms {
            return rule.min_interval_ms - (now - state.last);
        }
        if state.count >= rule.max {
            return rule.window_ms - (now - state.slots[0].t);
        }
        0
    }
    pub fn record(&mut self, key: &str, now: i64) {
        self.live(key, now);
        let rule = self.rule;
        let state = self.keys.entry(key.to_owned()).or_insert(KeyState { slots: VecDeque::new(), count: 0, last: now });
        match state.slots.back_mut() {
            Some(tail) if rule.granularity_ms > 0 && now - tail.t < rule.granularity_ms => tail.n += 1,
            _ => state.slots.push_back(Slot { t: now, n: 1 }),
        }
        state.count += 1;
        state.last = now;
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_owned());
        while self.order.len() > MAX_CLIENT_KEYS {
            if let Some(old) = self.order.pop_front() {
                self.keys.remove(&old);
            }
        }
    }
    /// `check` then `record`; the refusal says whether the interval or the window was the reason.
    pub fn take_why(&mut self, key: &str, now: i64) -> Option<&'static str> {
        let wait = self.check(key, now);
        if wait == 0 {
            self.record(key, now);
            return None;
        }
        let interval = self.rule.min_interval_ms > 0 && self.keys.get(key).is_some_and(|s| now - s.last < self.rule.min_interval_ms);
        Some(if interval { "interval" } else { "window" })
    }
    pub fn take(&mut self, key: &str, now: i64) -> i64 {
        let wait = self.check(key, now);
        if wait == 0 {
            self.record(key, now);
        }
        wait
    }
    #[cfg(test)]
    pub fn size(&self) -> usize {
        self.keys.len()
    }
}

struct Windows {
    assets: Window,
    api: Window,
    client_writes: Window,
    link_writes: Window,
}
#[derive(Clone)]
pub struct Limits(Arc<Mutex<Windows>>);
impl Default for Limits {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Windows {
            assets: Window::new(ASSETS),
            api: Window::new(API),
            client_writes: Window::new(CLIENT_WRITES),
            link_writes: Window::new(LINK_WRITES),
        })))
    }
}

#[derive(Clone, Copy)]
pub enum Read {
    Assets,
    Api,
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

impl Limits {
    /// Counts one read; the wait in ms when over budget, else 0.
    pub fn take_read(&self, budget: Read, client: &str) -> i64 {
        self.take_read_at(budget, client, now_ms())
    }
    pub fn take_read_at(&self, budget: Read, client: &str, now: i64) -> i64 {
        let mut w = self.0.lock().unwrap();
        match budget {
            Read::Assets => w.assets.take(client, now),
            Read::Api => w.api.take(client, now),
        }
    }
    /// Whether this client may write now, counting nothing (checked before the code is looked up).
    pub fn check_client_write(&self, client: &str) -> i64 {
        self.0.lock().unwrap().client_writes.check(client, now_ms())
    }
    /// Counts one write against both the client and the link, or neither when either is over.
    pub fn take_write(&self, client: &str, link: &str) -> i64 {
        self.take_write_at(client, link, now_ms())
    }
    pub fn take_write_at(&self, client: &str, link: &str, now: i64) -> i64 {
        let mut w = self.0.lock().unwrap();
        let wait = w.client_writes.check(client, now).max(w.link_writes.check(link, now));
        if wait > 0 {
            return wait;
        }
        w.client_writes.record(client, now);
        w.link_writes.record(link, now);
        0
    }
    #[cfg(test)]
    pub fn sizes(&self) -> [usize; 4] {
        let w = self.0.lock().unwrap();
        [w.assets.size(), w.api.size(), w.client_writes.size(), w.link_writes.size()]
    }
}

/// Which client a request is counted against. The listener is loopback-only, so the peer is
/// always loopback: `CF-Connecting-IP` is believed only when `Host` is one of this machine's
/// own public hostnames (`public_hosts`), and everything else shares the key `local`.
pub fn client_key(headers: &HeaderMap, public_hosts: &[String]) -> String {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::trim);
    let forwarded = get("cf-connecting-ip").and_then(|v| v.parse::<std::net::IpAddr>().ok());
    let host = get("host").map(str::to_lowercase);
    match (forwarded, host) {
        (Some(ip), Some(h)) if public_hosts.iter().any(|known| known == &h) => {
            format!("cf:{}", ip.to_string().to_lowercase())
        }
        _ => "local".into(),
    }
}

/// 429 body helper: whole seconds, at least one.
pub fn retry_after(wait_ms: i64) -> String {
    ((wait_ms as f64 / 1000.0).ceil().max(1.0) as i64).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_writes_are_spaced_and_capped() {
        let l = Limits::default();
        assert_eq!(l.take_write_at("c:k", "link", 0), 0);
        assert_eq!(l.take_write_at("c:k", "link", 100), 400);
        assert_eq!(l.take_write_at("c:k", "link", 500), 0);
        let mut t = 1000;
        let mut refused = 0;
        for _ in 0..40 {
            t += 600;
            if l.take_write_at("c:k", "link", t) > 0 {
                refused += 1;
            }
        }
        assert!(refused > 0, "20 a minute per client must refuse some of 40 writes in 24 s");
    }

    #[test]
    fn link_cap_ignores_forged_client_keys() {
        let l = Limits::default();
        let mut allowed = 0;
        for i in 0..60 {
            if l.take_write_at(&format!("k{i}"), "one-link", 1000 + i) == 0 {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 30);
    }

    #[test]
    fn a_refused_write_counts_against_neither_budget() {
        let l = Limits::default();
        assert_eq!(l.take_write_at("a", "L", 0), 0);
        assert!(l.take_write_at("a", "L", 10) > 0);
        assert_eq!(l.take_write_at("b", "L", 20), 0);
    }

    #[test]
    fn reads_have_separate_budgets_and_keys_are_bounded() {
        let l = Limits::default();
        for _ in 0..120 {
            assert_eq!(l.take_read_at(Read::Api, "local", 5), 0);
        }
        assert!(l.take_read_at(Read::Api, "local", 6) > 0);
        assert_eq!(l.take_read_at(Read::Assets, "local", 6), 0);
        for i in 0..(MAX_CLIENT_KEYS + 50) {
            l.take_read_at(Read::Api, &format!("k{i}"), 7);
        }
        assert_eq!(l.sizes()[1], MAX_CLIENT_KEYS);
    }

    #[test]
    fn client_key_honours_cf_ip_only_for_own_public_hosts() {
        let mut h = HeaderMap::new();
        h.insert("host", "Review.Example.Com".parse().unwrap());
        h.insert("cf-connecting-ip", "203.0.113.9".parse().unwrap());
        let known = vec!["review.example.com".to_string()];
        assert_eq!(client_key(&h, &known), "cf:203.0.113.9");
        assert_eq!(client_key(&h, &["other.example.com".to_string()]), "local");
        assert_eq!(client_key(&h, &[]), "local");
    }
}
