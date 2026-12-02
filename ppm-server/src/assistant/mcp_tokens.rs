//! Scoped per-session capability tokens for `/api/assistant-mcp`, matching TS
//! `src/services/mcp-session-tokens.ts` and `src/services/assistant-mcp/assistant-mcp-tokens.ts`.
//!
//! - Tokens live in memory only: a restart revokes every one.
//! - Each Assistant session reuses its active token across turns until explicitly revoked or evicted.
//! - Lookups hash the presented token with SHA-256 and confirm with a constant-time byte compare;
//!   tokens over 200 bytes are rejected before hashing.
//! - Eviction is least-recently-used past `MAX_ASSISTANT_MCP_TOKENS` (128), skipping tokens
//!   currently held by a live subprocess (`holds > 0`). Explicit `revoke(session_id)` removes the
//!   token immediately even while held (e.g. when the Assistant session is deleted).
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

pub(crate) const MAX_ASSISTANT_MCP_TOKENS: usize = 128;
const MAX_TOKEN_LEN: usize = 200;

struct Entry {
    session_id: String,
    digest: [u8; 32],
    holds: usize,
}

#[derive(Default)]
struct Store {
    by_digest: HashMap<[u8; 32], Entry>,
    /// Least-recently-used first: `(session_id, token)`.
    lru: VecDeque<(String, String)>,
}

#[derive(Clone)]
pub(crate) struct Tokens {
    inner: Arc<Mutex<Store>>,
    max: usize,
}

impl Default for Tokens {
    fn default() -> Self {
        Self::with_max(MAX_ASSISTANT_MCP_TOKENS)
    }
}

fn digest_of(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    let rng = SystemRandom::new();
    if rng.fill(&mut bytes).is_err() {
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        bytes[..16].copy_from_slice(a.as_bytes());
        bytes[16..].copy_from_slice(b.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

impl Tokens {
    pub(crate) fn with_max(max: usize) -> Self {
        Self { inner: Arc::new(Mutex::new(Store::default())), max: max.max(1) }
    }

    fn mint_inner(&self, session_id: &str, hold: bool) -> String {
        let mut st = self.inner.lock().unwrap();
        if let Some(pos) = st.lru.iter().position(|(sid, _)| sid == session_id) {
            let (sid, token) = st.lru.remove(pos).unwrap();
            let digest = digest_of(&token);
            if let Some(entry) = st.by_digest.get_mut(&digest) {
                if hold {
                    entry.holds = entry.holds.saturating_add(1);
                }
                st.lru.push_back((sid, token.clone()));
                return token;
            }
        }
        // Evict least-recently-used unheld entries to make room. If every entry is held, allow growth
        // past `max` so running processes bound it instead (matching TS `holdTokens`).
        let mut idx = 0;
        while st.lru.len() >= self.max && idx < st.lru.len() {
            let digest = digest_of(&st.lru[idx].1);
            let is_held = st.by_digest.get(&digest).is_some_and(|e| e.holds > 0);
            if is_held {
                idx += 1;
            } else {
                let (_, evicted_token) = st.lru.remove(idx).unwrap();
                st.by_digest.remove(&digest_of(&evicted_token));
            }
        }
        let token = generate_token();
        let digest = digest_of(&token);
        st.by_digest.insert(
            digest,
            Entry {
                session_id: session_id.to_owned(),
                digest,
                holds: usize::from(hold),
            },
        );
        st.lru.push_back((session_id.to_owned(), token.clone()));
        token
    }

    /// Mints (or reuses) a session token and increments its active-subprocess hold count.
    pub(crate) fn mint_held(&self, session_id: &str) -> String {
        self.mint_inner(session_id, true)
    }

    /// Mints (or reuses) a session token without pinning it against LRU eviction.
    #[allow(dead_code)]
    pub(crate) fn mint(&self, session_id: &str) -> String {
        self.mint_inner(session_id, false)
    }

    /// Releases one subprocess hold when its `Access` drops. The token remains valid for subsequent
    /// turns of the same live session until revoked or evicted past `max`.
    pub(crate) fn release_hold(&self, token: &str) {
        let digest = digest_of(token);
        let mut st = self.inner.lock().unwrap();
        if let Some(entry) = st.by_digest.get_mut(&digest) {
            entry.holds = entry.holds.saturating_sub(1);
        }
    }

    /// Resolves a presented bearer token to its bound session id, or `None`.
    pub(crate) fn resolve(&self, token: &str) -> Option<String> {
        if token.is_empty() || token.len() > MAX_TOKEN_LEN {
            return None;
        }
        let digest = digest_of(token);
        let st = self.inner.lock().unwrap();
        let entry = st.by_digest.get(&digest)?;
        ct_eq(&entry.digest, &digest).then(|| entry.session_id.clone())
    }

    /// Immediately revokes any token bound to `session_id`, even if held by a running process.
    pub(crate) fn revoke(&self, session_id: &str) -> bool {
        let mut st = self.inner.lock().unwrap();
        let Some(pos) = st.lru.iter().position(|(sid, _)| sid == session_id) else {
            return false;
        };
        let (_, token) = st.lru.remove(pos).unwrap();
        st.by_digest.remove(&digest_of(&token));
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().lru.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_token_per_session_and_rejects_oversized_or_unknown() {
        let store = Tokens::default();
        let t1 = store.mint("sess-a");
        let t2 = store.mint("sess-a");
        assert_eq!(t1, t2);
        assert_eq!(store.resolve(&t1).as_deref(), Some("sess-a"));
        assert_eq!(store.resolve(""), None);
        assert_eq!(store.resolve("not-a-token"), None);
        assert_eq!(store.resolve(&"x".repeat(201)), None);
    }

    #[test]
    fn revoke_invalidates_even_held_tokens_immediately() {
        let store = Tokens::default();
        let t = store.mint_held("sess-del");
        assert_eq!(store.resolve(&t).as_deref(), Some("sess-del"));
        assert!(store.revoke("sess-del"));
        assert_eq!(store.resolve(&t), None);
        assert!(!store.revoke("sess-del"));
        // Releasing a revoked token is a harmless no-op.
        store.release_hold(&t);
    }

    #[test]
    fn lru_eviction_skips_held_tokens_and_evicts_oldest_unheld() {
        let store = Tokens::with_max(3);
        let t1 = store.mint_held("s1");
        let t2 = store.mint("s2");
        let t3 = store.mint("s3");
        // Refresh s2 so s3 is oldest unheld.
        assert_eq!(store.mint("s2"), t2);
        let t4 = store.mint("s4");
        assert_eq!(store.len(), 3);
        // s1 is held, s2 was refreshed -> s3 was evicted.
        assert_eq!(store.resolve(&t1).as_deref(), Some("s1"));
        assert_eq!(store.resolve(&t2).as_deref(), Some("s2"));
        assert_eq!(store.resolve(&t3), None);
        assert_eq!(store.resolve(&t4).as_deref(), Some("s4"));

        // Release s1 hold; now s1 is oldest unheld and gets evicted on s5.
        store.release_hold(&t1);
        let t5 = store.mint("s5");
        assert_eq!(store.resolve(&t1), None);
        assert_eq!(store.resolve(&t5).as_deref(), Some("s5"));
    }

    #[test]
    fn store_grows_past_max_when_all_tokens_are_held() {
        let store = Tokens::with_max(2);
        let t1 = store.mint_held("s1");
        let t2 = store.mint_held("s2");
        let t3 = store.mint_held("s3");
        assert_eq!(store.len(), 3);
        assert_eq!(store.resolve(&t1).as_deref(), Some("s1"));
        assert_eq!(store.resolve(&t2).as_deref(), Some("s2"));
        assert_eq!(store.resolve(&t3).as_deref(), Some("s3"));
    }
}
