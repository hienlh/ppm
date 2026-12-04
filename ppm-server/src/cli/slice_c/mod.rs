//! `ppm` CLI slice (c): the project/workflow command groups (`tags`, `manager`, `design`, `spec`,
//! then `schedule`, `git`, `chat`, `db`). Each family declares its tree with the Commander
//! emulation in `slice_d::cmdr`, so usage errors, help pages and "Did you mean" hints come from
//! one place and match `commander@14`.

mod chat;
mod chat_list;
mod chat_live;
mod chat_mode;
mod chat_review;
mod console_host;
mod db;
mod design;
mod git;
mod git_ops;
mod manager;
pub(crate) mod project_ctx;
pub(crate) mod schedule;
mod schedule_template;
mod schedule_write;
mod spec;
mod tags;

use super::{
    client::CliContext,
    slice_d::cmdr::{self, Cmd},
};
use crate::ops::upgrade::VERSION;

pub(super) const COMMANDS: &[&str] = &["tags", "manager", "design", "schedule", "git", "chat", "spec", "db", "console-host"];

pub(super) const HELP_LINES: &str = "\
\x20 tags ...               Manage a project's chat tags\n\
\x20 manager ...            Each project's manager chat: the chat PPM Assistant messages without asking\n\
\x20 design ...             A project's designs: list, create, rename, delete, history, restore, export\n\
\x20 schedule ...           Scheduled Claude agents (cron) and script schedules\n\
\x20 git ...                Git operations for a project, through the running PPM\n\
\x20 chat ...               Manage AI chat sessions\n\
\x20 spec ...               Spec mode: requirements → design → tasks, approved step by step\n\
\x20 db ...                 Manage database connections and execute queries\n\
\x20 console-host ...       Remote Desktop service (sign-in, lock and UAC screens): status and emergency off\n";

fn family(cmd: &str) -> Cmd {
    match cmd {
        "tags" => tags::family(),
        "manager" => manager::family(),
        "design" => design::family(),
        "schedule" => schedule::family(),
        "git" => git::family(),
        "chat" => chat::family(),
        "spec" => spec::family(),
        "db" => db::family(),
        "console-host" => console_host::family(),
        other => unreachable!("not a slice (c) command: {other}"),
    }
}

pub(super) async fn dispatch(cmd: &str, ctx: CliContext, args: &[String]) {
    let root = Cmd::program("ppm", "Personal Project Manager — mobile-first web IDE", VERSION)
        .sub(family(cmd));
    let mut argv = vec![cmd.to_owned()];
    argv.extend(args.iter().cloned());
    let matched = cmdr::parse(&root, &argv).unwrap_or_else(|exit| exit.emit());
    // The root `preAction` hook: one banner line, unless the command's stdout is JSON.
    if !matched.flag("--json") {
        super::slice_d::print_banner();
    }
    match cmd {
        "tags" => tags::run(ctx, &matched).await,
        "manager" => manager::run(ctx, &matched).await,
        "design" => design::run(ctx, &matched).await,
        "schedule" => schedule::run(ctx, &matched).await,
        "git" => git::run(ctx, &matched).await,
        "chat" => chat::run(ctx, &matched).await,
        "spec" => spec::run(ctx, &matched).await,
        "db" => db::run(ctx, &matched).await,
        "console-host" => console_host::run(ctx, &matched).await,
        other => unreachable!("not a slice (c) command: {other}"),
    }
}
