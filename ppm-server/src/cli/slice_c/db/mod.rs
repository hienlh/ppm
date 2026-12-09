//! `ppm db` (`76b70b9d1:src/cli/commands/db-cmd*.ts`): saved database connections and the SQL run
//! against them.
//!
//! Two halves, as in the reference. The connection commands (`add`, `edit`, `remove`, `test`,
//! `duplicate`, `import`, `driver *`) go through `/api/db` on the running PPM that holds the
//! database — or the same routes in this process, after the direct-write notice, when none does
//! (`conn.rs`, `drivers.rs`). The data commands (`list`, `tables`, `schema`, `data`, `query`, `run`)
//! read the saved connections and open the databases themselves, as the reference's services do,
//! and write their own audit rows (`data.rs`, `crate::database::cli_access`).

mod conn;
mod data;
mod drivers;
mod history;

use crate::cli::{
    client::{CliClient, CliContext},
    slice_d::cmdr::{Cmd, Matches},
};

pub(super) fn family() -> Cmd {
    let schema_flag = (
        "-s, --schema <schema>",
        "Schema (PostgreSQL, default public) or database (MySQL, default from the connection)",
    );
    Cmd::new("db", "Manage database connections and execute queries")
        .sub(Cmd::new("list", "List all saved database connections").opt("--json", "Output as JSON"))
        .sub(
            Cmd::new("add", "Add a database connection (read-only; make it writable in PPM)")
                .required_opt("-n, --name <name>", "Connection name (unique)")
                .required_opt("-t, --type <type>", "Database type: postgres | mysql | mariadb | sqlite")
                .opt("-c, --connection-string <url>", "Connection string (postgres://…, mysql://…, mariadb://…)")
                .opt("-f, --file <path>", "SQLite file path")
                .opt("-g, --group <group>", "Folder it is listed in")
                .opt("--color <color>", "Colour (hex, e.g. #3b82f6)")
                .opt(
                    "--password-mode <mode>",
                    "save (default) | ask (PPM asks for it each time) | ask-user (asks for login and password)",
                )
                .opt("--ai <on|off>", "Available to the AI chat (default on)"),
        )
        .sub(
            Cmd::new("edit <name>", "Change a saved connection (by name or ID); give only what changes")
                .opt("--name <name>", "New name")
                .opt(
                    "-c, --connection-string <url>",
                    "New connection string (a new server or login drops the saved password)",
                )
                .opt("-f, --file <path>", "New SQLite file")
                .opt("-g, --group <group>", "Folder it is listed in (\"\" for none)")
                .opt("--color <color>", "Colour (hex; \"none\" clears it)")
                .opt("--password-mode <mode>", "save | ask | ask-user")
                .opt("--ai <on|off>", "Available to the AI chat"),
        )
        .sub(Cmd::new("remove <name>", "Remove a saved connection (by name or ID)"))
        .sub(Cmd::new("test <name>", "Test a saved connection from the PPM host (by name or ID)"))
        .sub(Cmd::new("duplicate <name>", "Copy a saved connection, password included (by name or ID)"))
        .sub(Cmd::new(
            "import <file>",
            "Import connections from an export file (each keeps the file's read-only and AI settings)",
        ))
        .sub(Cmd::new("tables <name>", "List tables in a database connection").opt("--json", "Output as JSON"))
        .sub(
            Cmd::new("schema <name> <table>", "Show table schema (columns, types, constraints)")
                .opt(schema_flag.0, schema_flag.1)
                .opt("--json", "Output as JSON"),
        )
        .sub(
            Cmd::new("data <name> <table>", "View table data (paginated)")
                .opt_default("-p, --page <page>", "Page number", "\"1\"")
                .opt_default("-l, --limit <limit>", "Rows per page", "\"50\"")
                .opt("--order <column>", "Order by column")
                .opt("--desc", "Descending order")
                .opt(schema_flag.0, schema_flag.1)
                .opt("--json", "Output as JSON"),
        )
        .sub(Cmd::new("query <name> <sql>", "Execute a SQL query against a saved connection").opt("--json", "Output as JSON"))
        .sub(drivers::family())
        .sub(Cmd::new("run <name> <file>", "Execute a SQL file against a saved connection"))
        .sub(
            Cmd::new("history <name>", "Show the statements PPM recorded for a saved connection, newest first, secrets masked")
                .opt_default("-n, --limit <n>", "How many (at most 500)", "\"20\"")
                .opt("--search <text>", "Only statements that contain this text")
                .opt("--json", "Output as JSON"),
        )
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let mut client = CliClient::new(ctx);
    let client = &mut client;
    match m.path.get(1).map(String::as_str) {
        Some("list") => data::list(client, m).await,
        Some("add") => conn::add(client, m).await,
        Some("edit") => conn::edit(client, m).await,
        Some("remove") => conn::remove(client, m).await,
        Some("test") => conn::test(client, m).await,
        Some("duplicate") => conn::duplicate(client, m).await,
        Some("import") => conn::import(client, m).await,
        Some("tables") => data::tables(client, m).await,
        Some("schema") => data::schema(client, m).await,
        Some("data") => data::data(client, m).await,
        Some("query") => data::query(client, m).await,
        Some("driver") => drivers::run(client, m).await,
        Some("run") => data::run_file(client, m).await,
        Some("history") => history::history(client, m),
        other => unreachable!("cmdr matched a db path no handler owns: {other:?}"),
    }
}
