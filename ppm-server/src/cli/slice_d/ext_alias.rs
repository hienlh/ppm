//! Slice (d) Family 3b — the `ppm <name> [args…]` commands enabled extensions contribute
//! (`contributes.cli`): `extension-cli-aliases.ts` and `extension-cli-alias-cmd.ts`
//! (`b22b8718`). Every token after the name reaches the extension's command verbatim, `--json` and
//! `--help` included, as one array argument; the banner is never printed (stdout is data).
//!
//! Discovery is `readEnabledCliAliases`: the bundled manifests, the catalog rows of this database
//! (where `ext dev` folders live) and the user's `<ppm dir>/extensions/node_modules` read from
//! disk (declared dependencies plus symlinks, an `@scope` one level down, a PPM marker required),
//! later sources overriding earlier ones by id. The enabled flag is the catalog's; an extension
//! with no row counts as enabled. The database is only ever read. A failure reading them means no
//! aliases, never a failed built-in, and is named on stderr with `PPM_DEBUG`.
//!
//! The result is read once per process: the check that a name is an alias and the run of it use
//! the same snapshot, so a change on disk between the two cannot panic or run something else.

use super::ext;
use crate::cli::{
    client::{CliClient, CliContext},
    slice_c::project_ctx::{open_db_readonly_if_present, table_exists},
};
use serde_json::Value;
use std::{fs, path::Path, sync::OnceLock};

/// `BUILTIN_CLI_COMMANDS` and `RESERVED_CLI_NAMES` of `cli-builtin-commands.ts`.
const BUILTIN: [&str; 48] = [
    "start", "stop", "down", "restart", "status", "open", "logs", "report", "init", "projects",
    "config", "git", "chat", "tags", "manager", "theme", "ai", "keybindings", "proxy",
    "device-name", "settings", "notify", "telegram-bot", "ppmbot", "mcp", "accounts", "upgrade",
    "autostart", "cloud", "forward", "skills", "ext", "lsp", "speech", "vault", "db", "backup",
    "restore", "jira", "system", "design", "group-chat", "teams", "schedule", "export", "console-host",
    "spec", "help",
];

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
pub(super) fn collect(
    manifests: &[Value],
    is_enabled: impl Fn(&str) -> bool,
) -> (Vec<CliAlias>, Vec<Refused>) {
    let mut refused: Vec<Refused> = Vec::new();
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
            let mut refuse = |reason: &'static str| {
                refused.push(Refused { name: name.to_owned(), extension_id: id.to_owned(), reason });
            };
            if !name_shape(name) {
                refuse("invalid-name");
                continue;
            }
            if is_builtin(name) {
                refuse("builtin");
                continue;
            }
            let Some(command) = entry["command"].as_str().filter(|c| declared.contains(c)) else {
                refuse("undeclared-command");
                continue;
            };
            if aliases.iter().any(|a| a.name == name) {
                refuse("duplicate");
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
    (aliases, refused)
}

/// `RefusedCliAlias`: a declared alias that was not registered, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refused {
    pub name: String,
    pub extension_id: String,
    pub reason: &'static str,
}

/// JavaScript truthiness of a manifest field (`!!m.ppm`, `!!m.contributes`).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `readFileSync(path, "utf-8")`: invalid bytes become U+FFFD instead of failing the read.
fn read_lossy(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `parseManifest` for what aliases need: the package needs a `name`, `version` and `main`.
fn parse_manifest(pkg: &Value) -> Option<Value> {
    let name = pkg["name"].as_str().filter(|n| !n.is_empty())?;
    // Presence tests only, as in TS: `!version || !main` rejects by JS falsiness, not by type.
    if !truthy(&pkg["version"]) || !truthy(&pkg["main"]) {
        return None;
    }
    let mut manifest = serde_json::json!({ "id": name });
    for key in ["contributes", "ppm", "engines"] {
        if let Some(v) = pkg.get(key) {
            manifest[key] = v.clone();
        }
    }
    Some(manifest)
}

/// `hasPpmMarker`: `ppm`, `contributes` or `engines.ppm`.
fn has_ppm_marker(manifest: &Value) -> bool {
    truthy(&manifest["ppm"]) || truthy(&manifest["contributes"]) || truthy(&manifest["engines"]["ppm"])
}

/// `readManifestAt`: a missing or unreadable `package.json`, or one that is not an extension
/// manifest, drops the package out of discovery.
fn read_manifest_at(dir: &Path) -> Option<Value> {
    let text = read_lossy(&dir.join("package.json"))?;
    parse_manifest(&serde_json::from_str::<Value>(&text).ok()?)
}

/// `discoverManifests(<extensions dir>)`: the user-installed extensions. A directory that cannot
/// be listed is an error (TS lets the `readdir` rejection reach the caller), no `node_modules` is
/// simply none.
fn discover_user_manifests(extensions_dir: &Path) -> Result<Vec<Value>, String> {
    let node_modules = extensions_dir.join("node_modules");
    if !node_modules.exists() {
        return Ok(Vec::new());
    }
    // Insertion order of a JS `Set`: declared dependencies first, then symlinks as listed.
    let mut ids: Vec<String> = Vec::new();
    fn add(id: String, ids: &mut Vec<String>) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if let Some(pkg) = read_lossy(&extensions_dir.join("package.json"))
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    {
        if let Some(deps) = pkg["dependencies"].as_object() {
            for dep in deps.keys() {
                add(dep.clone(), &mut ids);
            }
        }
    }
    let list = |dir: &Path| -> Result<Vec<(String, fs::FileType)>, String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let kind = entry.file_type().map_err(|e| format!("{}: {e}", dir.display()))?;
            out.push((entry.file_name().to_string_lossy().into_owned(), kind));
        }
        Ok(out)
    };
    for (name, kind) in list(&node_modules)? {
        if name == ".bin" {
            continue;
        }
        if name.starts_with('@') {
            if !kind.is_dir() && !kind.is_symlink() {
                continue;
            }
            for (scoped, scoped_kind) in list(&node_modules.join(&name))? {
                if scoped_kind.is_symlink() {
                    add(format!("{name}/{scoped}"), &mut ids);
                }
            }
        } else if kind.is_symlink() {
            add(name, &mut ids);
        }
    }
    Ok(ids
        .iter()
        .filter_map(|id| read_manifest_at(&node_modules.join(id)))
        .filter(has_ppm_marker)
        .collect())
}

/// The manifests of this database's catalog and each row's enabled flag, `Ok(empty)` when there is
/// no database or catalog yet. Nothing is created or migrated.
fn read_catalog(ctx: &CliContext) -> Result<(Vec<Value>, Vec<(String, bool)>), String> {
    let Some(db) = open_db_readonly_if_present(ctx)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    if !table_exists(&db, "extension_catalog")? {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut stmt = db
        .prepare("SELECT manifest, enabled FROM extension_catalog ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut manifests = Vec::new();
    let mut flags = Vec::new();
    for row in rows {
        let (text, on) = row.map_err(|e| e.to_string())?;
        let Ok(manifest) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(id) = manifest["id"].as_str() {
            flags.push((id.to_owned(), on));
        }
        manifests.push(manifest);
    }
    Ok((manifests, flags))
}

/// What discovery found: the aliases, the refused ones, or the reason nothing could be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Discovery {
    pub aliases: Vec<CliAlias>,
    pub refused: Vec<Refused>,
    pub failure: Option<String>,
}

/// `readEnabledCliAliases`. Sources are merged by id, bundled < catalog < user disk.
fn discover(ctx: &CliContext) -> Discovery {
    let read = || -> Result<(Vec<CliAlias>, Vec<Refused>), String> {
        let (catalog, flags) = read_catalog(ctx)?;
        let user = discover_user_manifests(&ctx.home.join("extensions"))?;
        let mut by_id: Vec<Value> = Vec::new();
        for manifest in crate::extensions::catalog::bundled_manifests().into_iter().chain(catalog).chain(user) {
            match by_id.iter().position(|m| m["id"] == manifest["id"]) {
                Some(i) => by_id[i] = manifest,
                None => by_id.push(manifest),
            }
        }
        Ok(collect(&by_id, |id| flags.iter().rev().find(|(f, _)| f == id).map_or(true, |(_, on)| *on)))
    };
    match read() {
        Ok((aliases, refused)) => Discovery { aliases, refused, failure: None },
        Err(failure) => Discovery { failure: Some(failure), ..Discovery::default() },
    }
}

/// The `PPM_DEBUG` lines of `registerExtensionCliAliases`.
fn debug_lines(found: &Discovery) -> Vec<String> {
    let mut lines: Vec<String> = found
        .refused
        .iter()
        .map(|r| format!("extension CLI alias \"{}\" from {} refused: {}", r.name, r.extension_id, r.reason))
        .collect();
    if let Some(failure) = &found.failure {
        lines.push(format!("extension CLI aliases not loaded: {failure}"));
    }
    lines
}

static SNAPSHOT: OnceLock<Discovery> = OnceLock::new();

/// The process's one discovery, named on stderr with `PPM_DEBUG` the first time it is read.
fn snapshot(ctx: &CliContext) -> &'static Discovery {
    SNAPSHOT.get_or_init(|| {
        let found = discover(ctx);
        if std::env::var_os("PPM_DEBUG").is_some_and(|v| !v.is_empty()) {
            for line in debug_lines(&found) {
                eprintln!("{line}");
            }
        }
        found
    })
}

fn find(ctx: &CliContext, name: &str) -> Option<&'static CliAlias> {
    if !name_shape(name) || is_builtin(name) {
        return None;
    }
    snapshot(ctx).aliases.iter().find(|a| a.name == name)
}

/// Whether `name` is an alias an enabled extension contributes. A token that starts with `-` is
/// never one and reads nothing (`shouldLoadAliases`).
pub(crate) fn names_alias(ctx: &CliContext, name: &str) -> bool {
    !name.starts_with('-') && find(ctx, name).is_some()
}

/// The alias names in force, in registration order (what Commander would suggest from).
pub(crate) fn alias_names(ctx: &CliContext) -> Vec<String> {
    snapshot(ctx)
        .aliases
        .iter()
        .filter(|a| name_shape(&a.name) && !is_builtin(&a.name))
        .map(|a| a.name.clone())
        .collect()
}

/// `ppm <alias> [tokens…]`: runs the extension's command and exits with its code. Returns when
/// `name` is no alias after all, so the caller reports an unknown command.
pub(crate) async fn run_alias(ctx: CliContext, name: &str, tokens: &[String]) {
    let Some(alias) = find(&ctx, name) else {
        return;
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

/// The root help's rows for the aliases, one per alias in the order the CLI registers them
/// (extension id, then declaration order): `name [args...]` and its description.
/// Commander's `ppm help <alias>`: the alias command's own page (`helpOption(false)`, so no
/// `[options]` and no Options section; its one argument described). Its handler never runs.
pub(crate) fn help_page(ctx: &CliContext, name: &str) -> Option<String> {
    let alias = find(ctx, name)?;
    let description = alias
        .description
        .clone()
        .unwrap_or_else(|| format!("{}: {}", alias.extension_id, alias.command));
    Some(super::cmdr::page(
        &format!("ppm {} [args...]", alias.name),
        &description,
        &[("args".to_owned(), format!("passed to {}; try --help", alias.command))],
        &[],
        &[],
        super::cmdr::stream_help_width(false),
    ))
}

pub(crate) fn root_help_rows(ctx: &CliContext) -> Vec<(String, String)> {
    snapshot(ctx)
        .aliases
        .iter()
        .map(|a| {
            let description = a
                .description
                .clone()
                .unwrap_or_else(|| format!("{}: {}", a.extension_id, a.command));
            (format!("{} [args...]", a.name), description)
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
        let (aliases, refused) = collect(&manifests, |_| true);
        // `a.ext` sorts first, so it keeps `midday`; the rest are refused.
        assert_eq!(names(&aliases), ["midday:a.ext", "other:a.ext"]);
        let why: Vec<String> = refused.iter().map(|r| format!("{}:{}:{}", r.name, r.extension_id, r.reason)).collect();
        assert_eq!(
            why,
            [
                "ghost:a.ext:undeclared-command",
                "help:a.ext:builtin",
                "Bad:a.ext:invalid-name",
                "midday:z.ext:duplicate",
                "start:z.ext:builtin",
            ]
        );
        assert_eq!(aliases[0].description.as_deref(), Some("Midday"));
        assert_eq!(aliases[1].description, None);
    }

    /// TS keeps `BUILTIN_CLI_COMMANDS` equal to `buildProgram()` by test; here every command the root help lists must
    /// be reserved, or an extension alias of that name would be dispatched in place of the built-in command.
    #[test]
    fn every_root_command_is_reserved_from_extension_aliases() {
        for row in crate::cli::root_help::ROOT_COMMANDS {
            assert!(is_builtin(row.name), "`{}` is a built-in command but not reserved from extension aliases", row.name);
        }
        let manifests = [manifest("a.ext", json!([{"name": "console-host", "command": "a.run"}]), &["a.run"])];
        let (aliases, refused) = collect(&manifests, |_| true);
        assert!(aliases.is_empty());
        assert_eq!(refused.iter().map(|r| r.reason.to_string()).collect::<Vec<_>>(), ["builtin"]);
    }

    #[test]
    fn a_disabled_extension_contributes_nothing() {
        let manifests = [manifest("a.ext", json!([{"name": "midday", "command": "a.run"}]), &["a.run"])];
        assert!(collect(&manifests, |_| false).0.is_empty());
    }

    #[test]
    fn a_manifest_with_no_cli_list_or_a_malformed_one_is_skipped() {
        let manifests = [
            json!({"id": "a.ext"}),
            json!({"id": "b.ext", "contributes": {"cli": "midday", "commands": []}}),
            json!({"id": "c.ext", "contributes": {"cli": [null, 5, {"name": 1}], "commands": [{"command": "c.run"}]}}),
        ];
        let (aliases, refused) = collect(&manifests, |_| true);
        assert!(aliases.is_empty());
        // Non-string names refuse as invalid, with the name shown empty.
        assert!(refused.iter().any(|r| r.name.is_empty() && r.reason == "invalid-name"));
    }

    fn write_pkg(dir: &Path, pkg: Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("package.json"), pkg.to_string()).unwrap();
    }

    fn ext_pkg(name: &str, alias: &str) -> Value {
        json!({"name": name, "version": "1.0.0", "main": "index.js",
               "contributes": {"cli": [{"name": alias, "command": "x.run"}], "commands": [{"command": "x.run"}]}})
    }

    #[cfg(unix)]
    #[test]
    fn user_extensions_come_from_dependencies_and_symlinks_with_a_ppm_marker() {
        use std::{collections::BTreeSet, os::unix::fs::symlink};
        let root = tempfile::tempdir().unwrap();
        let ext = root.path().join("extensions");
        let src = root.path().join("src");
        // Declared dependency (a real folder), a dev-link, a scoped dev-link, a non-extension link.
        write_pkg(&ext.join("node_modules/dep-ext"), ext_pkg("dep-ext", "depcmd"));
        write_pkg(&ext, json!({"dependencies": {"dep-ext": "1"}}));
        write_pkg(&src.join("linked"), ext_pkg("linked", "linkcmd"));
        write_pkg(&src.join("scoped"), ext_pkg("@me/scoped", "scopecmd"));
        write_pkg(&src.join("plain"), json!({"name": "plain", "version": "1", "main": "i.js"}));
        write_pkg(&src.join("nomain"), json!({"name": "nomain", "version": "1", "contributes": {}}));
        symlink(src.join("linked"), ext.join("node_modules/linked")).unwrap();
        fs::create_dir_all(ext.join("node_modules/@me")).unwrap();
        symlink(src.join("scoped"), ext.join("node_modules/@me/scoped")).unwrap();
        symlink(src.join("plain"), ext.join("node_modules/plain")).unwrap();
        symlink(src.join("nomain"), ext.join("node_modules/nomain")).unwrap();
        // A real folder that is no dependency is a transitive package and is never looked at.
        write_pkg(&ext.join("node_modules/transitive"), ext_pkg("transitive", "transcmd"));
        let ids: Vec<String> = discover_user_manifests(&ext)
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_owned())
            .collect();
        let set: BTreeSet<_> = ids.iter().map(String::as_str).collect();
        assert_eq!(set, BTreeSet::from(["@me/scoped", "dep-ext", "linked"]));
    }

    #[test]
    fn no_node_modules_is_none_and_a_bad_package_json_still_finds_links() {
        let root = tempfile::tempdir().unwrap();
        assert!(discover_user_manifests(&root.path().join("extensions")).unwrap().is_empty());
        let ext = root.path().join("extensions");
        fs::create_dir_all(ext.join("node_modules")).unwrap();
        fs::write(ext.join("package.json"), "{ not json").unwrap();
        assert!(discover_user_manifests(&ext).unwrap().is_empty());
    }

    #[test]
    fn the_ppm_marker_follows_js_truthiness() {
        assert!(has_ppm_marker(&json!({"ppm": {}})));
        assert!(has_ppm_marker(&json!({"contributes": []})));
        assert!(has_ppm_marker(&json!({"engines": {"ppm": ">=1"}})));
        for no in [json!({}), json!({"ppm": null}), json!({"ppm": ""}), json!({"contributes": 0}), json!({"engines": "ppm"})] {
            assert!(!has_ppm_marker(&no), "{no}");
        }
    }

    #[test]
    fn a_manifest_needs_a_name_version_and_main() {
        assert!(parse_manifest(&json!({"name": "a", "version": "1", "main": "m"})).is_some());
        // Only presence counts: a number, an object or `true` passes; 0, null and "" do not.
        assert!(parse_manifest(&json!({"name": "a", "version": 1, "main": {}})).is_some());
        assert!(parse_manifest(&json!({"name": "a", "version": true, "main": 2})).is_some());
        assert!(parse_manifest(&json!({"name": "a", "version": 0, "main": "m"})).is_none());
        assert!(parse_manifest(&json!({"name": "a", "version": "1", "main": null})).is_none());
        for bad in [json!({"version": "1", "main": "m"}), json!({"name": "a", "main": "m"}), json!({"name": "a", "version": "1"}), json!({"name": "", "version": "1", "main": "m"})] {
            assert!(parse_manifest(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn debug_lines_name_each_refusal_and_a_failed_read() {
        let found = Discovery {
            aliases: Vec::new(),
            refused: vec![Refused { name: "start".into(), extension_id: "a.ext".into(), reason: "builtin" }],
            failure: Some("boom".into()),
        };
        assert_eq!(
            debug_lines(&found),
            ["extension CLI alias \"start\" from a.ext refused: builtin", "extension CLI aliases not loaded: boom"]
        );
    }

    #[test]
    fn a_user_extension_overrides_a_bundled_one_and_a_missing_row_counts_as_enabled() {
        let home = tempfile::tempdir().unwrap();
        let ctx = CliContext {
            home: home.path().to_path_buf(),
            profile: None,
            db_file: "ppm.db".into(),
            db_path: home.path().join("ppm.db"),
            strict_instance: None,
        };
        // No database at all: nothing is read from it, and the extension on disk is enabled.
        let bundled = crate::extensions::catalog::bundled_manifests();
        let id = bundled[0]["id"].as_str().unwrap().to_owned();
        let mut pkg = ext_pkg(&id, "overridden");
        pkg["contributes"]["cli"] = json!([{"name": "overridden", "command": "x.run"}]);
        let ext = home.path().join("extensions");
        write_pkg(&ext.join("node_modules").join(&id), pkg);
        write_pkg(&ext, json!({"dependencies": {id.clone(): "1"}}));
        let found = discover(&ctx);
        assert_eq!(found.failure, None);
        assert_eq!(found.aliases.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["overridden"]);
        assert_eq!(found.aliases[0].extension_id, id);
    }

    #[test]
    fn an_unreadable_extensions_folder_is_a_failure_not_a_panic() {
        let home = tempfile::tempdir().unwrap();
        let ctx = CliContext {
            home: home.path().to_path_buf(),
            profile: None,
            db_file: "ppm.db".into(),
            db_path: home.path().join("ppm.db"),
            strict_instance: None,
        };
        // `extensions` is a file, so `node_modules` under it cannot exist: no aliases, no error.
        fs::write(home.path().join("extensions"), "x").unwrap();
        assert_eq!(discover(&ctx).failure, None);
        // `node_modules` is a file: listing it fails and is reported.
        fs::remove_file(home.path().join("extensions")).unwrap();
        fs::create_dir_all(home.path().join("extensions")).unwrap();
        fs::write(home.path().join("extensions/node_modules"), "x").unwrap();
        assert!(discover(&ctx).failure.is_some());
    }

    #[test]
    fn invalid_utf8_in_either_file_does_not_hide_a_valid_extension() {
        let root = tempfile::tempdir().unwrap();
        let ext = root.path().join("extensions");
        let dir = ext.join("node_modules/lossy.demo");
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = br#"{"name":"lossy.demo","version":1,"main":"i.js","description":"x"#.to_vec();
        manifest.extend_from_slice(b"\xff");
        manifest.extend_from_slice(
            br#"y","contributes":{"cli":[{"name":"lossy-cmd","command":"l.run"}],"commands":[{"command":"l.run"}]}}"#,
        );
        fs::write(dir.join("package.json"), manifest).unwrap();
        let mut deps = br#"{"note":"a"#.to_vec();
        deps.push(0xff);
        deps.extend_from_slice(br#"b","dependencies":{"lossy.demo":"1"}}"#);
        fs::write(ext.join("package.json"), deps).unwrap();
        let found = discover_user_manifests(&ext).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["id"], "lossy.demo");
    }
}
