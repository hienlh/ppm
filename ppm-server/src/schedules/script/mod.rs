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

/// How long saving a script's `ctx.state` keeps trying while the database is busy.
pub const STATE_SAVE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);
