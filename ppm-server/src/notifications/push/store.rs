//! Where Web Push keeps its key pair and its subscriptions: two rows of the settings store, the names the
//! reference uses. The subscription list also holds the PPM Android app's Firebase registrations
//! (`kind: "fcm"`), so every device is listed, tested and removed the same way.
use super::super::{now_ms, read, write};
use super::crypto::{generate_vapid_keys, VapidKeys};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const VAPID_ROW: &str = "web_push_vapid";
const SUBSCRIPTIONS_ROW: &str = "web_push_subscriptions";

/// Oldest dropped beyond this. Each one is a browser someone turned push on in.
pub const MAX_PUSH_DEVICES: usize = 50;

/// A browser's Web Push subscription. Rows saved before FCM have no `kind`.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Web {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default)]
    pub label: String,
    /// The page origin push was turned on from: where a click on the notification goes back to.
    #[serde(default)]
    pub origin: String,
    /// VAPID public key the subscription was made with. A push service refuses any other.
    #[serde(default)]
    pub vapid_key: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_success_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// The PPM Android app, reached through Firebase Cloud Messaging with its registration token.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Fcm {
    pub kind: String,
    pub id: String,
    pub token: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub origin: String,
    /// The app's Web Push keys (base64url): what `data.ppm` is encrypted for (RFC 8291). Rows saved before the
    /// app sent keys have none, and such a device is sent a generic push with no content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p256dh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_success_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Sub {
    Web(Web),
    Fcm(Fcm),
}

impl Sub {
    pub fn id(&self) -> &str {
        match self {
            Sub::Web(w) => &w.id,
            Sub::Fcm(f) => &f.id,
        }
    }
    fn endpoint(&self) -> Option<&str> {
        match self {
            Sub::Web(w) => Some(&w.endpoint),
            Sub::Fcm(_) => None,
        }
    }
    fn token(&self) -> Option<&str> {
        match self {
            Sub::Fcm(f) => Some(&f.token),
            Sub::Web(_) => None,
        }
    }
    pub fn last_error(&self) -> Option<&str> {
        match self {
            Sub::Web(w) => w.last_error.as_deref(),
            Sub::Fcm(f) => f.last_error.as_deref(),
        }
    }
    fn to_value(&self) -> Value {
        match self {
            Sub::Web(w) => serde_json::to_value(w),
            Sub::Fcm(f) => serde_json::to_value(f),
        }
        .unwrap_or(Value::Null)
    }
}

fn parse_sub(value: &Value) -> Option<Sub> {
    value["id"].as_str()?;
    if value["kind"] == "fcm" {
        value["token"].as_str()?;
        return serde_json::from_value(value.clone()).ok().map(Sub::Fcm);
    }
    value["endpoint"].as_str()?;
    value["p256dh"].as_str()?;
    value["auth"].as_str()?;
    serde_json::from_value(value.clone()).ok().map(Sub::Web)
}

pub fn list(db: &Connection) -> Vec<Sub> {
    match read(db, SUBSCRIPTIONS_ROW) {
        Some(Value::Array(items)) => items.iter().filter_map(parse_sub).collect(),
        _ => Vec::new(),
    }
}

fn save(db: &Connection, list: &[Sub]) -> rusqlite::Result<()> {
    write(db, SUBSCRIPTIONS_ROW, &Value::Array(list.iter().map(Sub::to_value).collect()))
}

/// One read-modify-write of the list that no other connection can interleave with: deliveries to several
/// devices finish at the same time and each records its own outcome.
fn mutate<T>(db: &mut Connection, change: impl FnOnce(Vec<Sub>) -> (Vec<Sub>, Option<T>)) -> rusqlite::Result<Option<T>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (next, out) = change(list(&tx));
    save(&tx, &next)?;
    tx.commit()?;
    Ok(out)
}

fn is_keys(value: &Value) -> bool {
    value["publicKey"].is_string() && value["privateJwk"].is_object()
}

/// The server's key pair, generated and stored the first time anything asks.
pub fn vapid(db: &mut Connection) -> Result<VapidKeys, String> {
    let existing = read(db, VAPID_ROW);
    if let Some(v) = existing.as_ref().filter(|v| is_keys(v)) {
        return Ok(VapidKeys { public_key: v["publicKey"].as_str().unwrap_or("").to_owned(), private_jwk: v["privateJwk"].clone() });
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    // Two first requests at once must not mint two key pairs: the second would orphan whatever subscribed against the first.
    if let Some(v) = read(&tx, VAPID_ROW).filter(is_keys) {
        return Ok(VapidKeys { public_key: v["publicKey"].as_str().unwrap_or("").to_owned(), private_jwk: v["privateJwk"].clone() });
    }
    let keys = generate_vapid_keys()?;
    write(&tx, VAPID_ROW, &json!({"publicKey":keys.public_key,"privateJwk":keys.private_jwk})).map_err(|e| e.to_string())?;
    if existing.is_some() {
        // A push service refuses a subscription made with another key, so every browser has to subscribe again.
        log_warn!("web-push", "VAPID keys unreadable — generated a new pair; {} push subscription(s) must subscribe again", list(&tx).len());
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(keys)
}

pub struct NewWeb<'a> {
    pub endpoint: &'a str,
    pub p256dh: &'a str,
    pub auth: &'a str,
    pub label: &'a str,
    pub origin: &'a str,
    pub vapid_key: &'a str,
}

/// Add a browser, or refresh it if the endpoint is already known. Newest first.
pub fn upsert_web(db: &mut Connection, new: NewWeb) -> rusqlite::Result<Web> {
    let kept = mutate(db, |list| {
        let existing = list.iter().find_map(|s| match s {
            Sub::Web(w) if w.endpoint == new.endpoint => Some(w.clone()),
            _ => None,
        });
        let record = match existing {
            Some(w) => Web {
                endpoint: new.endpoint.into(),
                p256dh: new.p256dh.into(),
                auth: new.auth.into(),
                label: new.label.into(),
                origin: new.origin.into(),
                vapid_key: new.vapid_key.into(),
                last_error: None,
                ..w
            },
            None => Web {
                kind: None,
                id: uuid::Uuid::new_v4().to_string(),
                endpoint: new.endpoint.into(),
                p256dh: new.p256dh.into(),
                auth: new.auth.into(),
                label: new.label.into(),
                origin: new.origin.into(),
                vapid_key: new.vapid_key.into(),
                created_at: now_ms(),
                last_success_at: None,
                last_error: None,
            },
        };
        let mut next = vec![Sub::Web(record.clone())];
        next.extend(list.into_iter().filter(|s| s.endpoint() != Some(new.endpoint)));
        next.truncate(MAX_PUSH_DEVICES);
        (next, Some(record))
    })?;
    Ok(kept.expect("set above"))
}

pub struct NewFcm<'a> {
    pub token: &'a str,
    pub label: &'a str,
    pub origin: &'a str,
    /// The app's `keys` (`p256dh`, `auth`). Whatever comes with the token replaces what was saved, so a device that
    /// sends the token without keys is not left with a key it no longer holds.
    pub keys: Option<(&'a str, &'a str)>,
    /// The subscription this device held before (its saved device id): a new token replaces that row and keeps its id.
    pub replace_id: Option<&'a str>,
}

/// Add an Android device, or refresh it if the token (or the row it replaces) is already known.
pub fn upsert_fcm(db: &mut Connection, new: NewFcm) -> rusqlite::Result<Fcm> {
    let kept = mutate(db, |list| {
        let existing = list
            .iter()
            .find(|s| s.token() == Some(new.token))
            .or_else(|| new.replace_id.and_then(|id| list.iter().find(|s| s.id() == id)))
            .cloned();
        let record = Fcm {
            kind: "fcm".into(),
            id: existing.as_ref().map_or_else(|| uuid::Uuid::new_v4().to_string(), |e| e.id().to_owned()),
            token: new.token.into(),
            label: new.label.into(),
            origin: new.origin.into(),
            p256dh: new.keys.map(|k| k.0.to_owned()),
            auth: new.keys.map(|k| k.1.to_owned()),
            created_at: match &existing {
                Some(Sub::Fcm(f)) => f.created_at,
                Some(Sub::Web(w)) => w.created_at,
                None => now_ms(),
            },
            last_success_at: match &existing {
                Some(Sub::Fcm(f)) => f.last_success_at,
                _ => None,
            },
            last_error: None,
        };
        let mut next = vec![Sub::Fcm(record.clone())];
        next.extend(list.into_iter().filter(|s| s.token() != Some(new.token) && s.id() != record.id && new.replace_id != Some(s.id())));
        next.truncate(MAX_PUSH_DEVICES);
        (next, Some(record))
    })?;
    Ok(kept.expect("set above"))
}

#[derive(Default)]
pub struct Match<'a> {
    pub id: Option<&'a str>,
    pub endpoint: Option<&'a str>,
    pub token: Option<&'a str>,
}

pub fn remove(db: &mut Connection, m: Match) -> rusqlite::Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let all = list(&tx);
    let keep: Vec<Sub> = all
        .iter()
        .filter(|s| {
            !(m.id.is_some_and(|i| !i.is_empty() && s.id() == i))
                && !(m.endpoint.is_some_and(|e| !e.is_empty() && s.endpoint() == Some(e)))
                && !(m.token.is_some_and(|t| !t.is_empty() && s.token() == Some(t)))
        })
        .cloned()
        .collect();
    if keep.len() == all.len() {
        return Ok(false);
    }
    save(&tx, &keep)?;
    tx.commit()?;
    Ok(true)
}

pub enum Outcome {
    Success,
    Error(String),
}

/// Record what the last delivery to one device did. A device removed meanwhile is left alone.
pub fn record_outcome(db: &mut Connection, id: &str, outcome: Outcome) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut all = list(&tx);
    let Some(sub) = all.iter_mut().find(|s| s.id() == id) else { return Ok(()) };
    let (success, error) = match outcome {
        Outcome::Success => (Some(now_ms()), None),
        Outcome::Error(e) => (None, Some(e)),
    };
    let (last_success_at, last_error) = match sub {
        Sub::Web(w) => (&mut w.last_success_at, &mut w.last_error),
        Sub::Fcm(f) => (&mut f.last_success_at, &mut f.last_error),
    };
    if success.is_some() {
        *last_success_at = success;
    }
    *last_error = error;
    save(&tx, &all)?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT)", []).unwrap();
        db
    }
    fn web<'a>(endpoint: &'a str, label: &'a str) -> NewWeb<'a> {
        NewWeb { endpoint, p256dh: "p", auth: "a", label, origin: "http://o", vapid_key: "k" }
    }

    #[test]
    fn the_vapid_pair_is_made_once_and_kept() {
        let mut db = db();
        let first = vapid(&mut db).unwrap();
        assert_eq!(vapid(&mut db).unwrap().public_key, first.public_key);
        write(&db, VAPID_ROW, &json!({"publicKey":1})).unwrap();
        assert_ne!(vapid(&mut db).unwrap().public_key, first.public_key);
    }
    #[test]
    fn a_known_endpoint_is_refreshed_and_the_newest_comes_first() {
        let mut db = db();
        let a = upsert_web(&mut db, web("https://a", "A")).unwrap();
        upsert_web(&mut db, web("https://b", "B")).unwrap();
        record_outcome(&mut db, &a.id, Outcome::Error("boom".into())).unwrap();
        let again = upsert_web(&mut db, web("https://a", "A2")).unwrap();
        assert_eq!(again.id, a.id);
        let all = list(&db);
        assert_eq!(all.iter().map(Sub::id).collect::<Vec<_>>(), vec![a.id.as_str(), all[1].id()]);
        assert_eq!(all.len(), 2);
        assert!(all[0].last_error().is_none());
    }
    #[test]
    fn the_list_is_capped_and_a_device_removable_by_any_name() {
        let mut db = db();
        for i in 0..MAX_PUSH_DEVICES + 3 {
            upsert_web(&mut db, web(&format!("https://e{i}"), "x")).unwrap();
        }
        assert_eq!(list(&db).len(), MAX_PUSH_DEVICES);
        let phone = upsert_fcm(&mut db, NewFcm { token: "tok", label: "Pixel", origin: "", keys: None, replace_id: None }).unwrap();
        let moved = upsert_fcm(&mut db, NewFcm { token: "tok2", label: "Pixel", origin: "", keys: None, replace_id: Some(&phone.id) }).unwrap();
        assert_eq!(moved.id, phone.id);
        assert!(!remove(&mut db, Match { token: Some("tok"), ..Default::default() }).unwrap());
        assert!(remove(&mut db, Match { token: Some("tok2"), ..Default::default() }).unwrap());
        assert!(remove(&mut db, Match { endpoint: Some("https://e52"), ..Default::default() }).unwrap());
        assert!(!remove(&mut db, Match::default()).unwrap());
    }
    #[test]
    fn the_same_token_again_overwrites_its_keys() {
        let mut db = db();
        let new = |keys| NewFcm { token: "tok", label: "Pixel", origin: "", keys, replace_id: None };
        let first = upsert_fcm(&mut db, new(Some(("k1", "a1")))).unwrap();
        assert_eq!((first.p256dh.as_deref(), first.auth.as_deref()), (Some("k1"), Some("a1")));
        let again = upsert_fcm(&mut db, new(Some(("k2", "a2")))).unwrap();
        assert_eq!(again.id, first.id);
        match &list(&db)[..] {
            [Sub::Fcm(f)] => assert_eq!((f.p256dh.as_deref(), f.auth.as_deref()), (Some("k2"), Some("a2"))),
            other => panic!("one device expected, got {other:?}"),
        }
        let none = upsert_fcm(&mut db, new(None)).unwrap();
        assert_eq!((none.p256dh, none.auth), (None, None));
    }
    #[test]
    fn a_row_saved_before_keys_still_reads_and_writes_back_without_them() {
        let mut db = db();
        write(&db, SUBSCRIPTIONS_ROW, &json!([{"kind":"fcm","id":"i","token":"tok","label":"Pixel","origin":"","createdAt":5}])).unwrap();
        match &list(&db)[..] {
            [Sub::Fcm(f)] => assert!(f.p256dh.is_none() && f.auth.is_none()),
            other => panic!("old row lost: {other:?}"),
        }
        record_outcome(&mut db, "i", Outcome::Success).unwrap();
        let raw = read(&db, SUBSCRIPTIONS_ROW).unwrap();
        assert!(raw[0].get("p256dh").is_none() && raw[0].get("auth").is_none());
    }
}
