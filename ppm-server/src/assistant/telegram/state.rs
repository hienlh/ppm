//! What the bridge must remember across a restart, in the `assistant_telegram_state` settings row (one JSON value,
//! so no migration): `offset` (the first update not yet handed on; Telegram forgets an update once a poll asks past
//! it), and per chat the messages it was still writing (`render`) and the cards whose buttons were live (`cards`).
//! After a restart nothing finishes them, so they are marked cut off rather than left looking alive.
//!
//! Two more lists keep a message from running twice (TS 5884e0be4): `handled`, the updates at or past `offset` that
//! were handed on already (the offset cannot pass them while an older one still waits, so after a restart Telegram
//! returns them again; dropped once the offset passes them), and `messages`, `<chat>:<message id>` of the last
//! messages handed on, so the same message arriving under another update id is not handled twice either.
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

pub const ROW: &str = "assistant_telegram_state";
const MAX_IDS_PER_CHAT: usize = 200;
/// Handed-on updates kept past the offset; past this the oldest go (the offset passes them soon).
pub const MAX_HANDLED_UPDATES: usize = 500;
/// Handed-on messages remembered by chat and message id.
pub const MAX_HANDLED_MESSAGES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Render,
    Cards,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct ChatMessages {
    pub render: Vec<i64>,
    pub cards: Vec<i64>,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct State {
    /// Update ids count per bot, so another bot's offset would skip or re-read this one's updates.
    pub bot_id: Option<String>,
    pub offset: i64,
    pub chats: BTreeMap<String, ChatMessages>,
    /// Update ids at or past `offset` already handed on, ascending.
    pub handled: Vec<i64>,
    /// `<chat>:<message id>` of the messages handed on most recently, oldest first.
    pub messages: Vec<String>,
}

/// The key a message is remembered by, or `None` for an update that carries no new message (an edit, a button).
pub fn message_key_of(update: &Value) -> Option<String> {
    let m = update.get("message")?;
    Some(format!("{}:{}", m["chat"]["id"].as_i64()?, m["message_id"].as_i64()?))
}

fn is_message_key(k: &str) -> bool {
    let Some((chat, id)) = k.split_once(':') else { return false };
    let chat = chat.strip_prefix('-').unwrap_or(chat);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(chat) && digits(id)
}

fn ids(v: &Value) -> Vec<i64> {
    let all: Vec<i64> = v.as_array().map(|a| a.iter().filter_map(|n| n.as_i64().filter(|n| *n > 0)).collect()).unwrap_or_default();
    all[all.len().saturating_sub(MAX_IDS_PER_CHAT)..].to_vec()
}

/// The stored state, or an empty one when the row is missing, malformed or another bot's.
pub fn read(raw: Option<&str>, bot_id: Option<&str>) -> State {
    let empty = || State { bot_id: bot_id.map(str::to_owned), ..Default::default() };
    let Some(parsed) = raw.and_then(|r| serde_json::from_str::<Value>(r).ok()).filter(Value::is_object) else { return empty() };
    let stored = parsed["botId"].as_str();
    if let (Some(mine), Some(theirs)) = (bot_id, stored) {
        if mine != theirs {
            log_info!("telegram", "{ROW} belongs to another bot; starting this one from an empty state");
            return empty();
        }
    }
    let mut chats = BTreeMap::new();
    for (chat, v) in parsed["chats"].as_object().into_iter().flatten() {
        let digits = chat.strip_prefix('-').unwrap_or(chat);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        chats.insert(chat.clone(), ChatMessages { render: ids(&v["render"]), cards: ids(&v["cards"]) });
    }
    let offset = parsed["offset"].as_i64().filter(|n| *n >= 0).unwrap_or(0);
    let mut handled: Vec<i64> =
        parsed["handled"].as_array().into_iter().flatten().filter_map(Value::as_i64).filter(|n| *n >= offset).collect();
    handled.sort_unstable();
    handled.dedup();
    handled.drain(..handled.len().saturating_sub(MAX_HANDLED_UPDATES));
    let mut messages: Vec<String> = parsed["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|k| is_message_key(k))
        .map(str::to_owned)
        .collect();
    messages.drain(..messages.len().saturating_sub(MAX_HANDLED_MESSAGES));
    State { bot_id: bot_id.or(stored).map(str::to_owned), offset, chats, handled, messages }
}

impl State {
    fn to_json(&self) -> Value {
        let chats: serde_json::Map<String, Value> =
            self.chats.iter().map(|(c, m)| (c.clone(), json!({"render":m.render,"cards":m.cards}))).collect();
        let mut v = json!({"offset":self.offset,"chats":chats});
        if let Some(b) = &self.bot_id {
            v["botId"] = json!(b);
        }
        if !self.handled.is_empty() {
            v["handled"] = json!(self.handled);
        }
        if !self.messages.is_empty() {
            v["messages"] = json!(self.messages);
        }
        v
    }
}

/// Holds the state in memory and hands every change to `save` (a handful of bytes each).
#[derive(Clone)]
pub struct Store {
    state: Arc<Mutex<State>>,
    save: Arc<dyn Fn(Value) + Send + Sync>,
}

impl Store {
    pub fn new(initial: State, save: Arc<dyn Fn(Value) + Send + Sync>) -> Self {
        Self { state: Arc::new(Mutex::new(initial)), save }
    }
    pub fn offset(&self) -> i64 {
        self.state.lock().unwrap().offset
    }
    pub fn set_offset(&self, offset: i64) {
        let mut s = self.state.lock().unwrap();
        if s.offset != offset {
            s.offset = offset;
            // The offset confirms everything before it to Telegram: nothing there comes back to skip.
            s.handled.retain(|id| *id >= offset);
            (self.save)(s.to_json());
        }
    }
    /// Whether this update, or the message it carries, was handed on already (before a restart too).
    pub fn was_handled(&self, update: &Value) -> bool {
        let s = self.state.lock().unwrap();
        update["update_id"].as_i64().is_some_and(|id| s.handled.contains(&id))
            || message_key_of(update).is_some_and(|k| s.messages.contains(&k))
    }
    /// The update was handed on: never hand it on again. Both lists are bounded.
    pub fn mark_handled(&self, update_id: i64, message_key: Option<String>) {
        let mut s = self.state.lock().unwrap();
        if update_id >= s.offset && !s.handled.contains(&update_id) {
            s.handled.push(update_id);
            s.handled.sort_unstable();
            let cut = s.handled.len().saturating_sub(MAX_HANDLED_UPDATES);
            s.handled.drain(..cut);
        }
        if let Some(k) = message_key.filter(|k| !s.messages.contains(k)) {
            s.messages.push(k);
            let cut = s.messages.len().saturating_sub(MAX_HANDLED_MESSAGES);
            s.messages.drain(..cut);
        }
        (self.save)(s.to_json());
    }
    pub fn add(&self, chat: &str, kind: Kind, id: i64) {
        let mut s = self.state.lock().unwrap();
        let m = s.chats.entry(chat.to_owned()).or_default();
        let list = if kind == Kind::Render { &mut m.render } else { &mut m.cards };
        if list.contains(&id) {
            return;
        }
        list.push(id);
        let cut = list.len().saturating_sub(MAX_IDS_PER_CHAT);
        list.drain(..cut);
        (self.save)(s.to_json());
    }
    pub fn remove(&self, chat: &str, kind: Kind, id: i64) {
        let mut s = self.state.lock().unwrap();
        let Some(m) = s.chats.get_mut(chat) else { return };
        let list = if kind == Kind::Render { &mut m.render } else { &mut m.cards };
        if !list.contains(&id) {
            return;
        }
        list.retain(|n| *n != id);
        if m.render.is_empty() && m.cards.is_empty() {
            s.chats.remove(chat);
        }
        (self.save)(s.to_json());
    }
    /// Every chat's unfinished messages, removed from the state.
    pub fn take_all(&self) -> BTreeMap<String, ChatMessages> {
        let mut s = self.state.lock().unwrap();
        let all = std::mem::take(&mut s.chats);
        (self.save)(s.to_json());
        all
    }
    pub fn forget_chat(&self, chat: &str) {
        let mut s = self.state.lock().unwrap();
        if s.chats.remove(chat).is_some() {
            (self.save)(s.to_json());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_bots_state_and_junk_are_set_aside() {
        let raw = r#"{"botId":"7","offset":42,"chats":{"5":{"render":[1,2,-3,"x"],"cards":[9]},"abc":{"render":[1]}}}"#;
        let s = read(Some(raw), Some("7"));
        assert_eq!((s.offset, s.chats.len()), (42, 1));
        assert_eq!(s.chats["5"], ChatMessages { render: vec![1, 2], cards: vec![9] });
        assert_eq!(read(Some(raw), Some("8")), State { bot_id: Some("8".into()), ..Default::default() });
        assert_eq!(read(Some("{nope"), None), State::default());
        assert_eq!(read(None, Some("7")).offset, 0);
    }
    #[test]
    fn skips_a_message_already_handed_on_that_arrives_under_another_update_id() {
        let store = Store::new(State { offset: 10, ..Default::default() }, Arc::new(|_| {}));
        store.mark_handled(12, Some("42:7".into()));
        let again = json!({"update_id":30,"message":{"message_id":7,"chat":{"id":42,"type":"private"},"date":0,"text":"x"}});
        assert!(store.was_handled(&again));
        let mut other = again.clone();
        other["message"]["message_id"] = json!(8);
        assert!(!store.was_handled(&other));
        // An edit carries the same message id and is not a repeat of the message.
        assert!(!store.was_handled(&json!({"update_id":31,"edited_message":again["message"]})));
        assert!(store.was_handled(&json!({"update_id":12})));
    }
    #[test]
    fn both_lists_stay_bounded_and_handled_ids_go_once_the_offset_passes_them() {
        let saved = Arc::new(Mutex::new(Value::Null));
        let sink = saved.clone();
        let store = Store::new(State::default(), Arc::new(move |v| *sink.lock().unwrap() = v));
        for i in 0..1200 {
            store.mark_handled(i, Some(format!("42:{i}")));
        }
        let row = || read(Some(&saved.lock().unwrap().to_string()), None);
        let s = row();
        assert_eq!(s.handled.len(), MAX_HANDLED_UPDATES);
        assert_eq!(s.handled[0], 1200 - MAX_HANDLED_UPDATES as i64);
        assert_eq!(s.messages.len(), MAX_HANDLED_MESSAGES);
        assert_eq!(s.messages.last().unwrap(), "42:1199");
        store.set_offset(1190);
        assert_eq!(row().handled, (1190..1200).collect::<Vec<_>>());
        // A row written by hand (or corrupted) is cleaned on read.
        let s = read(Some(r#"{"offset":5,"chats":{},"handled":[1,9,9,"x",7],"messages":["42:1","bad",3,"-5:2"]}"#), None);
        assert_eq!((s.handled, s.messages), (vec![7, 9], vec!["42:1".to_owned(), "-5:2".to_owned()]));
    }
    #[test]
    fn every_change_is_saved_and_a_finished_chat_is_dropped() {
        let saved = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink = saved.clone();
        let store = Store::new(State::default(), Arc::new(move |v| sink.lock().unwrap().push(v)));
        store.set_offset(5);
        store.set_offset(5);
        store.add("9", Kind::Render, 11);
        store.add("9", Kind::Render, 11);
        store.add("9", Kind::Cards, 12);
        store.remove("9", Kind::Render, 11);
        store.remove("9", Kind::Cards, 12);
        let log = saved.lock().unwrap();
        assert_eq!(log.len(), 5, "an unchanged value saves nothing");
        assert_eq!(log.last().unwrap(), &json!({"offset":5,"chats":{}}));
        drop(log);
        store.add("9", Kind::Cards, 1);
        assert_eq!(store.take_all()["9"].cards, [1]);
        assert!(store.take_all().is_empty());
    }
}
