use super::*;
use axum::body::Bytes;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

type Pair = (String, String);
struct Entry {
    message: String,
    done: oneshot::Sender<Value>,
}
#[derive(Clone, Default)]
pub(crate) struct Waits(Arc<Mutex<HashMap<Pair, Entry>>>);
pub(crate) struct Wait {
    waits: Waits,
    pair: Pair,
    message: String,
    rx: oneshot::Receiver<Value>,
}
impl Drop for Wait {
    fn drop(&mut self) {
        let mut waits = self.waits.0.lock().unwrap();
        if waits
            .get(&self.pair)
            .is_some_and(|entry| entry.message == self.message)
        {
            waits.remove(&self.pair);
        }
    }
}
impl Wait {
    /// Waits at most `timeout`, and never past an Antigravity caller's deadline (`super::capped_wait`):
    /// a later reply still reaches the caller as a new message.
    pub(crate) async fn outcome(mut self, timeout: Duration) -> Value {
        match tokio::time::timeout(super::capped_wait(timeout), &mut self.rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => json!({"replied":false,"reason":"cancelled"}),
            Err(_) => json!({"replied":false,"reason":"timeout"}),
        }
    }
}
impl Waits {
    pub(crate) fn start(
        &self,
        caller: &str,
        target: &str,
        message: &str,
    ) -> Result<Wait, &'static str> {
        let pair = (caller.to_owned(), target.to_owned());
        let mut waits = self.0.lock().unwrap();
        if waits.contains_key(&pair) {
            return Err("You are already waiting for this session; one wait per session at a time.");
        }
        let (tx, rx) = oneshot::channel();
        waits.insert(
            pair.clone(),
            Entry {
                message: message.to_string(),
                done: tx,
            },
        );
        Ok(Wait {
            waits: self.clone(),
            pair,
            message: message.to_string(),
            rx,
        })
    }
    pub(crate) fn is_waiting(&self, caller: &str, target: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .contains_key(&(caller.to_owned(), target.to_owned()))
    }
    pub(crate) fn settle(&self, caller: &str, target: Option<&str>, outcome: Value) -> usize {
        let mut waits = self.0.lock().unwrap();
        let keys: Vec<_> = waits
            .keys()
            .filter(|(a, b)| a == caller && target.is_none_or(|id| id == b))
            .cloned()
            .collect();
        keys.iter()
            .filter(|k| {
                waits
                    .remove(k)
                    .is_some_and(|e| e.done.send(outcome.clone()).is_ok())
            })
            .count()
    }
    pub(crate) fn target_card(&self, target: &str, card: Value) {
        let mut waits = self.0.lock().unwrap();
        let keys: Vec<_> = waits.keys().filter(|(_, id)| id == target).cloned().collect();
        for key in keys {
            if let Some(entry) = waits.remove(&key) {
                let _ = entry.done.send(json!({"replied":false,"reason":"waiting_for_user","card":card}));
            }
        }
    }
    pub(crate) fn incoming(&self, caller: &str, by: Value) {
        let who = match by["kind"].as_str() {
            Some("user") => "The user".to_owned(),
            Some("assistant") => "The PPM Assistant".to_owned(),
            Some("session") => match by["title"].as_str() {
                Some(title) if !title.is_empty() => format!("The chat {}", json!(title)),
                _ => "Another chat".to_owned(),
            },
            _ => "PPM".to_owned(),
        };
        let action = if by["queued"] == true {
            "It goes in once this turn ends: finish the step you are on and end your turn."
        } else {
            "Read it now and act on it."
        };
        let note = format!("{who} sent you a message, so this wait ended. {action} The other session was not stopped and keeps working. If it replies with send_to_session, that arrives as a new message; if it only finishes its turn, its answer shows in session_status. Look there rather than sending the request again or waiting again.");
        self.settle(caller, None, json!({"replied":false,"reason":"interrupted","by":by,"note":note}));
    }
    pub(crate) fn turn_ended(&self, target: &str, message: &str) {
        let mut waits = self.0.lock().unwrap();
        let keys: Vec<_> = waits
            .iter()
            .filter(|((_, id), e)| id == target && e.message == message)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            if let Some(e) = waits.remove(&k) {
                let _ = e
                    .done
                    .send(json!({"replied":false,"reason":"turn_ended_without_reply"}));
            }
        }
    }
}
pub(super) async fn stop(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    body: Bytes,
) -> Reply {
    if !valid(&id) {
        return Err(api::bad("Invalid session id"));
    }
    let input: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let target = match input.get("target") {
        Some(v) => Some(
            v.as_str()
                .filter(|x| valid(x))
                .ok_or_else(|| api::bad("Invalid target session id"))?
                .to_string(),
        ),
        None => None,
    };
    api::db(s.clone(),move|db|{
        api::chat_project_path(db,&s.home,&project)?;
        let caller=original(db,&project,&id)?.ok_or_else(||Failure(StatusCode::NOT_FOUND,"Session not found in this project".into()))?;
        let target=match target {Some(id)=>Some(original(db,&project,&id)?.unwrap_or(id)),None=>None};
        let stopped=s.collab_waits.settle(&caller,target.as_deref(),json!({"replied":false,"reason":"interrupted","by":{"kind":"user","stopped":true},"note":"The user stopped this wait so you can go on with other work. The other session was not stopped and keeps working. If it replies with send_to_session, that arrives as a new message; if it only finishes its turn, its answer shows in session_status. Look there rather than sending the request again or waiting again."}));
        Ok(api::ok(json!({"stopped":stopped})))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn card_releases_only_waiters_for_its_session() {
        let waits = Waits::default();
        let first = waits.start("caller", "child", "one").unwrap();
        let second = waits.start("peer", "child", "two").unwrap();
        let other = waits.start("caller", "another", "three").unwrap();
        let card = json!({"kind":"approval","title":"Bash"});
        waits.target_card("child", card.clone());
        for wait in [first, second] {
            let reply = wait.outcome(Duration::from_secs(1)).await;
            assert_eq!(reply, json!({"replied":false,"reason":"waiting_for_user","card":card}));
        }
        waits.turn_ended("another", "three");
        assert_eq!(other.outcome(Duration::from_secs(1)).await["reason"], "turn_ended_without_reply");
    }
    #[tokio::test]
    async fn turn_end_and_stop_are_scoped_to_the_delivery() {
        let waits = Waits::default();
        let first = waits.start("caller", "child", "one").unwrap();
        assert!(waits.is_waiting("caller", "child"));
        assert!(!waits.is_waiting("child", "caller"));
        assert!(waits.start("caller", "child", "two").is_err());
        waits.turn_ended("child", "older-turn");
        assert!(waits.start("caller", "child", "two").is_err());
        waits.turn_ended("child", "one");
        let second = waits.start("caller", "child", "two").unwrap();
        assert_eq!(
            first.outcome(Duration::from_secs(1)).await["reason"],
            "turn_ended_without_reply"
        );
        assert_eq!(waits.settle("caller", Some("other"), Value::Null), 0);
        assert_eq!(
            waits.settle("caller", Some("child"), json!({"replied":true})),
            1
        );
        assert_eq!(
            second.outcome(Duration::from_secs(1)).await["replied"],
            true
        );
    }
}
