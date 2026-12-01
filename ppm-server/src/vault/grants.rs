//! In-memory vault grants (Settings 5-minute secure unlock and chat secure windows).
//! Keys are zeroed when expired (via scheduled timer even while idle), replaced, locked, or dropped.
use super::crypto::{zero_bytes, LockedTier, KEY_BYTES};
use super::files::now_ms;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    timer: Option<tokio::task::AbortHandle>,
}

impl Drop for Grant {
    fn drop(&mut self) {
        if let Some(t) = self.timer.take() {
            t.abort();
        }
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
    grants: Arc<Mutex<HashMap<String, Grant>>>,
}

impl VaultGrants {
    fn prune_expired(map: &mut HashMap<String, Grant>, now: i64) {
        map.retain(|_, g| g.expires_at > now);
    }

    fn schedule_expiry(&self, grant_id: &str, duration_ms: u64) -> Option<tokio::task::AbortHandle> {
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let weak = Arc::downgrade(&self.grants);
        let id = grant_id.to_string();
        Some(
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(duration_ms)).await;
                if let Some(map) = weak.upgrade() {
                    map.lock().unwrap().remove(&id);
                }
            })
            .abort_handle(),
        )
    }

    fn insert_grant(
        &self,
        tier: LockedTier,
        holder: String,
        item_ids: Option<HashSet<String>>,
        duration_ms: i64,
        mut dek: [u8; KEY_BYTES],
        replace_settings: bool,
    ) -> (String, i64) {
        let now = now_ms();
        let expires_at = now + duration_ms;
        let id = uuid::Uuid::new_v4().to_string();
        let timer = self.schedule_expiry(&id, duration_ms.max(0) as u64);
        let mut map = self.grants.lock().unwrap();
        Self::prune_expired(&mut map, now);
        if replace_settings {
            map.retain(|_, g| !(is_settings(&g.holder) && g.tier == tier));
        } else {
            map.retain(|_, g| !(!is_settings(&g.holder) && g.holder == holder));
        }
        let copy = dek;
        zero_bytes(&mut dek);
        map.insert(
            id.clone(),
            Grant {
                tier,
                holder,
                item_ids,
                expires_at,
                dek: copy,
                timer,
            },
        );
        (id, expires_at)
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
        let (_, expires_at) = self.insert_grant(tier, holder, None, VAULT_SETTINGS_UNLOCK_MS, dek, true);
        zero_bytes(&mut dek);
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
        let (id, _) = self.insert_grant(
            tier,
            session_id.to_string(),
            Some(item_ids.iter().cloned().collect()),
            minutes * 60_000,
            dek,
            false,
        );
        zero_bytes(&mut dek);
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

    #[cfg(test)]
    fn raw_entry_count(&self) -> usize {
        self.grants.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scheduled_expiry_destroys_grants_even_while_idle() {
        let grants = VaultGrants::default();
        let holder = settings_holder(Some("handle-abcdefghijklmnopqrstuvwxyz012345")).unwrap();
        grants.insert_grant(LockedTier::Secure, holder, None, 60, [0xAA; KEY_BYTES], true);
        grants.insert_grant(
            LockedTier::Secure,
            "sess-1".to_string(),
            Some(["item-1".to_string()].into_iter().collect()),
            60,
            [0xBB; KEY_BYTES],
            false,
        );
        assert_eq!(grants.raw_entry_count(), 2);

        // Wait past expiry without calling any read/prune method on `grants`.
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(grants.raw_entry_count(), 0);
    }

    #[tokio::test]
    async fn lock_session_revokes_only_target_session() {
        let grants = VaultGrants::default();
        grants
            .open_window(LockedTier::Secure, "s1", &["i1".into()], 10, [1u8; KEY_BYTES])
            .unwrap();
        grants
            .open_window(LockedTier::Secure, "s2", &["i1".into()], 10, [2u8; KEY_BYTES])
            .unwrap();
        assert_eq!(grants.raw_entry_count(), 2);
        grants.lock_session("s1");
        assert_eq!(grants.raw_entry_count(), 1);
        assert!(grants.key_for(LockedTier::Secure, "s1", Some(&["i1".into()])).is_none());
        assert!(grants.key_for(LockedTier::Secure, "s2", Some(&["i1".into()])).is_some());
    }
}
