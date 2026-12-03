//! Slice (d) Family 3b — the `ppm <name> [args…]` commands enabled extensions contribute
//! (`contributes.cli`): `extension-cli-aliases.ts` and `extension-cli-alias-cmd.ts`
//! (`b22b8718`). Every token after the name reaches the extension's command verbatim, `--json` and
//! `--help` included, as one array argument; the banner is never printed (stdout is data).
//!
//! The manifests are read from the extension catalog table, strictly read-only, with the
//! catalog's own enabled flag. A failure reading them means no aliases, never a failed built-in.

use super::{cmdr::help_item, ext};
use crate::cli::{
    client::{CliClient, CliContext},
    slice_c::project_ctx::{open_db_readonly_if_present, table_exists},
};
use serde_json::Value;

/// `BUILTIN_CLI_COMMANDS` and `RESERVED_CLI_NAMES` of `cli-builtin-commands.ts`.
const BUILTIN: [&str; 47] = [
    "start", "stop", "down", "restart", "status", "open", "logs", "report", "init", "projects",
    "config", "git", "chat", "tags", "manager", "theme", "ai", "keybindings", "proxy",
    "device-name", "settings", "notify", "telegram-bot", "ppmbot", "mcp", "accounts", "upgrade",
    "autostart", "cloud", "forward", "skills", "ext", "lsp", "speech", "vault", "db", "backup",
    "restore", "jira", "system", "design", "group-chat", "teams", "schedule", "export", "spec",
    "help",
];

/// The width Commander gives the term column of the root help (the longest term there).
const ROOT_TERM_WIDTH: usize = 21;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CliAlias {
    pub name: String,
    pub description: Option<String>,
    pub command: String,
    pub extension_id: String,
}

/// `CLI_ALIAS_NAME`: `^[a-z][a-z0-9-]{1,30}$`.
pub(super) fn name_shape(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=31).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn is_builtin(name: &str) -> bool {
    BUILTIN.contains(&name)
}

/// `collectCliAliases`: the aliases the given enabled extensions may have. When two extensions
/// claim one name, the extension id that sorts first (by UTF-16 unit, as JS compares) keeps it.
pub(super) fn collect(manifests: &[Value], is_enabled: impl Fn(&str) -> bool) -> Vec<CliAlias> {
    let mut sorted: Vec<&Value> = manifests
        .iter()
        .filter(|m| m["id"].as_str().is_some_and(&is_enabled))
        .collect();
    sorted.sort_by(|a, b| {
        let key = |m: &&Value| m["id"].as_str().unwrap_or_default().encode_utf16().collect::<Vec<u16>>();
        key(a).cmp(&key(b))
    });
    let mut aliases: Vec<CliAlias> = Vec::new();
    for manifest in sorted {
        let id = manifest["id"].as_str().unwrap_or_default();
        let contributes = &manifest["contributes"];
        let entries: &[Value] = contributes["cli"].as_array().map_or(&[], Vec::as_slice);
        let declared: Vec<&str> = contributes["commands"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c["command"].as_str()).collect())
            .unwrap_or_default();
        for entry in entries {
            let name = entry["name"].as_str().unwrap_or_default();
            if !name_shape(name) || is_builtin(name) {
                continue;
            }
            let Some(command) = entry["command"].as_str().filter(|c| declared.contains(c)) else {
                continue;
            };
            if aliases.iter().any(|a| a.name == name) {
                continue;
            }
            aliases.push(CliAlias {
                name: name.to_owned(),
                description: entry["description"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .map(str::to_owned),
                command: command.to_owned(),
                extension_id: id.to_owned(),
            });
        }
    }
    aliases
}

/// `readEnabledCliAliases`, from the catalog table of this database. Nothing is created or
/// migrated; any failure is "no aliases".
fn read_enabled(ctx: &CliContext) -> Vec<CliAlias> {
    let read = || -> Result<Vec<CliAlias>, String> {
        let Some(db) = open_db_readonly_if_present(ctx)? else {
            return Ok(Vec::new());
        };
        if !table_exists(&db, "extension_catalog")? {
            return Ok(Vec::new());
        }
        let mut stmt = db
            .prepare("SELECT manifest, enabled FROM extension_catalog ORDER BY rowid")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut manifests: Vec<Value> = Vec::new();
        let mut enabled: Vec<String> = Vec::new();
        for row in rows {
            let (text, on) = row.map_err(|e| e.to_string())?;
            let Ok(manifest) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if on {
                if let Some(id) = manifest["id"].as_str() {
                    enabled.push(id.to_owned());
                }
            }
            manifests.push(manifest);
        }
        Ok(collect(&manifests, |id| enabled.iter().any(|e| e == id)))
    };
    read().unwrap_or_default()
}

fn find(ctx: &CliContext, name: &str) -> Option<CliAlias> {
    if !name_shape(name) || is_builtin(name) {
        return None;
    }
    read_enabled(ctx).into_iter().find(|a| a.name == name)
}

/// Whether `name` is an alias an enabled extension contributes.
pub(crate) fn names_alias(ctx: &CliContext, name: &str) -> bool {
    find(ctx, name).is_some()
}

/// `ppm <alias> [tokens…]`: runs the extension's command and exits with its code.
pub(crate) async fn run_alias(ctx: CliContext, name: &str, tokens: &[String]) -> ! {
    let Some(alias) = find(&ctx, name) else {
        unreachable!("checked by names_alias");
    };
    let mut client = CliClient::new(ctx);
    let argv: Vec<Value> = tokens.iter().map(|t| Value::String(t.clone())).collect();
    let code = ext::run_extension_command(
        &mut client,
        &alias.command,
        vec![Value::Array(argv)],
        false,
        ext::EXECUTE_DEFAULT_TIMEOUT_MS,
    )
    .await;
    std::process::exit(code);
}

/// The root help's lines for the aliases, one per alias in the order the CLI registers them
/// (extension id, then declaration order), each `name [args...]` and its description.
pub(crate) fn root_help_lines(ctx: &CliContext) -> String {
    read_enabled(ctx)
        .iter()
        .map(|a| {
            let description = a
                .description
                .clone()
                .unwrap_or_else(|| format!("{}: {}", a.extension_id, a.command));
            format!("{}\n", help_item(&format!("{} [args...]", a.name), ROOT_TERM_WIDTH, &description))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(id: &str, cli: Value, commands: &[&str]) -> Value {
        json!({
            "id": id,
            "contributes": {
                "cli": cli,
                "commands": commands.iter().map(|c| json!({"command": c})).collect::<Vec<_>>(),
            }
        })
    }

    fn names(aliases: &[CliAlias]) -> Vec<String> {
        aliases.iter().map(|a| format!("{}:{}", a.name, a.extension_id)).collect()
    }

    #[test]
    fn names_follow_the_alias_shape() {
        for ok in ["ab", "midday", "a-b-9", &"a".repeat(31)] {
            assert!(name_shape(ok), "{ok}");
        }
        for bad in ["a", "", "Midday", "1ab", "-ab", "a_b", "a b", &"a".repeat(32), "ab\n"] {
            assert!(!name_shape(bad), "{bad:?}");
        }
    }

    #[test]
    fn built_in_names_undeclared_commands_and_duplicates_are_refused() {
        let manifests = [
            manifest(
                "z.ext",
                json!([{"name": "midday", "command": "z.run"}, {"name": "start", "command": "z.run"}]),
                &["z.run"],
            ),
            manifest(
                "a.ext",
                json!([
                    {"name": "midday", "command": "a.run", "description": "Midday"},
                    {"name": "ghost", "command": "a.nope"},
                    {"name": "help", "command": "a.run"},
                    {"name": "Bad", "command": "a.run"},
                    {"name": "other", "command": "a.run", "description": ""},
                ]),
                &["a.run"],
            ),
        ];
        let aliases = collect(&manifests, |_| true);
        // `a.ext` sorts first, so it keeps `midday`; the rest are refused.
        assert_eq!(names(&aliases), ["midday:a.ext", "other:a.ext"]);
        assert_eq!(aliases[0].description.as_deref(), Some("Midday"));
        assert_eq!(aliases[1].description, None);
    }

    #[test]
    fn a_disabled_extension_contributes_nothing() {
        let manifests = [manifest("a.ext", json!([{"name": "midday", "command": "a.run"}]), &["a.run"])];
        assert!(collect(&manifests, |_| false).is_empty());
    }

    #[test]
    fn a_manifest_with_no_cli_list_or_a_malformed_one_is_skipped() {
        let manifests = [
            json!({"id": "a.ext"}),
            json!({"id": "b.ext", "contributes": {"cli": "midday", "commands": []}}),
            json!({"id": "c.ext", "contributes": {"cli": [null, 5, {"name": 1}], "commands": [{"command": "c.run"}]}}),
        ];
        assert!(collect(&manifests, |_| true).is_empty());
    }

    #[test]
    fn the_root_help_lists_an_alias_in_the_root_column() {
        let line = help_item("midday [args...]", ROOT_TERM_WIDTH, "Midday");
        assert_eq!(line, "  midday [args...]       Midday");
    }
}
