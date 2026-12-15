//! Keep suggestion source links usable after the live message has moved into history.
use crate::Server;
use std::{collections::VecDeque, sync::Mutex};

struct Entry { key: String, source: Option<(String, String)>, turn: Option<(String, String)> }
static LINKS: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn join(key: String, source: Option<(String, String)>, turn: Option<(String, String)>) -> Option<(String, String, String, String)> {
    let mut links = LINKS.lock().unwrap();
    if !links.iter().any(|e| e.key == key) {
        links.push_back(Entry { key: key.clone(), source: None, turn: None });
    }
    let entry = links.iter_mut().find(|e| e.key == key).unwrap();
    if source.is_some() { entry.source = source; }
    if turn.is_some() { entry.turn = turn; }
    let ready = match (&entry.source, &entry.turn) {
        (Some((session, card)), Some((owner, turn))) => Some((session.clone(), card.clone(), owner.clone(), turn.clone())),
        _ => None,
    };
    while links.len() > 500 { links.pop_front(); }
    ready
}

fn record(s: &Server, client: &str, source: Option<(String, String)>, turn: Option<(String, String)>) {
    let key = format!("{}\0{client}", s.home.display());
    let Some((session, card, owner, turn)) = join(key, source, turn) else { return };
    let server = s.clone();
    tokio::spawn(async move {
        let _ = crate::api::db(server, move |db| {
            // Client ids alone do not authorize a cross-session link.
            if crate::org::members::canonical(db, &session)? != crate::org::members::canonical(db, &owner)? { return Ok(()); }
            db.execute("UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.sourceMessage.turnId',?1)
                WHERE id=?2 AND kind='rules_change'", rusqlite::params![turn,card])?;
            Ok(())
        }).await;
    });
}

pub(crate) fn proposed(s: &Server, client: &str, session: &str, card: &str) {
    record(s, client, Some((session.into(), card.into())), None);
}

pub(crate) fn bound(s: &Server, session: &str, event: &serde_json::Value) {
    if event["type"] != "turn_started" { return; }
    if let (Some(client), Some(turn)) = (event["clientMessageId"].as_str(), event["turnId"].as_str()) {
        if !client.is_empty() && !turn.is_empty() { record(s, client, None, Some((session.into(), turn.into()))); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_and_turn_can_arrive_in_either_order() {
        assert!(join("source-first".into(), Some(("s".into(),"c".into())), None).is_none());
        assert_eq!(join("source-first".into(), None, Some(("s".into(),"t".into()))).unwrap(), ("s".into(),"c".into(),"s".into(),"t".into()));
        assert!(join("turn-first".into(), None, Some(("s".into(),"t".into()))).is_none());
        assert!(join("turn-first".into(), Some(("s".into(),"c".into())), None).is_some());
    }
}
