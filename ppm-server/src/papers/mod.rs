//! Signed papers (ppm/482): the user signs, in advance, one exact action a later turn may run without a card, the way
//! a director signs a paper that is shown when the work is done.
//!
//! - `store`: the paper book (who signed what, when, through which channel; every use).
//! - `target`, `target_shell`: what a call is, the calls a paper may stand for (a limit reset, a message sent out with
//!   its draft, a merge once CI is green, a message to a chat), and the on-the-spot list no paper ever opens.
//! - `conditions`: what must still hold when a paper is used (the draft unchanged, CI green at the head commit, a
//!   blind check for money or rules); `blind`: the blind-check records.
//! - `hold`: the paper a chat presented in its running turn.
//! - `gate`: the one check the places that ask run first (`spend_for`, `spend_for_call`, `spend_and_announce`), and
//!   `note_refusal`, which every guard that refuses a call while a paper is held calls.
//! - `usable`: whether the chat a proposed paper names could ever use it (checked before the card).
//! - `propose`, `tools`: the PPM Assistant's `paper_propose`, `paper_use`, `paper_list` and `paper_revoke`, and every
//!   chat's `paper_use` and `blind_check_submit` on `ppm-sessions`.
pub(crate) mod blind;
pub(crate) mod conditions;
pub(crate) mod gate;
pub(crate) mod hold;
pub(crate) mod propose;
pub(crate) mod store;
pub(crate) mod target;
pub(crate) mod target_shell;
pub(crate) mod tools;
pub(crate) mod usable;

pub(crate) use hold::Holds;

/// Creates the paper book's tables (idempotent).
pub(crate) fn ensure_schema(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(include_str!("schema.sql"))
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod gate_tests;

#[cfg(test)]
#[path = "gate_group_c_tests.rs"]
mod gate_group_c_tests;
