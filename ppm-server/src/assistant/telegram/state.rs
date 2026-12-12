//! What the bridge must remember across a restart, in the `assistant_telegram_state` settings row (one JSON value,
//! so no migration): `offset` (the first update not yet handed on; Telegram forgets an update once a poll asks past
//! it), and per chat the messages it was still writing (`render`) and the cards whose buttons were live (`cards`).
//! After a restart nothing finishes them, so they are marked cut off rather than left looking alive.
//!
//! `handled` lists updates at or past `offset` that were handed on already: the offset cannot pass them while an older
//! one still waits, so after a restart Telegram returns them again, and without this list each would reach the
//! Assistant a second time. `messages` keeps `<chat>:<message id>` of the last messages handed on, so the same message
//! under another update id is not handled twice either.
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

/// The key a message is remembered by, or `None` for an update that carries no new message (`messageKeyOf`).
pub fn message_key_of(update: &Value) -> Option<String> {
    let m = update.get("message")?;
    Some(format!("{}:{}", m["chat"]["id"].as_i64()?, m["message_id"].as_i64()?))
}

fn message_key_ok(k: &str) -> bool {
    let Some((chat, id)) = k.split_once(':') else { return false };
    let chat = chat.strip_prefix('-').unwrap_or(chat);
    !chat.is_empty() && !id.is_empty() && chat.bytes().all(|b| b.is_ascii_digit()) && id.bytes().all(|b| b.is_ascii_digit())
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
    let handled = handled[handled.len().saturating_sub(MAX_HANDLED_UPDATES)..].to_vec();
    let messages: Vec<String> = parsed["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|k| message_key_ok(k))
        .map(str::to_owned)
        .collect();
    let messages = messages[messages.len().saturating_sub(MAX_HANDLED_MESSAGES)..].to_vec();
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
    pub fn mark_handled(&self, update_id: i64, message_key: Option<&str>) {
        let mut s = self.state.lock().unwrap();
        if update_id >= s.offset && !s.handled.contains(&update_id) {
            s.handled.push(update_id);
            s.handled.sort_unstable();
            let cut = s.handled.len().saturating_sub(MAX_HANDLED_UPDATES);
            s.handled.drain(..cut);
        }
        if let Some(k) = message_key.filter(|k| !s.messages.iter().any(|m| m == k)) {
            s.messages.push(k.to_owned());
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
