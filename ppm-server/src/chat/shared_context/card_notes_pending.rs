//! The answered-card notes an Assistant turn's context told, held by the chat until that turn has started.
//!
//! `prepare_for_turn` builds the "Cards the user answered" entry without taking anything off the queue. The chat holds
//! what each message told here, under the message's client id, and takes those notes off the queue when the provider
//! reports `turn_started` for that message: from then on the model has the prompt, so the notes are in the transcript
//! and the next turn does not need them again. A turn that fails before it starts (a provider that cannot start, a
//! refused account, a closed CLI) leaves them queued, and the next turn, typed or opened by PPM, tells them again.
use crate::assistant::card_notes::CardAnswerNote;

/// The Assistant session the notes were read for, and the notes.
pub(crate) type CardNotesCommit = (String, Vec<CardAnswerNote>);

/// Most messages whose notes wait for their turn to start; older ones are dropped (their notes simply stay queued).
const MAX_HELD: usize = 8;

#[derive(Default)]
pub(crate) struct PendingCardNotes {
    held: Vec<(String, CardNotesCommit)>,
}

impl PendingCardNotes {
    /// Holds what the context for message `client_id` told. A message without a client id can never be matched with its
    /// start, so its notes are handed back to be taken at once (the behaviour before the start was waited for).
    pub(crate) fn hold(&mut self, client_id: &str, commit: CardNotesCommit) -> Option<CardNotesCommit> {
        if client_id.is_empty() {
            return Some(commit);
        }
        self.held.retain(|(id, _)| id != client_id);
        self.held.push((client_id.to_owned(), commit));
        if self.held.len() > MAX_HELD {
            self.held.drain(..self.held.len() - MAX_HELD);
        }
        None
    }

    /// The notes to take off the queue now that the turn for `client_id` has started; none for a turn PPM did not
    /// build a context for (the CLI's own turn, a message whose context told no cards).
    pub(crate) fn started(&mut self, client_id: Option<&str>) -> Option<CardNotesCommit> {
        let id = client_id.filter(|id| !id.is_empty())?;
        let at = self.held.iter().position(|(held, _)| held == id)?;
        Some(self.held.remove(at).1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::card_notes::{NoteChannel, NotedCardAnswer};

    fn commit(card: &str) -> CardNotesCommit {
        (
            "main".into(),
            vec![CardAnswerNote::Card {
                card_id: card.into(),
                at: 1,
                channel: NoteChannel::Ppm,
                answer: NotedCardAnswer::Ok { draft_to: None },
                project_name: "p".into(),
                to_chat: false,
            }],
        )
    }

    #[test]
    fn only_the_start_of_the_same_message_releases_its_notes() {
        let mut p = PendingCardNotes::default();
        assert!(p.hold("m1", commit("a")).is_none());
        assert!(p.started(Some("cli-own")).is_none(), "a turn PPM built nothing for takes nothing");
        assert!(p.started(None).is_none());
        assert_eq!(p.started(Some("m1")), Some(commit("a")));
        assert!(p.started(Some("m1")).is_none(), "released once");
    }

    #[test]
    fn a_message_without_an_id_hands_its_notes_back_and_a_rebuilt_message_replaces_its_hold() {
        let mut p = PendingCardNotes::default();
        assert_eq!(p.hold("", commit("a")), Some(commit("a")));
        p.hold("m1", commit("a"));
        p.hold("m1", commit("b"));
        assert_eq!(p.started(Some("m1")), Some(commit("b")));
    }

    #[test]
    fn only_the_latest_holds_are_kept() {
        let mut p = PendingCardNotes::default();
        for n in 0..(MAX_HELD + 2) {
            p.hold(&format!("m{n}"), commit("a"));
        }
        assert!(p.started(Some("m0")).is_none() && p.started(Some("m1")).is_none());
        assert!(p.started(Some(&format!("m{}", MAX_HELD + 1))).is_some());
    }
}
