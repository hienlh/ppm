//! Signed papers (ppm/482): the user signs, in advance, one exact action a later turn may run without a card, the way
//! a director signs a paper that is shown when the work is done.
//!
//! - `store`: the paper book (who signed what, when, through which channel; every use).
//! - `target`: what a call is, the calls a paper may stand for, and the on-the-spot list no paper ever opens.
//! - `hold`: the paper a chat presented in its running turn.
//! - `gate`: the one check the places that ask run first (`spend_for`).
//! - `tools`: the PPM Assistant's `paper_propose`, `paper_use`, `paper_list` and `paper_revoke`.
pub(crate) mod gate;
pub(crate) mod hold;
pub(crate) mod store;
pub(crate) mod target;
pub(crate) mod tools;

pub(crate) use hold::Holds;

/// Creates the paper book's tables (idempotent).
pub(crate) fn ensure_schema(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(include_str!("schema.sql"))
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod gate_tests;
