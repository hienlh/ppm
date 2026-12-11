//! The handed-off work checker (TS `src/services/ppm-tasks/child-check/`): every minute it looks at the chats tasks were
//! handed to, and wakes the project's manager chat when one has stalled or finished without a result.
mod classifier;
pub(crate) mod findings;
pub(crate) mod live;
mod normalizer;
mod reader;
mod runner;
