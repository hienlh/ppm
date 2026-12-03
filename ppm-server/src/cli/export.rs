//! `ppm export skill` (`b22b8718:src/cli/commands/export-cmd.ts`,
//! `src/services/skill-export/{resolve-target-dir,backup-existing,copy-bundled-skill,generate-db-schema}.ts`).
//!
//! Exports the bundled PPM skill package (preview to stdout, or install into
//! `~/.claude/skills/ppm`, `~/.agents/skills/ppm`, `~/.gemini/config/skills/ppm`, project-local,
//! or `--output <dir>`) along with a read-only snapshot of the local SQLite schema.

use super::{client::CliContext, print_banner};
use crate::storage;
use chrono::{DateTime, Utc};
use rusqlite::types::ValueRef;
use std::{
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

const SKILL_MD: &str = include_str!("../../assets/skills/ppm/SKILL.md");
const CLI_REFERENCE_MD: &str = include_str!("../../assets/skills/ppm/references/cli-reference.md");
const COMMON_TASKS_MD: &str = include_str!("../../assets/skills/ppm/references/common-tasks.md");
const HTTP_API_MD: &str = include_str!("../../assets/skills/ppm/references/http-api.md");

pub(crate) const BUNDLED_SKILL_FILES: [(&str, &str); 4] = [
    ("SKILL.md", SKILL_MD),
    ("references/cli-reference.md", CLI_REFERENCE_MD),
    ("references/common-tasks.md", COMMON_TASKS_MD),
    ("references/http-api.md", HTTP_API_MD),
];

fn is_help_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn print_export_help() {
    println!(
        "Usage: ppm export [options] [command]\n\n\
         Export PPM metadata for external tools (AI agents, editors)\n\n\
         Options:\n\
         \x20 -h, --help      display help for command\n\n\
         Commands:\n\
         \x20 skill [options] Export skill for controlling PPM from AI agents (Claude Code, Codex, Antigravity)\n\
         \x20 help [command]  display help for command"
    );
}

fn print_export_skill_help() {
    println!(
        "Usage: ppm export skill [options]\n\n\
         Export skill for controlling PPM from AI agents (Claude Code, Codex, Antigravity)\n\n\
         Options:\n\
         \x20 --install       Install to target dir (default scope=user -> ~/.claude/skills/ppm/, ~/.agents/skills/ppm/ or ~/.gemini/config/skills/ppm/)\n\
         \x20 --scope <scope> Install scope: user | project (default: \"user\")\n\
         \x20 --output <dir>  Custom output directory (overrides --scope)\n\
         \x20 --format <fmt>  Output format: claude-code | codex | antigravity (default: \"claude-code\")\n\
         \x20 -h, --help      display help for command"
    );
}

/// Resolves the user's home directory matching Node `os.homedir()` so scratch `HOME`
/// (`USERPROFILE` on Windows) isolates tests cleanly without touching the host user's profile.
pub(crate) fn user_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
        if let (Some(drive), Some(path)) = (
            env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return PathBuf::from(combined);
        }
        if let Some(p) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(p) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Lexically resolves `path` against `base` (matching Node `path.resolve`).
pub(crate) fn resolve_path(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Matches `b22b8718:src/services/skill-export/resolve-target-dir.ts`.
pub(crate) fn resolve_target_dir(
    scope: &str,
    output: Option<&str>,
    format: &str,
    cwd: &Path,
    home: &Path,
) -> PathBuf {
    if let Some(out) = output.filter(|s| !s.is_empty()) {
        return resolve_path(cwd, Path::new(out));
    }
    match format {
        "codex" => {
            if scope == "project" {
                resolve_path(cwd, Path::new(".agents/skills/ppm"))
            } else {
                resolve_path(home, Path::new(".agents/skills/ppm"))
            }
        }
        "antigravity" => {
            if scope == "project" {
                resolve_path(cwd, Path::new(".agents/skills/ppm"))
            } else {
                resolve_path(home, Path::new(".gemini/config/skills/ppm"))
            }
        }
        _ => {
            if scope == "project" {
                resolve_path(cwd, Path::new(".claude/skills/ppm"))
            } else {
                resolve_path(home, Path::new(".claude/skills/ppm"))
            }
        }
    }
}

/// Compact UTC timestamp `YYYYMMDDHHmm` matching `backup-existing.ts:makeTimestamp`.
pub(crate) fn make_timestamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y%m%d%H%M").to_string()
}

/// Renames existing `.md` files (skipping names containing `.bak-`) to `<file>.bak-<ts>`.
pub(crate) fn backup_existing(target_dir: &Path, ts: &str) -> io::Result<Vec<PathBuf>> {
    if !target_dir.exists() {
        return Ok(Vec::new());
    }
    let mut collected = Vec::new();
    walk_and_backup(target_dir, ts, &mut collected)?;
    Ok(collected)
}

fn walk_and_backup(dir: &Path, ts: &str, collected: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        if name.contains(".bak-") {
            continue;
        }
        let abs = entry.path();
        let meta = fs::metadata(&abs)?;
        if meta.is_dir() {
            walk_and_backup(&abs, ts, collected)?;
        } else if meta.is_file() && name.ends_with(".md") {
            let mut dest_os = abs.as_os_str().to_os_string();
            dest_os.push(format!(".bak-{ts}"));
            let dest = PathBuf::from(dest_os);
            fs::rename(&abs, &dest)?;
            collected.push(dest);
        }
    }
    Ok(())
}

/// Writes the 4 embedded bundled skill files into `target_dir`.
pub(crate) fn copy_bundled_skill(target_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut written = Vec::with_capacity(BUNDLED_SKILL_FILES.len());
    for (rel, content) in BUNDLED_SKILL_FILES {
        let dest = target_dir.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
        written.push(dest);
    }
    Ok(written)
}

fn sqlite_default_to_string(val: ValueRef<'_>) -> Option<String> {
    match val {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// Renders a read-only markdown snapshot of the local PPM SQLite schema
/// (`b22b8718:src/services/skill-export/generate-db-schema.ts`).
/// Strictly uses `storage::open_db_file_readonly` — never creates or mutates SQLite.
pub(crate) fn generate_db_schema_markdown(home: &Path, db_file: &str) -> String {
    let path = home.join(db_file);
    let path_str = path.to_string_lossy();
    let header =
        "# PPM Database Schema\n\n_Auto-generated at install time from your local config DB._\n";

    if !path.exists() {
        return format!(
            "{header}\n_Database not found at `{path_str}`. Run `ppm init` to create it._\n"
        );
    }

    let db = match storage::open_db_file_readonly(home, db_file) {
        Ok(Some(conn)) => conn,
        Ok(None) => {
            return format!(
                "{header}\n_Database not found at `{path_str}`. Run `ppm init` to create it._\n"
            );
        }
        Err(e) => {
            return format!("{header}\n_Failed to read database at `{path_str}`: {e}_\n");
        }
    };

    let tables: Vec<String> = match (|| -> rusqlite::Result<Vec<String>> {
        let mut stmt = db.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect()
    })() {
        Ok(t) => t,
        Err(e) => {
            return format!("{header}\n_Failed to read database at `{path_str}`: {e}_\n");
        }
    };

    if tables.is_empty() {
        return format!("{header}\n_No tables found in `{path_str}`._\n");
    }

    let mut parts: Vec<String> = vec![header.to_owned(), String::new()];
    parts.push(format!("Source: `{path_str}`"));
    parts.push(String::new());

    for table in tables {
        parts.push(format!("## {table}"));
        parts.push(String::new());
        let escaped = table.replace('"', "\"\"");
        let sql = format!("PRAGMA table_info(\"{escaped}\")");
        let cols: Vec<(String, String, i64, Option<String>, i64)> =
            match (|| -> rusqlite::Result<_> {
                let mut stmt = db.prepare(&sql)?;
                let rows = stmt.query_map([], |r| {
                    let name: String = r.get(1)?;
                    let col_type: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                    let notnull: i64 = r.get(3)?;
                    let dflt = sqlite_default_to_string(r.get_ref(4)?);
                    let pk: i64 = r.get(5)?;
                    Ok((name, col_type, notnull, dflt, pk))
                })?;
                rows.collect()
            })() {
                Ok(c) => c,
                Err(e) => {
                    return format!("{header}\n_Failed to read database at `{path_str}`: {e}_\n");
                }
            };

        parts.push("| Column | Type | Nullable | PK | Default |".to_owned());
        parts.push("|---|---|---|---|---|".to_owned());
        for (name, col_type, notnull, dflt, pk) in cols {
            let nullable = if notnull == 0 { "yes" } else { "no" };
            let pk_str = if pk > 0 { "yes" } else { "" };
            let def_str = dflt.map(|v| format!("`{v}`")).unwrap_or_default();
            let type_display = if col_type.is_empty() { "—" } else { &col_type };
            parts.push(format!(
                "| `{name}` | `{type_display}` | {nullable} | {pk_str} | {def_str} |"
            ));
        }
        parts.push(String::new());
    }

    format!("{}\n", parts.join("\n"))
}

pub(super) fn cmd_export(ctx: &CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_export_help();
        std::process::exit(1);
    };
    match sub {
        "-h" | "--help" | "help" => {
            if args.get(1).map(String::as_str) == Some("skill") {
                print_export_skill_help();
            } else {
                print_export_help();
            }
        }
        "skill" => cmd_export_skill(ctx, &args[1..]),
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

fn cmd_export_skill(ctx: &CliContext, args: &[String]) {
    if is_help_flag(args) {
        print_export_skill_help();
        return;
    }

    let mut install = false;
    let mut scope = String::from("user");
    let mut output: Option<String> = None;
    let mut format = String::from("claude-code");

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--install" => install = true,
            "--scope" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("error: option '--scope <scope>' argument missing");
                    std::process::exit(1);
                };
                scope = v.clone();
                i += 1;
            }
            "--output" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("error: option '--output <dir>' argument missing");
                    std::process::exit(1);
                };
                output = Some(v.clone());
                i += 1;
            }
            "--format" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("error: option '--format <fmt>' argument missing");
                    std::process::exit(1);
                };
                format = v.clone();
                i += 1;
            }
            other if other.starts_with("--scope=") => {
                scope = other["--scope=".len()..].to_owned();
            }
            other if other.starts_with("--output=") => {
                output = Some(other["--output=".len()..].to_owned());
            }
            other if other.starts_with("--format=") => {
                format = other["--format=".len()..].to_owned();
            }
            other if other.starts_with('-') => {
                eprintln!("error: unknown option '{other}'");
                std::process::exit(1);
            }
            other => {
                eprintln!("error: too many arguments for 'skill'. Expected 0 arguments but got '{other}'.");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    // `export skill` has no `--json` and is not marked machine-facing in TS `preAction`.
    print_banner();

    if format != "claude-code" && format != "codex" && format != "antigravity" {
        eprintln!(
            "Unsupported format: {format}. Supported formats: 'claude-code', 'codex', 'antigravity'."
        );
        std::process::exit(1);
    }
    if !scope.is_empty() && scope != "user" && scope != "project" {
        eprintln!("Invalid scope: {scope}. Use 'user' or 'project'.");
        std::process::exit(1);
    }

    let output_non_empty = output.as_deref().filter(|s| !s.is_empty());
    if !install && output_non_empty.is_none() {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(SKILL_MD.as_bytes());
        let _ = stdout.flush();
        return;
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = user_home_dir();
    let target = resolve_target_dir(&scope, output_non_empty, &format, &cwd, &home);

    let result: io::Result<Vec<PathBuf>> = (|| {
        let ts = make_timestamp(Utc::now());
        let backed_up = backup_existing(&target, &ts)?;
        fs::create_dir_all(&target)?;
        copy_bundled_skill(&target)?;

        let refs_dir = target.join("references");
        fs::create_dir_all(&refs_dir)?;
        let schema_md = generate_db_schema_markdown(&ctx.home, &ctx.db_file);
        fs::write(refs_dir.join("db-schema.md"), schema_md)?;
        Ok(backed_up)
    })();

    match result {
        Ok(backed_up) => {
            println!("✓ Installed PPM skill → {}", target.display());
            if !backed_up.is_empty() {
                println!(
                    "  Backed up {} existing file(s) with .bak-<timestamp> suffix.",
                    backed_up.len()
                );
                println!("  Safe to delete those backups if not needed.");
            }
            if !target.join("SKILL.md").exists() {
                eprintln!("Post-install verification failed: SKILL.md missing in target.");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Install failed: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn resolve_target_dir_matches_precedence_and_formats() {
        let cwd = Path::new("/work/proj");
        let home = Path::new("/users/alice");

        assert_eq!(
            resolve_target_dir("user", None, "claude-code", cwd, home),
            PathBuf::from("/users/alice/.claude/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("project", None, "claude-code", cwd, home),
            PathBuf::from("/work/proj/.claude/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("user", None, "codex", cwd, home),
            PathBuf::from("/users/alice/.agents/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("project", None, "codex", cwd, home),
            PathBuf::from("/work/proj/.agents/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("user", None, "antigravity", cwd, home),
            PathBuf::from("/users/alice/.gemini/config/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("project", None, "antigravity", cwd, home),
            PathBuf::from("/work/proj/.agents/skills/ppm")
        );
        assert_eq!(
            resolve_target_dir("user", Some("custom/out"), "codex", cwd, home),
            PathBuf::from("/work/proj/custom/out")
        );
        assert_eq!(
            resolve_target_dir("project", Some("/abs/out"), "claude-code", cwd, home),
            PathBuf::from("/abs/out")
        );
    }

    #[test]
    fn backup_existing_renames_md_and_skips_bak_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("ppm");
        fs::create_dir_all(target.join("references")).unwrap();
        fs::write(target.join("SKILL.md"), "old skill").unwrap();
        fs::write(target.join("references/http-api.md"), "old api").unwrap();
        fs::write(target.join("SKILL.md.bak-202601010000"), "prior backup").unwrap();
        fs::write(target.join("notes.txt"), "keep non-md").unwrap();

        let ts = make_timestamp(Utc.with_ymd_and_hms(2026, 12, 3, 12, 34, 56).unwrap());
        assert_eq!(ts, "202612031234");
        let backed = backup_existing(&target, &ts).unwrap();
        assert_eq!(backed.len(), 2);
        assert!(!target.join("SKILL.md").exists());
        assert_eq!(
            fs::read_to_string(target.join("SKILL.md.bak-202612031234")).unwrap(),
            "old skill"
        );
        assert_eq!(
            fs::read_to_string(target.join("references/http-api.md.bak-202612031234")).unwrap(),
            "old api"
        );
        assert!(target.join("SKILL.md.bak-202601010000").exists());
        assert!(!target
            .join("SKILL.md.bak-202601010000.bak-202612031234")
            .exists());
        assert!(target.join("notes.txt").exists());
    }

    #[test]
    fn generate_db_schema_is_strictly_readonly_and_handles_missing_and_populated_db() {
        let dir = tempfile::tempdir().unwrap();
        // Missing DB: never creates the file
        let missing = generate_db_schema_markdown(dir.path(), "ppm-rs.db");
        assert!(missing.contains("Database not found at"));
        assert!(!dir.path().join("ppm-rs.db").exists());

        // Populated DB: lists tables and columns
        let conn = storage::open_db_file(dir.path(), "ppm-rs.db", None).unwrap();
        conn.execute(
            "CREATE TABLE z_custom (id INTEGER PRIMARY KEY, label TEXT NOT NULL DEFAULT 'hi')",
            [],
        )
        .unwrap();
        drop(conn);
        let schema = generate_db_schema_markdown(dir.path(), "ppm-rs.db");
        assert!(schema.contains("## z_custom"));
        assert!(schema.contains("| `id` | `INTEGER` | yes | yes |  |"));
        assert!(schema.contains("| `label` | `TEXT` | no |  | `'hi'` |"));
    }

    #[test]
    fn copy_bundled_skill_writes_all_four_embedded_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out");
        let written = copy_bundled_skill(&target).unwrap();
        assert_eq!(written.len(), 4);
        assert!(target.join("SKILL.md").is_file());
        assert!(target.join("references/cli-reference.md").is_file());
        assert!(target.join("references/common-tasks.md").is_file());
        assert!(target.join("references/http-api.md").is_file());
    }
}
