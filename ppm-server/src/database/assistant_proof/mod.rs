//! What the PPM Assistant must prove before it reads a database without asking (`assistant-sql-safety.ts`,
//! `assistant-sql-reach-*.ts`): first from the text of the query (`safety`), then from what the database's catalog says the
//! query reaches (`reach`). Lives inside `database` because it reads through the SQL lexer and the read-only check, which
//! are private to it.
pub(crate) mod connections;
pub(crate) mod names;
pub(crate) mod reach;
pub(crate) mod safety;
pub(crate) mod table;

pub(crate) use reach::{assistant_sql_reach_safety, CatalogReader};
pub(crate) use safety::{assistant_sql_safety, Safety};
