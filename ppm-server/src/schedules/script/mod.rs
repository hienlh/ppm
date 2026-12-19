//! Script schedules: the child process a schedule's script runs in and what surrounds it.
pub mod always_on;
pub mod chat;
pub mod ctx;
pub mod files;
pub mod guard;
pub mod launch;
pub mod log;
pub mod process;
pub mod state;
pub mod tick;

/// How long keeping a script's `ctx.state` after its tick keeps trying while the database is busy.
pub const STATE_SAVE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);
/// The same for a `ctx.state.save()` the script makes while it runs: less than the 30 s the script itself waits for the
/// answer (`harness.js`), so a save it gave up on cannot land after the state its tick keeps at the end.
pub const CTX_SAVE_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
