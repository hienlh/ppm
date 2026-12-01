//! In-memory vault grants (Settings 5-minute secure unlock and chat secure windows).
//! Keys are zeroed when expired, replaced, locked, or dropped.
use super::crypto::{zero_bytes, LockedTier, KEY_BYTES};
use super::files::now_ms;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

const SETTINGS_PREFIX: &str = "settings:";
pub const VAULT_SETTINGS_UNLOCK_MS: i64 = 5 * 60_000;
pub const VAULT_WINDOW_MINUTES: [i64; 3] = [5, 10, 15];

fn is_settings(holder: &str) -> bool {
    holder.starts_with(SETTINGS_PREFIX)
}

pub fn settings_holder(handle: Option<&str>) -> Option<String> {
    let h = handle?;
    if !(32..=128).contains(&h.len())
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let digest = Sha256::digest(h.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("{SETTINGS_PREFIX}{hex}"))
}

struct Grant {
    tier: LockedTier,
    holder: String,
    item_ids: Option<HashSet<String>>,
    expires_at: i64,
    dek: [u8; KEY_BYTES],
}

impl Drop for Grant {
    fn drop(&mut self) {
        zero_bytes(&mut self.dek);
    }
}

#[derive(Clone, Debug)]
pub struct GrantInfo {
    pub tier: LockedTier,
    pub settings: bool,
    pub expires_at: i64,
}

#[derive(Default)]
pub struct VaultGrants {
    grants: Mutex<HashMap<String, Grant>>,
}

impl VaultGrants {
    fn prune_expired(map: &mut HashMap<String, Grant>, now: i64) {
        map.retain(|_, g| g.expires_at > now);
    }

    pub fn open_settings(&self, tier: LockedTier, mut dek: [u8; KEY_BYTES], holder: String) -> Result<i64, String> {
        if tier != LockedTier::Secure {
            zero_bytes(&mut dek);
            return Err("Only the secure tier can stay open; a sealed key is used once.".into());
        }
        if !is_settings(&holder) {
            zero_bytes(&mut dek);
            return Err("A Settings unlock needs a page handle.".into());
        }
        let now = now_ms();
        let expires_at = now + VAULT_SETTINGS_UNLOCK_MS;
        let id = uuid::Uuid::new_v4().to_string();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        map.retain(|_, g| !(is_settings(&g.holder) && g.tier == tier));
        let copy = dek;
        zero_bytes(&mut dek);
        map.insert(
            id,
            Grant {
                tier,
                holder,
                item_ids: None,
                expires_at,
                dek: copy,
            },
        );
        Ok(expires_at)
    }

    pub fn open_window(
        &self,
        tier: LockedTier,
        session_id: &str,
        item_ids: &[String],
        minutes: i64,
        mut dek: [u8; KEY_BYTES],
    ) -> Result<String, String> {
        if tier != LockedTier::Secure {
            zero_bytes(&mut dek);
            return Err("Only the secure tier can stay open; a sealed key is used once.".into());
        }
        if !VAULT_WINDOW_MINUTES.contains(&minutes) {
            zero_bytes(&mut dek);
            return Err("A window lasts 5, 10 or 15 minutes.".into());
        }
        let now = now_ms();
        let expires_at = now + minutes * 60_000;
        let id = uuid::Uuid::new_v4().to_string();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        map.retain(|_, g| !(!is_settings(&g.holder) && g.holder == session_id));
        let copy = dek;
        zero_bytes(&mut dek);
        map.insert(
            id.clone(),
            Grant {
                tier,
                holder: session_id.to_string(),
                item_ids: Some(item_ids.iter().cloned().collect()),
                expires_at,
                dek: copy,
            },
        );
        Ok(id)
    }

    pub fn key_for(&self, tier: LockedTier, holder: &str, item_ids: Option<&[String]>) -> Option<[u8; KEY_BYTES]> {
        let now = now_ms();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        for g in map.values() {
            if g.tier != tier || g.holder != holder {
                continue;
            }
            let covered = match item_ids {
                None => g.item_ids.is_none(),
                Some(ids) => match &g.item_ids {
                    None => true,
                    Some(set) => ids.iter().all(|i| set.contains(i)),
                },
            };
            if covered {
                return Some(g.dek);
            }
        }
        None
    }

    pub fn settings_open_until(&self, tier: LockedTier) -> i64 {
        let now = now_ms();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        map.values()
            .find(|g| is_settings(&g.holder) && g.tier == tier && g.expires_at > now)
            .map(|g| g.expires_at)
            .unwrap_or(0)
    }

    pub fn lock(&self, tier: Option<LockedTier>) -> usize {
        let now = now_ms();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        let before = map.len();
        map.retain(|_, g| tier.is_some_and(|t| g.tier != t));
        before - map.len()
    }

    #[allow(dead_code)]
    pub fn lock_session(&self, session_id: &str) {
        let mut map = self.grants.lock().unwrap();
        map.retain(|_, g| !(!is_settings(&g.holder) && g.holder == session_id));
    }

    pub fn list(&self) -> Vec<GrantInfo> {
        let now = now_ms();
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        map.values()
            .filter(|g| g.expires_at > now)
            .map(|g| GrantInfo {
                tier: g.tier,
                settings: is_settings(&g.holder),
                expires_at: g.expires_at,
            })
            .collect()
    }
}
