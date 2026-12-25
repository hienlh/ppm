//! What PPM prints when it refuses to start because PPM 0.27's database (`ppm.db`) and this build's (`ppm-rs.db`) are
//! both in the data folder (ppm/462): what happened, which one has the most recent changes, and the commands that move
//! the other aside. The user decides which data to keep; nothing here moves a file.
//!
//! The commands are for the shell of the machine that prints them, and stop at the first step that fails: one `&&`
//! chain in sh, one script block run with `$ErrorActionPreference = 'Stop'` in PowerShell. Every check that the names
//! the files move to are free comes before the first move, so a block copied again from an older log line moves
//! nothing rather than overwriting what an earlier one set aside; a database's `-wal`/`-shm` move only once the
//! database itself has.

use super::adopt::Conflict;
use std::{fs, path::Path};

/// What the refusal is about, read by `adopt::both_present`.
pub(crate) struct Facts<'a> {
    pub home: &'a Path,
    pub rust_db: &'a str,
    pub ts_db: &'a str,
    pub conflict: &'a Conflict,
    /// When this build imported 0.27's database (the adoption record's `at_ms`).
    pub imported_at_ms: Option<i64>,
    /// The name 0.27's database was renamed to at that import.
    pub backup: Option<&'a str>,
    /// The vault folder in use (`vault-files`, `vault-files.<profile>`), and the name 0.27's took at that import.
    pub vault_dir: &'a str,
    pub vault_backup: Option<&'a str>,
}

/// One step of the fix, written out for a shell by [`sh`] or [`powershell`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Go to the data folder.
    Cd,
    /// Stop unless neither this database name nor its `-wal`/`-shm` exists.
    DbNameFree(String),
    /// Stop unless nothing has this name.
    NameFree(String),
    /// Rename a database, then its `-wal` and `-shm` when they exist.
    MoveDb { from: String, to: String },
    /// Rename one file or folder.
    Rename { from: String, to: String },
    Start,
}

/// The refusal, for PowerShell when `windows`, else for sh.
pub(crate) fn render(f: &Facts, windows: bool) -> String {
    let (rust_db, ts_db) = (f.rust_db, f.ts_db);
    let date = chrono::Local::now().format("%Y%m%d").to_string();
    let on = f
        .imported_at_ms
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t| format!(" on {}", t.with_timezone(&chrono::Local).format("%Y-%m-%d")))
        .unwrap_or_default();
    let mut out = vec![format!(
        "both {ts_db} (PPM 0.27's data) and {rust_db} (this version's) are in {}. This happens after going back to \
         PPM 0.27 without moving {rust_db} aside, then upgrading again. PPM stays stopped until one of the two is moved \
         aside; no data was changed.",
        f.home.display()
    )];
    // Checks first, then moves: a failed check moves nothing.
    let (mut checks, mut moves) = (Vec::new(), Vec::new());
    match f.conflict {
        Conflict::TsUnchangedSinceImport => {
            out.push(format!(
                "{rust_db} has the most recent data: {ts_db} is the very file this version imported{on}, unchanged \
                 since, so everything done in this version is in {rust_db}. To keep it, move {ts_db} back to its backup \
                 name, then start PPM."
            ));
            // Its own backup name when nothing took it since: the folder is then as the first upgrade left it.
            let aside = f
                .backup
                .filter(|b| !db_name_taken(f.home, b))
                .map(str::to_owned)
                .unwrap_or_else(|| free_db_name(f.home, &format!("{ts_db}.set-aside-{date}")));
            checks.push(Step::DbNameFree(aside.clone()));
            moves.push(Step::MoveDb { from: ts_db.into(), to: aside });
            // The guide's way back put 0.27's vault folder in place of this version's: swap them back when the
            // guide's name for this version's is there, else say so.
            if let Some(vb) = f.vault_backup.filter(|vb| !exists(&f.home.join(vb))) {
                let live = f.vault_dir;
                let ours = format!("{live}.after-0.28");
                if exists(&f.home.join(live)) && exists(&f.home.join(&ours)) {
                    checks.push(Step::NameFree(vb.into()));
                    moves.push(Step::Rename { from: live.into(), to: vb.into() });
                    moves.push(Step::Rename { from: ours, to: live.into() });
                } else {
                    out.push(format!(
                        "Then put this version's vault folder back as {live}: the guide's way back renamed it {ours}, \
                         and the {live} there now is 0.27's, which had been renamed {vb}."
                    ));
                }
            }
        }
        other => {
            out.push(match other {
                Conflict::TsChangedSinceImport => format!(
                    "{ts_db} has the most recent changes: PPM 0.27 wrote to it after this version imported it{on}. What \
                     was done in this version before going back to 0.27 is only in {rust_db}, and PPM cannot merge the \
                     two. To go on with 0.27's data, move {rust_db} aside with its -wal and -shm (kept, not deleted), \
                     then start PPM."
                ),
                Conflict::TsRenamedBackWithoutWal => format!(
                    "Nothing tells which of the two is newer: {ts_db} was renamed back without its -wal ({}-wal is still \
                     here), so it lacks the last changes 0.27 made before the upgrade, which are in {rust_db}. If you \
                     used PPM 0.27 since and want to go on with its data, move {rust_db} aside with its -wal and -shm \
                     (kept, not deleted), then start PPM.",
                    f.backup.unwrap_or(ts_db)
                ),
                _ => format!(
                    "Nothing tells which of the two is newer (no record of this version's import). If you used PPM 0.27 \
                     last, its {ts_db} has the most recent changes: move {rust_db} aside with its -wal and -shm (kept, \
                     not deleted), then start PPM."
                ),
            });
            let aside = free_db_name(f.home, &format!("{rust_db}.set-aside-{date}"));
            checks.push(Step::DbNameFree(aside.clone()));
            moves.push(Step::MoveDb { from: rust_db.into(), to: aside });
        }
    }
    let steps: Vec<Step> =
        std::iter::once(Step::Cd).chain(checks).chain(moves).chain(std::iter::once(Step::Start)).collect();
    if windows {
        out.push("In PowerShell (one line; it stops at the first step that fails):".into());
        out.push(format!("    {}", powershell(f.home, &steps)));
    } else {
        out.push("In a terminal (it stops at the first step that fails):".into());
        out.extend(sh(f.home, &steps).lines().map(|l| format!("    {l}")));
    }
    let other = match f.conflict {
        Conflict::TsUnchangedSinceImport => format!("To go on with 0.27's {ts_db} instead, move {rust_db} aside the same way."),
        _ => format!(
            "To keep this version's data instead, move {ts_db} aside the same way, and put this version's vault folder \
             back if the way back swapped it."
        ),
    };
    out.push(format!("{other} See \"Both databases after going back\" in docs/upgrade-from-0.27.md."));
    out.join("\n")
}

/// `steps` as one sh `&&` chain, a step per line.
fn sh(home: &Path, steps: &[Step]) -> String {
    let line = |s: &Step| match s {
        Step::Cd => format!("cd {}", sh_quote(&home.display().to_string())),
        Step::DbNameFree(n) => format!("[ ! -e {n} ] && [ ! -e {n}-wal ] && [ ! -e {n}-shm ]"),
        Step::NameFree(n) => format!("[ ! -e {n} ]"),
        Step::MoveDb { from, to } => format!(
            "mv {from} {to} && {{ [ ! -e {from}-wal ] || mv {from}-wal {to}-wal; }} && {{ [ ! -e {from}-shm ] || mv {from}-shm {to}-shm; }}"
        ),
        Step::Rename { from, to } => format!("mv {from} {to}"),
        Step::Start => "ppm start".into(),
    };
    steps.iter().map(line).collect::<Vec<_>>().join(" && \\\n")
}

/// `steps` as one PowerShell script block that stops at the first error.
fn powershell(home: &Path, steps: &[Step]) -> String {
    let part = |s: &Step| match s {
        Step::Cd => format!("Set-Location -LiteralPath {}", ps_quote(&home.display().to_string())),
        Step::DbNameFree(n) => format!(
            "foreach ($n in '{n}', '{n}-wal', '{n}-shm') {{ if (Test-Path -LiteralPath $n) {{ throw \"$n already exists: nothing was moved\" }} }}"
        ),
        Step::NameFree(n) => format!("if (Test-Path -LiteralPath '{n}') {{ throw '{n} already exists: nothing was moved' }}"),
        Step::MoveDb { from, to } => format!(
            "Rename-Item -LiteralPath '{from}' '{to}'; foreach ($s in '-wal', '-shm') {{ if (Test-Path -LiteralPath \"{from}$s\") {{ Rename-Item -LiteralPath \"{from}$s\" \"{to}$s\" }} }}"
        ),
        Step::Rename { from, to } => format!("Rename-Item -LiteralPath '{from}' '{to}'"),
        Step::Start => "ppm start".into(),
    };
    let parts: Vec<String> = steps.iter().map(part).collect();
    format!("& {{ $ErrorActionPreference = 'Stop'; {} }}", parts.join("; "))
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Single-quoted for PowerShell, which also takes the typographic single quotes (‘ ’ ‚ ‛) as quote marks: each is
/// doubled like `'`.
fn ps_quote(s: &str) -> String {
    let mut q = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            q.push(c);
        }
        q.push(c);
    }
    q.push('\'');
    q
}

/// `base`, or `base-2`, `base-3`…: the first name for which neither the file nor its `-wal`/`-shm` exists.
fn free_db_name(home: &Path, base: &str) -> String {
    (1..)
        .map(|n| if n == 1 { base.to_owned() } else { format!("{base}-{n}") })
        .find(|name| !db_name_taken(home, name))
        .expect("an unused name")
}

fn db_name_taken(home: &Path, name: &str) -> bool {
    ["", "-wal", "-shm"].iter().any(|s| exists(&home.join(format!("{name}{s}"))))
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(home: &'a Path, conflict: &'a Conflict) -> Facts<'a> {
        Facts {
            home,
            rust_db: "ppm-rs.db",
            ts_db: "ppm.db",
            conflict,
            imported_at_ms: None,
            backup: Some("ppm.db.bak-v90-20261222"),
            vault_dir: "vault-files",
            vault_backup: Some("vault-files.bak-v90-20261222"),
        }
    }

    fn today() -> String {
        chrono::Local::now().format("%Y%m%d").to_string()
    }

    /// PowerShell gets one script block that stops at the first error, its folder quoted for PowerShell (typographic
    /// quotes doubled too); sh gets one `&&` chain, its folder quoted for sh. Neither gets the other's commands.
    #[test]
    fn the_commands_are_this_shells_and_stop_at_the_first_failure() {
        let home = Path::new("/home/o'neil ’x/.ppm");
        let c = Conflict::TsChangedSinceImport;
        let aside = format!("ppm-rs.db.set-aside-{}", today());
        let ps = render(&facts(home, &c), true);
        let ps_line = ps.lines().map(str::trim).find(|l| l.starts_with("& {")).unwrap_or_else(|| panic!("{ps}"));
        assert_eq!(
            ps_line,
            format!(
                "& {{ $ErrorActionPreference = 'Stop'; Set-Location -LiteralPath '/home/o''neil ’’x/.ppm'; \
                 foreach ($n in '{aside}', '{aside}-wal', '{aside}-shm') {{ if (Test-Path -LiteralPath $n) {{ throw \"$n already exists: nothing was moved\" }} }}; \
                 Rename-Item -LiteralPath 'ppm-rs.db' '{aside}'; foreach ($s in '-wal', '-shm') {{ if (Test-Path -LiteralPath \"ppm-rs.db$s\") {{ Rename-Item -LiteralPath \"ppm-rs.db$s\" \"{aside}$s\" }} }}; \
                 ppm start }}"
            )
        );
        assert!(ps.contains("In PowerShell") && !ps.contains("mv ") && !ps.contains("[ -e") && !ps.contains("[ ! -e"), "{ps}");

        let sh = render(&facts(home, &c), false);
        let lines: Vec<&str> = sh.lines().map(str::trim).collect();
        let at = lines.iter().position(|l| l.starts_with("cd ")).unwrap_or_else(|| panic!("{sh}"));
        let want = [
            r"cd '/home/o'\''neil ’x/.ppm' && \".to_owned(),
            format!(r"[ ! -e {aside} ] && [ ! -e {aside}-wal ] && [ ! -e {aside}-shm ] && \"),
            format!(
                r"mv ppm-rs.db {aside} && {{ [ ! -e ppm-rs.db-wal ] || mv ppm-rs.db-wal {aside}-wal; }} && {{ [ ! -e ppm-rs.db-shm ] || mv ppm-rs.db-shm {aside}-shm; }} && \"
            ),
            "ppm start".to_owned(),
        ];
        assert_eq!(&lines[at..at + want.len()], &want[..], "{sh}");
        assert!(sh.contains("In a terminal") && !sh.contains("Rename-Item"), "{sh}");
    }

    /// Keeping this build's data with the vault folders swapped back: every check that a name is free comes before the
    /// first move, so a failed check moves nothing.
    #[test]
    fn every_check_comes_before_the_first_move() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        fs::create_dir_all(h.join("vault-files")).unwrap();
        fs::create_dir_all(h.join("vault-files.after-0.28")).unwrap();
        let c = Conflict::TsUnchangedSinceImport;
        // sh: one step per line; the checks are the lines that start with a test, the moves the lines that start with mv
        // (a move's own `[ ! -e x-wal ] ||` sits inside its line, after the mv).
        let sh = render(&facts(h, &c), false);
        let lines: Vec<&str> = sh.lines().map(str::trim).collect();
        let first_move = lines.iter().position(|l| l.starts_with("mv ")).unwrap_or_else(|| panic!("{sh}"));
        let checks: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].starts_with("[ ! -e")).collect();
        assert_eq!(checks.len(), 2, "the backup name and the vault backup name are checked: {sh}");
        assert!(checks.iter().all(|&i| i < first_move), "{sh}");
        // PowerShell: one line; only the checks say "already exists".
        let ps = render(&facts(h, &c), true);
        let last_check = ps.rfind("already exists").unwrap_or_else(|| panic!("{ps}"));
        let first_move = ps.find("Rename-Item").unwrap_or_else(|| panic!("{ps}"));
        assert!(last_check < first_move, "{ps}");
        for msg in [&sh, &ps] {
            assert!(msg.contains("vault-files.bak-v90-20261222") && msg.contains("vault-files.after-0.28"), "{msg}");
        }
    }
}
