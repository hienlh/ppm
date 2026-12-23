//! The handed-off work checker (TS `src/services/ppm-tasks/child-check/`): every minute it looks at the chats tasks were
//! handed to, and wakes the project's manager chat when one has stalled or finished without a result, or when a chat it
//! handed work to failed a turn, waits long for memory, or left a wake unanswered.
pub(crate) mod chat_alerts;
pub(crate) mod chat_target;
mod classifier;
pub(crate) mod findings;
pub(crate) mod live;
mod normalizer;
pub(crate) use normalizer::strip_ansi;
mod reader;
mod runner;
mod teller;
pub(crate) mod wake_debts;
