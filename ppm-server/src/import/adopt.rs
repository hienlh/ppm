//! The first start of ppm-rs in a TS PPM data folder (`~/.ppm`, or `PPM_HOME`): adopt TS's database (ppm/100).
//!
//! ppm-rs keeps its own database beside TS's files (`ppm-rs.db`, `ppm-rs.<profile>.db`). When that file does not
//! exist yet and TS's (`ppm.db`, `ppm.<profile>.db`) does, it is built from a **copy** of TS's database with the
//! snapshot importer, checked, published, and only then is TS's database renamed to a backup
//! (`ppm.db.bak-v<schema>-<yyyymmdd>` with its `-wal`/`-shm`), together with TS's vault folder, whose files the new
//! database gets as hard links. TS's database is never opened by SQLite (opening and closing it can checkpoint its
//! WAL into it), never written and never deleted: renaming the backups back is the way back to 0.27
//! (`docs/upgrade-from-0.27.md`).
//!
//! Steps, under `<home>/.<rust db>.adopt.lock`:
//! 1. Copy `ppm.db` and its `-wal` into a private stage folder in `<home>`, and refuse when either changed during
//!    the copy or when PPM 0.27 still runs (its `status.json`).
//! 2. Open the copy, require `quick_check` ok and schema v88 or later (0.26.52 is v88, the 0.27 betas v89, 0.27.0
//!    v90; anything newer is read the same way: the importer reads columns by name).
//! 3. Build the ppm-rs database in the stage folder (`import::build_db`), check it (integrity, foreign keys, schema
//!    version, the project count), and hard-link TS's vault folder beside it.
//! 4. Write `<rust db>.ts-adopt.json` (state `publishing`), then rename the database into `<home>` — the commit
//!    point — then rename TS's files to their backups and the staged vault into place, and mark the record `done`.
//!
//! A failure before the commit point leaves nothing behind but the lock file: the stage folder goes, nothing is
//! renamed. A crash after it is finished by the next start (step 4 again, every rename skipped once done), which
//! the record's fingerprint of TS's files tells apart from a later return to 0.27: TS's database back beside a
//! finished ppm-rs database stops the start with what to do, never a guess.
use super::{
    build_db, cleanup_recorded_stale_temp_dir, sync_dir, sync_tree, validate_source_schema, DestImportLock,
    ImportReport, TempImportDirGuard,
};
use crate::storage::{self, platform_win, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The oldest TS schema adopted: PPM 0.26.52, the last 0.26 stable.
pub const MIN_TS_SCHEMA: i64 = 88;

/// What `adopt_if_needed` did.
#[derive(Debug)]
pub enum Adopted {
    /// Nothing to adopt: not a TS folder, no TS database (a new install), or the ppm-rs database already there.
    Nothing,
    /// TS's database was imported and renamed to `backup`.
    Imported { ts_schema: i64, backup: String, report: ImportReport },
    /// An adoption a crash cut after its commit point was finished.
    Finished { backup: String },
}

/// `<rust db>.ts-adopt.json`: what the adoption did, kept after it is done.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptRecord {
    /// `publishing` until every rename is done, then `done`.
    pub state: String,
    pub ts_db: String,
    pub ts_schema: i64,
    /// TS's database renamed to this (with `-wal` and `-shm` when they existed).
    pub backup: String,
    /// TS's vault folder for this database, and its backup name (when it existed).
    pub vault_dir: String,
    pub vault_backup: Option<String>,
    /// The stage folder holding the hard-linked vault until it is moved into place.
    pub stage: String,
    /// Size and modification time of TS's database and WAL when they were copied.
    pub fingerprint: Fingerprint,
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    db: Option<(u64, i128)>,
    wal: Option<(u64, i128)>,
}

/// TS's database name for a ppm-rs database name: `ppm-rs.db` → `ppm.db`, `ppm-rs.<profile>.db` → `ppm.<profile>.db`.
pub fn ts_db_name_for(rust_db: &str) -> Option<String> {
    if rust_db == "ppm-rs.db" {
        return Some("ppm.db".into());
    }
    let profile = rust_db.strip_prefix("ppm-rs.")?.strip_suffix(".db")?;
    (!profile.is_empty()).then(|| format!("ppm.{profile}.db"))
}

/// TS's vault folder for its database name (`vault-files`, `vault-files.<profile>`).
fn ts_vault_dir_for(ts_db: &str) -> String {
    match ts_db.strip_prefix("ppm.").and_then(|s| s.strip_suffix(".db")) {
        Some(profile) if !profile.is_empty() => format!("vault-files.{profile}"),
        _ => "vault-files".into(),
    }
}

fn record_name(rust_db: &str) -> String {
    format!("{rust_db}.ts-adopt.json")
}

/// Adopts TS's database in `home` for the ppm-rs database `rust_db` when this process runs in a TS folder
/// (`storage::HomeKind::TsHome`); does nothing in a ppm-rs-only folder (`PPM_RS_HOME`). Only `ppm start` and the
/// supervisor it starts call this (ppm/262); everything else calls `refuse_unless_adopted`.
pub fn adopt_if_needed(home: &Path, rust_db: &str) -> Result<Adopted> {
    if storage::home_kind() != storage::HomeKind::TsHome {
        return Ok(Adopted::Nothing);
    }
    adopt(home, rust_db, &|h| ts_still_running(h))
}

/// What a process other than `ppm start` and its supervisor answers when 0.27's data in `home` has not been moved
/// yet (ppm/262): only those two import, so a stray command (a trial binary, a script, a shell with no `PPM_HOME`)
/// never takes over the user's real folder.
pub fn not_adopted_message(home: &Path) -> String {
    format!(
        "PPM 0.27's data in {} has not been moved to this version yet: run `ppm start` to move your 0.27 data. Nothing \
         was changed.",
        home.display()
    )
}

/// Refuses, changing nothing on disk, when `home` holds 0.27's data not yet adopted for `rust_db` or an adoption
/// still to finish. Every database open and every CLI command but `ppm start` calls this instead of
/// `adopt_if_needed`. Does nothing outside a TS folder.
pub fn refuse_unless_adopted(home: &Path, rust_db: &str) -> Result<()> {
    if storage::home_kind() != storage::HomeKind::TsHome {
        return Ok(());
    }
    refuse_in(home, rust_db)
}

/// `refuse_unless_adopted` for any folder (tests).
pub(crate) fn refuse_in(home: &Path, rust_db: &str) -> Result<()> {
    if adoption_pending(home, rust_db)? {
        return Err(not_adopted_message(home).into());
    }
    Ok(())
}

/// Whether `adopt` would import or finish an import for `rust_db` in `home`, read without a lock and without
/// touching a file. TS's database beside a finished ppm-rs one is the same refusal `adopt` gives.
pub(crate) fn adoption_pending(home: &Path, rust_db: &str) -> Result<bool> {
    let Some(ts_db) = ts_db_name_for(rust_db) else { return Ok(false) };
    let unfinished = read_record(&home.join(record_name(rust_db)))?.is_some_and(|r| r.state != "done");
    if unfinished {
        return Ok(true);
    }
    if !exists(&home.join(&ts_db)) {
        return Ok(false);
    }
    if exists(&home.join(rust_db)) {
        return Err(both_present(home, rust_db, &ts_db).into());
    }
    Ok(true)
}

/// `adopt_if_needed` for any folder, with the "is 0.27 running" check passed in (tests).
pub(crate) fn adopt(home: &Path, rust_db: &str, running: &dyn Fn(&Path) -> Option<String>) -> Result<Adopted> {
    let Some(ts_db) = ts_db_name_for(rust_db) else { return Ok(Adopted::Nothing) };
    let rust_path = home.join(rust_db);
    let ts_path = home.join(&ts_db);
    let rec_path = home.join(record_name(rust_db));
    let rec = read_record(&rec_path)?;
    let unfinished = rec.as_ref().is_some_and(|r| r.state != "done");
    let ts_present = exists(&ts_path);
    if !unfinished && !ts_present {
        return Ok(Adopted::Nothing);
    }
    if !unfinished && exists(&rust_path) {
        return Err(both_present(home, rust_db, &ts_db).into());
    }

    // Past this point TS's files get renamed (an import, or finishing one).
    refuse_real_folder_under_test(home)?;
    if !exists(&rust_path) {
        if let Some(why) = running(home) {
            return Err(format!("cannot take over PPM 0.27's data while it runs: {why}; stop it first").into());
        }
    }
    let lock_path = home.join(format!(".{rust_db}.adopt.lock"));
    let mut lock = DestImportLock::acquire(&lock_path)?;
    // Another process may have adopted while this one waited.
    let rec = read_record(&rec_path)?;
    if let Some(rec) = rec.filter(|r| r.state != "done") {
        if exists(&rust_path) {
            if exists(&home.join(&rec.ts_db)) && fingerprint(home, &rec.ts_db) != rec.fingerprint {
                return Err(format!(
                    "{} changed since it was imported into {rust_db}, whose adoption never finished: move one of \
                     the two aside (see docs/upgrade-from-0.27.md)",
                    rec.ts_db
                )
                .into());
            }
            finish(home, rust_db, &rec, &mut lock)?;
            return Ok(Adopted::Finished { backup: rec.backup });
        }
        // Cut before the commit point: the record and its stage are stale; import again below.
        let _ = fs::remove_file(&rec_path);
    }
    if exists(&rust_path) {
        return if exists(&ts_path) { Err(both_present(home, rust_db, &ts_db).into()) } else { Ok(Adopted::Nothing) };
    }
    if !exists(&ts_path) {
        return Ok(Adopted::Nothing);
    }
    let canon_ts = fs::canonicalize(&ts_path)?;
    let stage_base = format!(".{rust_db}");
    cleanup_recorded_stale_temp_dir(&mut lock, home, &stage_base, &canon_ts, None)?;
    import(home, rust_db, &ts_db, &mut lock)
}

/// `Err` naming the first of `names` (in `home`) that another process holds open. Windows only: there a file opened
/// with no sharing at all fails while any other handle to it is open, which is exactly what a rename would meet. Every
/// other system renames open files, and this answers `Ok`.
pub(crate) fn files_not_held(home: &Path, names: &[String]) -> Result<()> {
    #[cfg(windows)]
    for name in names {
        use std::os::windows::fs::OpenOptionsExt;
        let path = home.join(name);
        if !path.exists() {
            continue;
        }
        if let Err(e) = fs::OpenOptions::new().read(true).share_mode(0).open(&path) {
            return Err(format!(
                "{name} is still open in another process ({e}): close any PPM 0.27 command, MCP server or database \
                 browser using it, then start PPM again; nothing was changed"
            )
            .into());
        }
    }
    #[cfg(not(windows))]
    let _ = (home, names);
    Ok(())
}

/// A test or contract run never renames the user's real `~/.ppm`, whatever environment it forgot to scrub.
pub(crate) fn refuse_real_folder_under_test(home: &Path) -> Result<()> {
    match test_harness_marker() {
        Some(marker) if is_users_real_ppm(home) => Err(format!(
            "refusing to take over {}: it is your real PPM folder and this is a test run ({marker}); point the run at a \
             scratch PPM_HOME or set PPM_RS_HOME",
            home.display()
        )
        .into()),
        _ => Ok(()),
    }
}

/// Why this process counts as a test run: `cargo test` itself, a process cargo started (`CARGO_MANIFEST_DIR`, which
/// cargo sets for what it runs), a contract suite (`PPM_CONTRACT*`, `PPM_RS_BINARY`), or a binary run by hand from the
/// folder cargo built it in. An installed `ppm` (npm package, release folder) has none.
fn test_harness_marker() -> Option<&'static str> {
    if cfg!(test) {
        return Some("cargo test");
    }
    for var in ["CARGO_MANIFEST_DIR", "PPM_RS_BINARY"] {
        if std::env::var_os(var).is_some() {
            return Some(var);
        }
    }
    if std::env::vars_os().any(|(k, _)| k.to_str().is_some_and(|k| k.starts_with("PPM_CONTRACT"))) {
        return Some("PPM_CONTRACT");
    }
    let exe = std::env::current_exe().ok().and_then(|e| fs::canonicalize(e).ok())?;
    exe_in_cargo_build(&exe, &cargo_target_dirs()).then_some("a binary run from cargo's target folder")
}

/// Target folders named outright: `CARGO_TARGET_DIR`, and `~/.cache/ppm-rs-target`, the one this PC's checkouts share.
fn cargo_target_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).into_iter().collect();
    dirs.extend(account_homes().iter().map(|h| h.join(".cache").join("ppm-rs-target")));
    dirs
}

/// Whether `exe` (a real path) sits where cargo built it: under one of `target_dirs`, or under any folder holding what
/// cargo writes at a target folder's root (`.rustc_info.json`, `CACHEDIR.TAG` in a `target`). A copy of the binary (a
/// release folder, an npm package, a staged kit) is not.
fn exe_in_cargo_build(exe: &Path, target_dirs: &[PathBuf]) -> bool {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if target_dirs.iter().any(|d| exe.starts_with(real(d))) {
        return true;
    }
    exe.ancestors().skip(1).any(|dir| {
        dir.join(".rustc_info.json").is_file()
            || (dir.file_name().is_some_and(|n| n == "target") && dir.join("CACHEDIR.TAG").is_file())
    })
}

/// Whether `home` is `.ppm` in the user's home (`account_homes`). Compared after resolving symlinks; nothing is
/// created.
fn is_users_real_ppm(home: &Path) -> bool {
    is_real_ppm_in(home, &account_homes())
}

fn is_real_ppm_in(home: &Path, homes: &[PathBuf]) -> bool {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let here = real(home);
    homes.iter().any(|h| real(&h.join(".ppm")) == here)
}

/// The user's home. On unix it is the account's, as the system has it for this uid (`getpwuid_r`), never `$HOME`: a
/// test points `$HOME` at a scratch folder, and that folder's `.ppm` is the test's own (p98's T10d runs a binary there
/// that may still sit in cargo's target folder). `$HOME` / `%USERPROFILE%` only where there is no such lookup or it
/// fails.
pub(crate) fn account_homes() -> Vec<PathBuf> {
    let env_homes =
        ["HOME", "USERPROFILE"].iter().filter_map(|v| std::env::var_os(v)).filter(|v| !v.is_empty()).map(PathBuf::from).collect();
    account_homes_from(system_home(), env_homes)
}

fn account_homes_from(system: Option<PathBuf>, env_homes: Vec<PathBuf>) -> Vec<PathBuf> {
    match system {
        Some(home) => vec![home],
        None => env_homes,
    }
}

#[cfg(unix)]
fn system_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: `pwd` and `buf` outlive the call, which writes `pw_dir` into `buf`; nothing is kept past this loop.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr().cast(), buf.len(), &mut found) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: a non-null `pw_dir` is a NUL-terminated string inside `buf`.
        let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) }.to_bytes();
        return (!dir.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(dir)));
    }
}

#[cfg(not(unix))]
fn system_home() -> Option<PathBuf> {
    None
}

/// Which of the two databases holds the newer data when both 0.27's (`ppm.db`) and this build's (`ppm-rs.db`) are in
/// the folder: the state after going back to 0.27 without moving this build's database aside, then upgrading again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Conflict {
    /// 0.27's database changed after this build imported it (its size or time differs from the adoption record's
    /// fingerprint): 0.27 ran again, and its database holds the newer data.
    TsChangedSinceImport,
    /// 0.27's database is exactly the one this build imported (renamed back, never written): this build's database
    /// holds all of it and whatever was done since.
    TsUnchangedSinceImport,
    /// No finished adoption record for 0.27's database: nothing tells which one is newer.
    Unknown,
}

/// The conflict between the two databases of `home` for `rust_db`, read without a lock and without touching a file;
/// `None` when the two are not both there (or an adoption is still to finish).
pub(crate) fn conflict_in(home: &Path, rust_db: &str) -> Result<Option<Conflict>> {
    Ok(classify(home, rust_db)?.map(|(conflict, _)| conflict))
}

/// [`conflict_in`], with the finished adoption record it was read from.
fn classify(home: &Path, rust_db: &str) -> Result<Option<(Conflict, Option<AdoptRecord>)>> {
    let Some(ts_db) = ts_db_name_for(rust_db) else { return Ok(None) };
    if !exists(&home.join(&ts_db)) || !exists(&home.join(rust_db)) {
        return Ok(None);
    }
    Ok(match read_record(&home.join(record_name(rust_db)))? {
        Some(rec) if rec.state != "done" => None,
        Some(rec) if rec.ts_db == ts_db => {
            let conflict = if fingerprint(home, &ts_db) == rec.fingerprint {
                Conflict::TsUnchangedSinceImport
            } else {
                Conflict::TsChangedSinceImport
            };
            Some((conflict, Some(rec)))
        }
        _ => Some((Conflict::Unknown, None)),
    })
}

/// The refusal when both databases are in `home`: what happened, which of the two holds the newer data, and the exact
/// commands (for this machine's shell) that move the other one aside under names nothing uses yet. Nothing is moved
/// here: which data to keep is the user's to decide.
fn both_present(home: &Path, rust_db: &str, ts_db: &str) -> String {
    let found = classify(home, rust_db).ok().flatten();
    let (conflict, rec) = found.unwrap_or((Conflict::Unknown, None));
    both_present_message(home, rust_db, ts_db, &conflict, rec.as_ref(), cfg!(windows))
}

/// [`both_present`] for a given shell (`windows`: PowerShell, else sh), so both are tested on any system.
fn both_present_message(
    home: &Path,
    rust_db: &str,
    ts_db: &str,
    conflict: &Conflict,
    rec: Option<&AdoptRecord>,
    windows: bool,
) -> String {
    let date = chrono::Utc::now().format("%Y%m%d").to_string();
    let imported_on = rec
        .and_then(|r| chrono::DateTime::from_timestamp_millis(r.at_ms))
        .map(|t| format!(" on {}", t.format("%Y-%m-%d")))
        .unwrap_or_default();
    let mut out = vec![format!(
        "both {ts_db} (PPM 0.27's data) and {rust_db} (this version's) are in {}. This happens after going back to \
         PPM 0.27 without moving {rust_db} aside, then upgrading again. PPM stays stopped until one of the two is moved \
         aside; nothing was changed.",
        home.display()
    )];
    let mut steps = vec![cd_command(home, windows)];
    match conflict {
        Conflict::TsChangedSinceImport | Conflict::Unknown => {
            out.push(if *conflict == Conflict::TsChangedSinceImport {
                format!(
                    "{ts_db} holds your newest data: PPM 0.27 has written to it since this version imported it{imported_on}. \
                     To import it again, move {rust_db} aside with its -wal and -shm (kept, not deleted), then start PPM:"
                )
            } else {
                format!(
                    "Nothing tells which of the two is newer (no record of this version's import). If you used PPM 0.27 \
                     last, its {ts_db} is the newer: move {rust_db} aside with its -wal and -shm (kept, not deleted), then \
                     start PPM:"
                )
            });
            steps.extend(move_db(rust_db, &free_name(home, &format!("{rust_db}.set-aside-{date}")), windows));
        }
        Conflict::TsUnchangedSinceImport => {
            out.push(format!(
                "{rust_db} holds your newest data: {ts_db} is the very file this version imported{imported_on}, unchanged \
                 since, so everything done in this version is in {rust_db}. To keep it, move {ts_db} back to its backup \
                 name, then start PPM:"
            ));
            // Its own backup name when nothing took it since: the folder is then exactly as the first upgrade left it.
            let backup = rec.map(|r| r.backup.clone()).filter(|b| !db_name_taken(home, b));
            let aside = backup.unwrap_or_else(|| free_name(home, &format!("{ts_db}.set-aside-{date}")));
            steps.extend(move_db(ts_db, &aside, windows));
            // The way back put 0.27's vault folder in place of this version's: swap them back when the guide's name for
            // this version's is there, else say so.
            if let Some(vb) = rec.and_then(|r| r.vault_backup.clone()).filter(|vb| !exists(&home.join(vb))) {
                let live = rec.map(|r| r.vault_dir.clone()).unwrap_or_else(|| ts_vault_dir_for(ts_db));
                let ours = format!("{live}.after-0.28");
                if exists(&home.join(&live)) && exists(&home.join(&ours)) {
                    steps.push(rename_command(&live, &vb, windows));
                    steps.push(rename_command(&ours, &live, windows));
                } else {
                    out.push(format!(
                        "Also put this version's vault folder back as {live} (the guide's way back renamed it \
                         {ours}), after moving the {live} now there to {vb}."
                    ));
                }
            }
        }
    }
    steps.push("ppm start".into());
    out.extend(steps.iter().map(|s| format!("    {s}")));
    let other = match conflict {
        Conflict::TsUnchangedSinceImport => format!("To import 0.27's {ts_db} again instead, move {rust_db} aside"),
        _ => format!("To keep this version's data instead, move {ts_db} aside"),
    };
    out.push(format!("{other} (see \"Both databases after going back\" in docs/upgrade-from-0.27.md)."));
    out.join("\n")
}

/// `base`, or `base-2`, `base-3`… : the first name for which neither the file nor its `-wal`/`-shm` exists.
fn free_name(home: &Path, base: &str) -> String {
    (1..)
        .map(|n| if n == 1 { base.to_owned() } else { format!("{base}-{n}") })
        .find(|name| !db_name_taken(home, name))
        .expect("an unused name")
}

fn db_name_taken(home: &Path, name: &str) -> bool {
    ["", "-wal", "-shm"].iter().any(|s| exists(&home.join(format!("{name}{s}"))))
}

/// Commands moving a database and its `-wal`/`-shm` (each when present) to `to`, keeping SQLite's naming.
fn move_db(from: &str, to: &str, windows: bool) -> Vec<String> {
    if windows {
        return vec![format!(
            "foreach ($s in '', '-wal', '-shm') {{ if (Test-Path -LiteralPath \"{from}$s\") {{ Rename-Item -LiteralPath \"{from}$s\" \"{to}$s\" }} }}"
        )];
    }
    vec![
        format!("mv {from} {to}"),
        format!("[ -e {from}-wal ] && mv {from}-wal {to}-wal"),
        format!("[ -e {from}-shm ] && mv {from}-shm {to}-shm"),
    ]
}

fn rename_command(from: &str, to: &str, windows: bool) -> String {
    if windows { format!("Rename-Item -LiteralPath {from} {to}") } else { format!("mv {from} {to}") }
}

/// `cd` into `home`, quoted for the shell.
fn cd_command(home: &Path, windows: bool) -> String {
    let h = home.display().to_string();
    if windows { format!("cd -LiteralPath '{}'", h.replace('\'', "''")) } else { format!("cd '{}'", h.replace('\'', r"'\''")) }
}

#[cfg(test)]
thread_local! {
    /// Runs just before the last check of TS's files (tests: a write landing during the import).
    static BEFORE_COMMIT: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

fn import(home: &Path, rust_db: &str, ts_db: &str, lock: &mut DestImportLock) -> Result<Adopted> {
    let stage_name = format!(".{rust_db}.importing-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
    let stage = home.join(&stage_name);
    lock.record_temp_name(&stage_name)?;
    let mut guard = TempImportDirGuard::new(stage.clone())?;

    // 1. A copy of TS's database and WAL (never its `-shm`, which SQLite rebuilds), taken while neither changes.
    let before = fingerprint(home, ts_db);
    let copy = stage.join("source.db");
    fs::copy(home.join(ts_db), &copy)?;
    let wal = home.join(format!("{ts_db}-wal"));
    if exists(&wal) {
        fs::copy(&wal, stage.join("source.db-wal"))?;
    }
    if fingerprint(home, ts_db) != before {
        return Err(format!("{ts_db} changed while it was copied: stop PPM 0.27 and start again").into());
    }

    // 2. Open the copy (which folds its WAL in) and check what it is.
    let source = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let check: String = source.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(format!("{ts_db} is damaged (quick_check: {check}); nothing was changed").into());
    }
    source.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let ts_schema: i64 = source.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if ts_schema < MIN_TS_SCHEMA {
        return Err(format!(
            "{ts_db} is at schema v{ts_schema}, older than PPM 0.26.52 (v{MIN_TS_SCHEMA}): update PPM 0.26 to 0.26.52 \
             or later and start it once, then install this version again; nothing was changed"
        )
        .into());
    }
    validate_source_schema(&source)?;
    let source_projects: i64 = source.query_row("SELECT count(*) FROM projects", [], |r| r.get(0))?;

    // 3. Build and check the new database in the stage folder.
    let mut report = ImportReport::default();
    let built = stage.join(rust_db);
    build_db(&source, &built, Some(home), home, home, &mut report)
        .map_err(|e| format!("importing {ts_db} failed, nothing was changed: {e}"))?;
    drop(source);
    verify_built(&built, source_projects)?;
    let vault_dir = ts_vault_dir_for(ts_db);
    let ts_vault = home.join(&vault_dir);
    let has_vault = fs::symlink_metadata(&ts_vault).is_ok_and(|m| m.is_dir() && !platform_win::is_symlink_or_reparse(&m));
    if has_vault {
        link_tree(&ts_vault, &stage.join("vault"))?;
    }
    sync_tree(&stage)?;

    // 4. Nothing wrote to TS's files since they were copied: a 0.27 command writes without a server, which
    //    `ts_still_running` cannot see, and its rows would land only in the backup.
    #[cfg(test)]
    BEFORE_COMMIT.with(|hook| if let Some(f) = hook.borrow().as_ref() { f(home) });
    if fingerprint(home, ts_db) != before {
        return Err(format!("{ts_db} changed during the import: stop every PPM 0.27 command and start again; nothing was changed").into());
    }
    // Windows will not rename a file another process holds open, and the renames come after the commit point: anything
    // still holding 0.27's database (a 0.27 command, an MCP server it left, a database browser) must let go first.
    files_not_held(home, &[ts_db.to_owned(), format!("{ts_db}-wal"), format!("{ts_db}-shm")])?;

    // 5. Record, publish (the commit point), then rename TS's files to their backups.
    let date = chrono::Utc::now().format("%Y%m%d").to_string();
    set_aside_orphan_wal(home, rust_db, &date)?;
    let (backup, vault_backup) = backup_names(home, ts_db, &vault_dir, ts_schema, &date, has_vault);
    let rec = AdoptRecord {
        state: "publishing".into(),
        ts_db: ts_db.into(),
        ts_schema,
        backup: backup.clone(),
        vault_dir,
        vault_backup,
        stage: stage_name,
        fingerprint: before,
        at_ms: chrono::Utc::now().timestamp_millis(),
    };
    write_record(&home.join(record_name(rust_db)), &rec)?;
    // The record must reach the disk before the database it describes, or a power cut could keep the database alone.
    sync_dir(home)?;
    if let Err(e) = rename_noreplace(&built, &home.join(rust_db)) {
        let _ = fs::remove_file(home.join(record_name(rust_db)));
        return Err(format!("publishing {rust_db} failed, nothing was changed: {e}").into());
    }
    guard.disarm();
    finish(home, rust_db, &rec, lock)?;
    Ok(Adopted::Imported { ts_schema, backup, report })
}

/// A `-wal`/`-shm` left where the new database is about to be published belongs to a database that was moved away
/// without them (a way back to 0.27 done by hand): SQLite would replay that WAL into the new database and lose or garble
/// rows (ppm/415: the Telegram settings went missing). They are renamed aside, never deleted, before the publish; they
/// can only be there while no database of that name is.
fn set_aside_orphan_wal(home: &Path, rust_db: &str, date: &str) -> Result<()> {
    if exists(&home.join(rust_db)) {
        return Ok(());
    }
    for suffix in ["-wal", "-shm"] {
        let orphan = home.join(format!("{rust_db}{suffix}"));
        if !exists(&orphan) {
            continue;
        }
        let aside = (1..)
            .map(|n| home.join(format!("{rust_db}{suffix}.orphan-{date}{}", if n == 1 { String::new() } else { format!("-{n}") })))
            .find(|p| !exists(p))
            .expect("an unused name");
        fs::rename(&orphan, &aside).map_err(|e| {
            format!("cannot move the leftover {} aside ({e}); move it away by hand and start again; nothing was changed", orphan.display())
        })?;
    }
    Ok(())
}

/// The new database is whole, consistent, at this build's schema, and holds every project.
fn verify_built(path: &Path, source_projects: i64) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let check: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    let fk: i64 = db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let projects: i64 = db.query_row("SELECT count(*) FROM projects", [], |r| r.get(0))?;
    if check != "ok" || fk != 0 || version != storage::SCHEMA_VERSION || projects != source_projects {
        return Err(format!(
            "the imported database did not check out (integrity {check}, {fk} foreign key errors, schema v{version}, \
             {projects} of {source_projects} projects); nothing was changed"
        )
        .into());
    }
    Ok(())
}

/// Steps after the commit point, each skipped once done, so a crash anywhere in them is finished by the next start.
fn finish(home: &Path, rust_db: &str, rec: &AdoptRecord, lock: &mut DestImportLock) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        rename_if_present(&home.join(format!("{}{suffix}", rec.ts_db)), &home.join(format!("{}{suffix}", rec.backup)))?;
    }
    let stage = home.join(&rec.stage);
    let staged_vault = stage.join("vault");
    if let Some(vault_backup) = &rec.vault_backup {
        let live = home.join(&rec.vault_dir);
        if exists(&staged_vault) {
            rename_if_present(&live, &home.join(vault_backup))?;
            rename_if_present(&staged_vault, &live)?;
        }
    }
    sync_dir(home)?;
    if exists(&stage) {
        fs::remove_dir_all(&stage)?;
    }
    let _ = lock.clear_temp_name();
    let mut done = rec.clone();
    done.state = "done".into();
    write_record(&home.join(record_name(rust_db)), &done)?;
    Ok(())
}

/// The first `<ts_db>.bak-v<schema>-<date>[-n]` for which neither it, its `-wal`/`-shm` nor the vault backup exists.
fn backup_names(home: &Path, ts_db: &str, vault_dir: &str, schema: i64, date: &str, vault: bool) -> (String, Option<String>) {
    for n in 1.. {
        let tag = if n == 1 { format!("bak-v{schema}-{date}") } else { format!("bak-v{schema}-{date}-{n}") };
        let db = format!("{ts_db}.{tag}");
        let vb = format!("{vault_dir}.{tag}");
        let taken = ["", "-wal", "-shm"].iter().any(|s| fs::symlink_metadata(home.join(format!("{db}{s}"))).is_ok())
            || (vault && fs::symlink_metadata(home.join(&vb)).is_ok());
        if !taken {
            return (db, vault.then_some(vb));
        }
    }
    unreachable!()
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn fingerprint(home: &Path, ts_db: &str) -> Fingerprint {
    let stamp = |p: PathBuf| {
        fs::metadata(p).ok().map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as i128);
            (m.len(), mtime)
        })
    };
    Fingerprint { db: stamp(home.join(ts_db)), wal: stamp(home.join(format!("{ts_db}-wal"))) }
}

fn read_record(path: &Path) -> Result<Option<AdoptRecord>> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(serde_json::from_str(&raw).map_err(|e| format!("cannot read {}: {e}", path.display()))?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_record(path: &Path, rec: &AdoptRecord) -> Result<()> {
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        io::Write::write_all(&mut f, serde_json::to_string_pretty(rec)?.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn rename_if_present(from: &Path, to: &Path) -> Result<()> {
    if exists(from) && !exists(to) {
        fs::rename(from, to).map_err(|e| format!("cannot rename {} to {}: {e}", from.display(), to.display()))?;
    }
    Ok(())
}

fn rename_noreplace(from: &Path, to: &Path) -> Result<()> {
    let parent_from = from.parent().ok_or("no parent")?;
    let parent_to = to.parent().ok_or("no parent")?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags};
        let dir = |p: &Path| open(p, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty());
        let (a, b) = (dir(parent_from)?, dir(parent_to)?);
        let name = |p: &Path| p.file_name().map(|n| n.to_owned()).ok_or("no file name");
        renameat_with(&a, name(from)?, &b, name(to)?, RenameFlags::NOREPLACE).map_err(|e| format!("{e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (parent_from, parent_to);
        if exists(to) {
            return Err(format!("{} already exists", to.display()).into());
        }
        fs::rename(from, to)?;
        Ok(())
    }
}

/// Hard-links every regular file under `src` into `dst` (copying where a link cannot be made), skipping symlinks.
/// Vault files are written once and never changed in place, so the two folders can share them.
fn link_tree(src: &Path, dst: &Path) -> Result<()> {
    platform_win::create_private_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if platform_win::is_symlink_or_reparse(&meta) {
            continue;
        }
        let to = dst.join(entry.file_name());
        if meta.is_dir() {
            link_tree(&entry.path(), &to)?;
        } else if meta.is_file() && fs::hard_link(entry.path(), &to).is_err() {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Whether PPM 0.27's server or supervisor still runs in a folder (`supervisor::ts_upgrade`, ppm/97).
pub(crate) use crate::supervisor::ts_upgrade::ts_still_running;

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMAS: [(i64, &str); 3] = [
        (88, include_str!("ts_fixtures/ts_schema_v88.sql")),
        (89, include_str!("ts_fixtures/ts_schema_v89.sql")),
        (90, include_str!("ts_fixtures/ts_schema_v90.sql")),
    ];
    const VAULT_FILE: &str = "0123456789abcdef0123456789abcdef.bin";

    fn not_running(_: &Path) -> Option<String> {
        None
    }

    /// A TS data folder as PPM `version` leaves it: its own schema, rows, the last of them still in `ppm.db-wal`
    /// (as after a crash), `account.key`, and one vault file.
    fn ts_home(version: i64) -> tempfile::TempDir {
        let schema = SCHEMAS.iter().find(|(v, _)| *v == version).unwrap().1;
        let home = tempfile::tempdir().unwrap();
        let build = tempfile::tempdir().unwrap();
        let db = build.path().join("ppm.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(schema).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA user_version={version}; PRAGMA journal_mode=WAL;
             INSERT INTO projects(path,name,color,sort_order,settings) VALUES('/work/alpha','alpha','#3b82f6',0,'{{}}');
             INSERT INTO config(key,value) VALUES('port','3210');
             INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,last_known_title)
               VALUES('s-1','alpha','/work/alpha','claude','Old title');
             INSERT INTO session_titles(session_id,title) VALUES('s-1','First chat');"
        ))
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;").unwrap();
        conn.execute("INSERT INTO projects(path,name,sort_order) VALUES('/work/beta','beta',1)", []).unwrap();
        // Copied while the writer is open: `beta` lives only in the WAL.
        fs::copy(&db, home.path().join("ppm.db")).unwrap();
        fs::copy(build.path().join("ppm.db-wal"), home.path().join("ppm.db-wal")).unwrap();
        drop(conn);
        fs::write(home.path().join("account.key"), "ab".repeat(32)).unwrap();
        fs::create_dir_all(home.path().join("vault-files")).unwrap();
        fs::write(home.path().join("vault-files").join(VAULT_FILE), b"sealed bytes").unwrap();
        home
    }

    fn snapshot(home: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<_> = fs::read_dir(home)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), fs::read(&p).unwrap()))
            .collect();
        out.sort();
        out
    }

    fn names(home: &Path) -> Vec<String> {
        let mut out: Vec<_> = fs::read_dir(home).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        out.sort();
        out
    }

    #[test]
    fn ts_databases_of_v88_v89_and_v90_are_imported_from_a_copy_and_kept_byte_for_byte_as_backups() {
        for (version, _) in SCHEMAS {
            let home = ts_home(version);
            let h = home.path();
            let original = fs::read(h.join("ppm.db")).unwrap();
            let original_wal = fs::read(h.join("ppm.db-wal")).unwrap();

            let Adopted::Imported { ts_schema, backup, report } = adopt(h, "ppm-rs.db", &not_running).unwrap() else {
                panic!("v{version}: expected an import");
            };
            assert_eq!(ts_schema, version);
            let date = chrono::Utc::now().format("%Y%m%d").to_string();
            assert_eq!(backup, format!("ppm.db.bak-v{version}-{date}"));
            assert_eq!(report.counts.get("projects"), Some(&2), "v{version}: {report:?}");

            // TS's files: renamed, never written.
            assert!(!h.join("ppm.db").exists() && !h.join("ppm.db-wal").exists());
            assert_eq!(fs::read(h.join(&backup)).unwrap(), original, "v{version}");
            assert_eq!(fs::read(h.join(format!("{backup}-wal"))).unwrap(), original_wal, "v{version}");
            // The backup pair is still a database SQLite reads whole, WAL included.
            let back = Connection::open_with_flags(h.join(&backup), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let n: i64 = back.query_row("SELECT count(*) FROM projects", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 2);
            drop(back);

            // The new database holds the data, the WAL-only row included.
            let db = Connection::open(h.join("ppm-rs.db")).unwrap();
            let projects: Vec<String> = db
                .prepare("SELECT name FROM projects ORDER BY sort_order")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert_eq!(projects, ["alpha", "beta"], "v{version}");
            let title: String = db.query_row("SELECT title FROM chat_sessions WHERE id='s-1'", [], |r| r.get(0)).unwrap();
            assert_eq!(title, "First chat");
            let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode, "delete");
            drop(db);

            // The vault: TS's folder kept as its backup, the new one shares the same files.
            let vb = format!("vault-files.bak-v{version}-{date}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let a = fs::metadata(h.join("vault-files").join(VAULT_FILE)).unwrap();
                let b = fs::metadata(h.join(&vb).join(VAULT_FILE)).unwrap();
                assert_eq!(a.ino(), b.ino(), "a hard link, not a copy");
            }
            let rec = read_record(&h.join("ppm-rs.db.ts-adopt.json")).unwrap().unwrap();
            assert_eq!((rec.state.as_str(), rec.ts_schema, rec.vault_backup.as_deref()), ("done", version, Some(vb.as_str())));
            // Nothing staged is left, and a second start does nothing.
            assert!(!names(h).iter().any(|n| n.contains(".importing-")), "{:?}", names(h));
            assert!(matches!(adopt(h, "ppm-rs.db", &not_running).unwrap(), Adopted::Nothing));
        }
    }

    /// ppm/262: anything but `ppm start` (a CLI command, any database open) in a folder 0.27's data has not left yet
    /// refuses, says to run `ppm start`, and changes nothing on disk: no import, no empty database, no lock file.
    #[test]
    fn anything_but_ppm_start_refuses_an_unadopted_folder_and_changes_nothing() {
        let home = ts_home(90);
        let h = home.path();
        let before = snapshot(h);
        let before_names = names(h);
        let err = refuse_in(h, "ppm-rs.db").unwrap_err().to_string();
        assert!(err.contains("run `ppm start` to move your 0.27 data") && err.contains("Nothing was changed"), "{err}");
        assert_eq!(snapshot(h), before, "every file byte for byte");
        assert_eq!(names(h), before_names, "no ppm-rs.db, no lock, no backup");

        // `ppm start` imports; after that nothing is refused.
        assert!(matches!(adopt(h, "ppm-rs.db", &not_running).unwrap(), Adopted::Imported { .. }));
        refuse_in(h, "ppm-rs.db").unwrap();
        // A ppm-rs-only folder, or one with no 0.27 data, is never refused.
        let empty = tempfile::tempdir().unwrap();
        refuse_in(empty.path(), "ppm-rs.db").unwrap();
    }

    /// 0.27 still running blocks `ppm start`'s import and every other command alike, before anything is written.
    #[test]
    fn a_running_027_blocks_the_import_and_every_other_command() {
        let home = ts_home(90);
        let h = home.path();
        let before = snapshot(h);
        let running = |_: &Path| Some("PPM 0.27's server is still running (PID 42)".to_owned());
        assert!(adopt(h, "ppm-rs.db", &running).unwrap_err().to_string().contains("PID 42"));
        assert!(refuse_in(h, "ppm-rs.db").unwrap_err().to_string().contains("run `ppm start`"));
        assert_eq!(snapshot(h), before);
    }

    /// An existing ppm-rs.db is never overwritten: beside TS's database both `ppm start` and every other command stop,
    /// and its bytes are unchanged.
    #[test]
    fn an_existing_ppm_rs_db_is_never_overwritten() {
        let home = ts_home(90);
        let h = home.path();
        fs::write(h.join("ppm-rs.db"), b"this build's own database").unwrap();
        let before = snapshot(h);
        assert!(adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string().contains("both ppm.db"));
        assert!(refuse_in(h, "ppm-rs.db").unwrap_err().to_string().contains("both ppm.db"));
        assert_eq!(fs::read(h.join("ppm-rs.db")).unwrap(), b"this build's own database");
        assert_eq!(snapshot(h), before);
    }

    #[test]
    fn a_failed_import_changes_nothing_and_leaves_no_database_behind() {
        let home = ts_home(90);
        let h = home.path();
        // A vault attachment whose file is gone fails the vault family's check, after the rows are written.
        {
            let c = Connection::open(h.join("ppm.db")).unwrap();
            c.execute_batch(
                "INSERT INTO vault_items(id,tier,name,kind,ciphertext,nonce,created_at,updated_at) VALUES('i1','secure','n','note',x'00',x'00',1,1);
                 INSERT INTO vault_attachments VALUES('a1','i1','secure','l','text/plain',1,'ffffffffffffffffffffffffffffffff',x'00',x'00',1,1);",
            )
            .unwrap();
        }
        // Opening it to seed the failure wrote it; what matters is what the adoption does from here.
        let before = snapshot(h);
        let before_names = names(h);
        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(snapshot(h).into_iter().filter(|(n, _)| !n.ends_with(".adopt.lock")).collect::<Vec<_>>(), before);
        let after: Vec<_> = names(h).into_iter().filter(|n| !n.ends_with(".adopt.lock")).collect();
        assert_eq!(after, before_names, "no ppm-rs.db, no stage folder, no record");
        assert!(h.join("vault-files").join(VAULT_FILE).exists());
    }

    #[test]
    fn a_write_to_ts_database_during_the_import_stops_it_before_the_commit_point() {
        let home = ts_home(90);
        let h = home.path();
        let before_names = names(h);
        BEFORE_COMMIT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|home: &Path| {
                // What a 0.27 CLI does with no server running: write straight into its database.
                let c = Connection::open(home.join("ppm.db")).unwrap();
                c.execute_batch("PRAGMA wal_autocheckpoint=0;").unwrap();
                c.execute("INSERT INTO projects(path,name,sort_order) VALUES('/work/gamma','gamma',2)", []).unwrap();
                std::mem::forget(c); // keep the WAL as 0.27 would while it runs
            }))
        });
        let err = adopt(h, "ppm-rs.db", &not_running);
        BEFORE_COMMIT.with(|hook| *hook.borrow_mut() = None);
        let err = err.unwrap_err().to_string();
        assert!(err.contains("changed during the import") && err.contains("nothing was changed"), "{err}");
        let after: Vec<_> = names(h).into_iter().filter(|n| !n.ends_with(".adopt.lock") && !n.ends_with("-shm")).collect();
        let before: Vec<_> = before_names.into_iter().filter(|n| !n.ends_with("-shm")).collect();
        assert_eq!(after, before, "no ppm-rs.db, no stage folder, no record, nothing renamed");
        let c = Connection::open_with_flags(h.join("ppm.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM projects", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3, "TS's write is still in its own database");
    }

    #[test]
    fn a_test_run_never_takes_over_the_users_real_ppm_folder() {
        // Reads only: nothing under the real home is created, opened or renamed.
        let homes = account_homes();
        assert!(!homes.is_empty());
        for h in &homes {
            let real = h.join(".ppm");
            assert!(is_users_real_ppm(&real), "{}", real.display());
            let err = refuse_real_folder_under_test(&real).unwrap_err().to_string();
            assert!(err.contains("real PPM folder") && err.contains("cargo test"), "{err}");
        }
        assert_eq!(test_harness_marker(), Some("cargo test"));
        let scratch = tempfile::tempdir().unwrap();
        let dot = scratch.path().join(".ppm");
        assert!(!is_users_real_ppm(&dot));
        assert!(refuse_real_folder_under_test(&dot).is_ok());
    }

    /// A scratch `$HOME` is never the user's real home on unix, so a test that puts PPM in `$HOME/.ppm` there runs even
    /// with a binary still in cargo's target folder; the account's own `~/.ppm` stays refused. Reads only.
    #[test]
    fn the_real_home_is_the_accounts_not_a_scratch_home() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch_home = scratch.path().to_path_buf();
        #[cfg(unix)]
        {
            let real = system_home().expect("the account has a home");
            assert!(real.is_absolute(), "{}", real.display());
            let homes = account_homes_from(Some(real.clone()), vec![scratch_home.clone()]);
            assert_eq!(homes, vec![real.clone()], "a scratch $HOME is not looked at");
            assert!(!is_real_ppm_in(&scratch_home.join(".ppm"), &homes));
            assert!(is_real_ppm_in(&real.join(".ppm"), &homes));
            assert_eq!(account_homes(), vec![real], "whatever $HOME says");
        }
        // No lookup (Windows, or a failed one): the environment's home.
        let homes = account_homes_from(None, vec![scratch_home.clone()]);
        assert!(is_real_ppm_in(&scratch_home.join(".ppm"), &homes));
    }

    #[test]
    fn a_binary_run_from_cargos_target_folder_is_a_test_run_and_an_installed_copy_is_not() {
        let t = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(t.path()).unwrap();
        let mk = |dir: &Path, file: &str| {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(file), "x").unwrap();
        };
        // A checkout's own `target` (cargo writes CACHEDIR.TAG and .rustc_info.json there).
        let target = root.join("ppm-rs/target");
        mk(&target, "CACHEDIR.TAG");
        assert!(exe_in_cargo_build(&target.join("release/ppm-server"), &[]));
        // A CARGO_TARGET_DIR of any name: cargo leaves .rustc_info.json at its root.
        let gate = root.join(".cache/ppm-rs-gate-target");
        mk(&gate, ".rustc_info.json");
        assert!(exe_in_cargo_build(&gate.join("debug/ppm-server"), &[]));
        // Named outright, even before cargo wrote anything there.
        let shared = root.join(".cache/ppm-rs-target");
        assert!(exe_in_cargo_build(&shared.join("debug/ppm-server"), &[shared.clone()]));

        // Copies: the release folder the service runs, an npm package, a staged kit, a folder merely called `target`.
        let named = [shared.clone()];
        for exe in [
            ".local/share/ppm-rs-release/3e38920c/ppm-server",
            ".bun/install/global/node_modules/@hienlh/ppm-linux-x64/bin/ppm",
            "lib/node_modules/@hienlh/ppm-linux-x64/bin/ppm",
            ".cache/ppm-stage-3e38920c.x/release/ppm-server",
            "work/target/ppm-server",
        ] {
            assert!(!exe_in_cargo_build(&root.join(exe), &named), "{exe}");
        }
    }

    #[test]
    fn too_old_a_ts_database_or_a_running_027_is_refused_before_anything_is_written() {
        let home = ts_home(88);
        let h = home.path();
        Connection::open(h.join("ppm.db")).unwrap().execute_batch("PRAGMA user_version=87").unwrap();
        let before = snapshot(h);
        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        assert!(err.contains("v87") && err.contains("0.26.52"), "{err}");
        assert_eq!(snapshot(h).into_iter().filter(|(n, _)| !n.ends_with(".adopt.lock")).collect::<Vec<_>>(), before);
        assert!(!h.join("ppm-rs.db").exists());

        let home = ts_home(90);
        let h = home.path();
        let before = snapshot(h);
        let err = adopt(h, "ppm-rs.db", &|_| Some("PPM 0.27's server is still running (PID 42)".into())).unwrap_err();
        assert!(err.to_string().contains("PID 42"), "{err}");
        assert_eq!(snapshot(h), before, "refused before even the lock file");
    }

    #[test]
    fn a_crash_after_the_commit_point_is_finished_and_a_return_to_027_is_refused() {
        let home = ts_home(89);
        let h = home.path();
        let Adopted::Imported { backup, .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        // Put the folder back as a crash right after the database was published leaves it: TS's files unrenamed
        // (a rename keeps their size and time), the record still `publishing`.
        for s in ["", "-wal"] {
            fs::rename(h.join(format!("{backup}{s}")), h.join(format!("ppm.db{s}"))).unwrap();
        }
        let rec_path = h.join("ppm-rs.db.ts-adopt.json");
        let mut rec = read_record(&rec_path).unwrap().unwrap();
        rec.state = "publishing".into();
        write_record(&rec_path, &rec).unwrap();
        let Adopted::Finished { backup: again } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        assert_eq!(again, backup);
        assert!(!h.join("ppm.db").exists() && h.join(&backup).exists());
        assert_eq!(read_record(&rec_path).unwrap().unwrap().state, "done");

        // Going back to 0.27 (the backup renamed back with its WAL, as the guide does) and upgrading again: both
        // databases, so it stops and says so.
        for s in ["", "-wal"] {
            fs::rename(h.join(format!("{backup}{s}")), h.join(format!("ppm.db{s}"))).unwrap();
        }
        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        // 0.27 never ran in between: its database is the one imported, and this version's holds the newer data.
        assert!(err.contains("both ppm.db") && err.contains("ppm-rs.db holds your newest data"), "{err}");
        assert!(h.join("ppm.db").exists() && h.join("ppm-rs.db").exists());
        // Moving this version's database aside instead imports 0.27's again, and keeps what was moved aside.
        fs::rename(h.join("ppm-rs.db"), h.join("ppm-rs.db.old")).unwrap();
        fs::rename(h.join("vault-files"), h.join("vault-files.rs-old")).unwrap();
        fs::rename(h.join(rec.vault_backup.as_ref().unwrap()), h.join("vault-files")).unwrap();
        let Adopted::Imported { backup: second, .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        assert!(h.join(&second).exists() && h.join("ppm-rs.db").exists() && h.join("ppm-rs.db.old").exists());
    }

    /// A folder after: upgrade (0.27's data imported), the way back to 0.27 done WITHOUT moving this build's database
    /// aside (0.27's database and vault renamed back from their backups, `ppm-rs.db` left where it is). Returns the
    /// backup name the first import used.
    fn back_on_027_with_rs_db_kept(h: &Path) -> String {
        let Adopted::Imported { backup, .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!("first import") };
        let rec = read_record(&h.join("ppm-rs.db.ts-adopt.json")).unwrap().unwrap();
        for s in ["", "-wal"] {
            if exists(&h.join(format!("{backup}{s}"))) {
                fs::rename(h.join(format!("{backup}{s}")), h.join(format!("ppm.db{s}"))).unwrap();
            }
        }
        fs::rename(h.join("vault-files"), h.join("vault-files.after-0.28")).unwrap();
        fs::rename(h.join(rec.vault_backup.as_ref().unwrap()), h.join("vault-files")).unwrap();
        backup
    }

    /// What PPM 0.27 does to its database once it runs again: writes into it (here a new project, through the WAL).
    fn run_027_once(h: &Path) {
        // A different modification time even on a file system that keeps whole seconds.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let c = Connection::open(h.join("ppm.db")).unwrap();
        c.execute("INSERT INTO projects(path,name,sort_order) VALUES('/work/made-in-027','made-in-027',9)", []).unwrap();
    }

    /// ppm/462: going back to 0.27 without moving `ppm-rs.db` aside, then pressing Upgrade again, leaves both databases.
    /// Which one holds the newer data is read from the adoption record's fingerprint of 0.27's database, never guessed:
    /// 0.27 having written since the import, its database is the newer; renamed back untouched, it is the one already
    /// imported; with no finished record, nothing tells. Reading changes no file.
    #[test]
    fn both_databases_after_going_back_to_027_are_told_apart_by_the_adoption_fingerprint() {
        // Not both there: no conflict.
        let home = ts_home(90);
        let h = home.path();
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), None, "only 0.27's database");
        let Adopted::Imported { .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), None, "only this build's database");

        // Back on 0.27 with ppm-rs.db kept, 0.27 not run yet: ppm.db is the very file imported.
        let home = ts_home(90);
        let h = home.path();
        back_on_027_with_rs_db_kept(h);
        let before = snapshot(h);
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), Some(Conflict::TsUnchangedSinceImport));
        assert_eq!(snapshot(h), before, "reading changes nothing");

        // 0.27 ran and wrote: its database is the newer.
        run_027_once(h);
        let before = snapshot(h);
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), Some(Conflict::TsChangedSinceImport));
        assert_eq!(snapshot(h), before, "reading changes nothing");

        // Both databases and no adoption record: nothing tells which is newer.
        fs::remove_file(h.join("ppm-rs.db.ts-adopt.json")).unwrap();
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), Some(Conflict::Unknown));
        // A record of an adoption still to finish is not this conflict: `adopt` finishes it.
        let home = ts_home(89);
        let h = home.path();
        let Adopted::Imported { backup, .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        for s in ["", "-wal"] {
            fs::rename(h.join(format!("{backup}{s}")), h.join(format!("ppm.db{s}"))).unwrap();
        }
        let rec_path = h.join("ppm-rs.db.ts-adopt.json");
        let mut rec = read_record(&rec_path).unwrap().unwrap();
        rec.state = "publishing".into();
        write_record(&rec_path, &rec).unwrap();
        assert_eq!(conflict_in(h, "ppm-rs.db").unwrap(), None);
    }

    fn today() -> String {
        chrono::Utc::now().format("%Y%m%d").to_string()
    }

    /// ppm/462, the e2e's case: back on 0.27 with `ppm-rs.db` kept, 0.27 used, Upgrade pressed again. `ppm start` and the
    /// supervisor refuse with what happened, that 0.27's database holds the newest data, and this shell's exact commands
    /// to move this version's database aside with its `-wal`/`-shm` under a name nothing uses. Refusing changes no file,
    /// and doing what it says imports 0.27's data, the project made in 0.27 included.
    #[test]
    fn the_refusal_after_using_027_again_says_its_data_is_newest_and_how_to_import_it_again() {
        let home = ts_home(90);
        let h = home.path();
        back_on_027_with_rs_db_kept(h);
        run_027_once(h);
        // A name taken earlier the same day is not reused, even when only its -wal is left.
        let date = today();
        fs::write(h.join(format!("ppm-rs.db.set-aside-{date}-wal")), b"an earlier one").unwrap();
        let before = snapshot(h);
        let unlocked = |names: Vec<String>| names.into_iter().filter(|n| !n.ends_with(".adopt.lock")).collect::<Vec<_>>();
        let before_names = unlocked(names(h));

        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        assert_eq!(refuse_in(h, "ppm-rs.db").unwrap_err().to_string(), err, "every command says the same");
        let imported_on = chrono::Utc::now().format("%Y-%m-%d").to_string();
        for want in [
            "both ppm.db (PPM 0.27's data) and ppm-rs.db (this version's) are in",
            "after going back to PPM 0.27 without moving ppm-rs.db aside",
            "PPM stays stopped until one of the two is moved aside; nothing was changed",
            &format!("ppm.db holds your newest data: PPM 0.27 has written to it since this version imported it on {imported_on}"),
            "To keep this version's data instead, move ppm.db aside",
            "docs/upgrade-from-0.27.md",
        ] {
            assert!(err.contains(want), "missing {want:?} in:\n{err}");
        }
        let aside = format!("ppm-rs.db.set-aside-{date}-2");
        if cfg!(windows) {
            assert!(err.contains(&format!("\"ppm-rs.db$s\" \"{aside}$s\"")), "{err}");
        } else {
            let lines: Vec<&str> = err.lines().map(str::trim).collect();
            let cd = format!("cd '{}'", h.display());
            let commands = [
                cd.as_str(),
                &format!("mv ppm-rs.db {aside}"),
                &format!("[ -e ppm-rs.db-wal ] && mv ppm-rs.db-wal {aside}-wal"),
                &format!("[ -e ppm-rs.db-shm ] && mv ppm-rs.db-shm {aside}-shm"),
                "ppm start",
            ];
            let at = lines.iter().position(|l| *l == commands[0]).unwrap_or_else(|| panic!("no cd line in:\n{err}"));
            assert_eq!(&lines[at..at + commands.len()], &commands[..], "the commands, in order, one per line:\n{err}");
        }
        assert_eq!(snapshot(h), before, "refusing changes no file");
        assert_eq!(unlocked(names(h)), before_names, "no file added, renamed or removed");

        // Doing what it says: the next start imports 0.27's data, with what was made in 0.27.
        for s in ["", "-wal", "-shm"] {
            if exists(&h.join(format!("ppm-rs.db{s}"))) {
                fs::rename(h.join(format!("ppm-rs.db{s}")), h.join(format!("{aside}{s}"))).unwrap();
            }
        }
        let Adopted::Imported { .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!("imported again") };
        let db = Connection::open_with_flags(h.join("ppm-rs.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let made: i64 = db.query_row("SELECT count(*) FROM projects WHERE name='made-in-027'", [], |r| r.get(0)).unwrap();
        assert_eq!(made, 1);
        assert!(h.join(&aside).exists(), "this version's earlier database is kept");
    }

    /// Back on 0.27 with `ppm-rs.db` kept, but 0.27 never wrote: this version's database holds the newest data, and the
    /// refusal says to put `ppm.db` back under its own backup name and this version's vault folder back in place (the
    /// guide's way back swapped them). Doing so leaves the folder as the first upgrade did: nothing left to adopt.
    #[test]
    fn the_refusal_when_027_never_wrote_says_this_versions_data_is_newest_and_how_to_keep_it() {
        let home = ts_home(90);
        let h = home.path();
        let backup = back_on_027_with_rs_db_kept(h);
        let rec = read_record(&h.join("ppm-rs.db.ts-adopt.json")).unwrap().unwrap();
        let vb = rec.vault_backup.clone().unwrap();
        let before = snapshot(h);
        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        assert!(err.contains("ppm-rs.db holds your newest data: ppm.db is the very file this version imported"), "{err}");
        assert!(err.contains("To import 0.27's ppm.db again instead, move ppm-rs.db aside"), "{err}");
        if !cfg!(windows) {
            let lines: Vec<&str> = err.lines().map(str::trim).collect();
            for want in [
                format!("mv ppm.db {backup}"),
                format!("[ -e ppm.db-wal ] && mv ppm.db-wal {backup}-wal"),
                format!("mv vault-files {vb}"),
                "mv vault-files.after-0.28 vault-files".to_owned(),
                "ppm start".to_owned(),
            ] {
                assert!(lines.contains(&want.as_str()), "missing {want:?} in:\n{err}");
            }
        }
        assert_eq!(snapshot(h), before, "refusing changes no file");

        // Doing what it says.
        for s in ["", "-wal", "-shm"] {
            if exists(&h.join(format!("ppm.db{s}"))) {
                fs::rename(h.join(format!("ppm.db{s}")), h.join(format!("{backup}{s}"))).unwrap();
            }
        }
        fs::rename(h.join("vault-files"), h.join(&vb)).unwrap();
        fs::rename(h.join("vault-files.after-0.28"), h.join("vault-files")).unwrap();
        assert!(matches!(adopt(h, "ppm-rs.db", &not_running).unwrap(), Adopted::Nothing));
        refuse_in(h, "ppm-rs.db").unwrap();
    }

    /// Both databases and no adoption record: the refusal says nothing tells which is newer, and still gives both ways.
    #[test]
    fn the_refusal_with_no_adoption_record_does_not_guess() {
        let home = ts_home(90);
        let h = home.path();
        fs::write(h.join("ppm-rs.db"), b"this build's own database").unwrap();
        let err = adopt(h, "ppm-rs.db", &not_running).unwrap_err().to_string();
        assert!(err.contains("Nothing tells which of the two is newer"), "{err}");
        assert!(err.contains("If you used PPM 0.27 last") && err.contains("To keep this version's data instead"), "{err}");
        assert!(!err.contains("holds your newest data"), "{err}");
    }

    /// The commands are this machine's shell's: PowerShell on Windows, sh elsewhere, each quoting the folder for itself.
    #[test]
    fn the_refusal_gives_powershell_commands_on_windows_and_sh_elsewhere() {
        let home = Path::new("/home/o'neil/.ppm");
        let msg = |windows| both_present_message(home, "ppm-rs.db", "ppm.db", &Conflict::TsChangedSinceImport, None, windows);
        let date = today();
        let ps = msg(true);
        let ps_lines: Vec<&str> = ps.lines().map(str::trim).collect();
        assert!(ps_lines.contains(&"cd -LiteralPath '/home/o''neil/.ppm'"), "{ps}");
        let want = format!(
            "foreach ($s in '', '-wal', '-shm') {{ if (Test-Path -LiteralPath \"ppm-rs.db$s\") {{ Rename-Item -LiteralPath \"ppm-rs.db$s\" \"ppm-rs.db.set-aside-{date}$s\" }} }}"
        );
        assert!(ps_lines.contains(&want.as_str()), "{ps}");
        assert!(!ps.contains("mv ") && !ps.contains("[ -e"), "{ps}");
        let sh = msg(false);
        let sh_lines: Vec<&str> = sh.lines().map(str::trim).collect();
        assert!(sh_lines.contains(&r"cd '/home/o'\''neil/.ppm'"), "{sh}");
        assert!(sh_lines.contains(&format!("mv ppm-rs.db ppm-rs.db.set-aside-{date}").as_str()), "{sh}");
        assert!(sh_lines.contains(&"ppm start") && ps_lines.contains(&"ppm start"));
        assert!(!sh.contains("Rename-Item"), "{sh}");
    }

    /// Upgrade, the way back done without the database's `-wal`/`-shm`, upgrade again: the leftovers are set aside
    /// before the publish, never replayed into the new database, which holds 0.27's data whole (ppm/415).
    #[test]
    fn a_leftover_wal_of_a_moved_database_is_set_aside_not_replayed() {
        let home = ts_home(89);
        let h = home.path();
        let Adopted::Imported { backup, .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        let rec = read_record(&h.join("ppm-rs.db.ts-adopt.json")).unwrap().unwrap();
        // The way back by hand: 0.27's files back, this version's database moved aside but its WAL and SHM left.
        for s in ["", "-wal"] {
            if exists(&h.join(format!("{backup}{s}"))) {
                fs::rename(h.join(format!("{backup}{s}")), h.join(format!("ppm.db{s}"))).unwrap();
            }
        }
        fs::rename(h.join("ppm-rs.db"), h.join("ppm-rs.db.old")).unwrap();
        fs::write(h.join("ppm-rs.db-wal"), b"the WAL of the database moved away").unwrap();
        fs::write(h.join("ppm-rs.db-shm"), b"stale").unwrap();
        fs::rename(h.join("vault-files"), h.join("vault-files.rs-old")).unwrap();
        fs::rename(h.join(rec.vault_backup.as_ref().unwrap()), h.join("vault-files")).unwrap();

        let Adopted::Imported { .. } = adopt(h, "ppm-rs.db", &not_running).unwrap() else { panic!() };
        let orphans: Vec<String> = fs::read_dir(h)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("ppm-rs.db-wal.orphan-") || n.starts_with("ppm-rs.db-shm.orphan-"))
            .collect();
        assert_eq!(orphans.len(), 2, "both leftovers set aside: {orphans:?}");
        let wal_aside = orphans.iter().find(|n| n.starts_with("ppm-rs.db-wal.")).unwrap();
        assert_eq!(fs::read(h.join(wal_aside)).unwrap(), b"the WAL of the database moved away", "kept, not deleted");
        let db = Connection::open_with_flags(h.join("ppm-rs.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let check: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(check, "ok");
        let projects: i64 = db.query_row("SELECT count(*) FROM projects", [], |r| r.get(0)).unwrap();
        assert!(projects > 0, "0.27's projects are in the new database");
    }

    #[test]
    fn names_map_to_ts_and_a_profile_database_adopts_its_own_files() {
        assert_eq!(ts_db_name_for("ppm-rs.db").as_deref(), Some("ppm.db"));
        assert_eq!(ts_db_name_for("ppm-rs.dev.db").as_deref(), Some("ppm.dev.db"));
        assert_eq!(ts_db_name_for("ppm.dev.db"), None);
        assert_eq!(ts_db_name_for("query-audit.db"), None);
        let home = ts_home(90);
        let h = home.path();
        fs::rename(h.join("ppm.db"), h.join("ppm.dev.db")).unwrap();
        fs::rename(h.join("ppm.db-wal"), h.join("ppm.dev.db-wal")).unwrap();
        fs::rename(h.join("vault-files"), h.join("vault-files.dev")).unwrap();
        // The default profile has nothing to adopt; the dev profile adopts `ppm.dev.db` and `vault-files.dev`.
        assert!(matches!(adopt(h, "ppm-rs.db", &not_running).unwrap(), Adopted::Nothing));
        let Adopted::Imported { backup, .. } = adopt(h, "ppm-rs.dev.db", &not_running).unwrap() else { panic!() };
        assert!(backup.starts_with("ppm.dev.db.bak-v90-"));
        assert!(h.join("ppm-rs.dev.db").exists() && !h.join("ppm.dev.db").exists());
        assert!(h.join("vault-files.dev").join(VAULT_FILE).exists());
        assert!(names(h).iter().any(|n| n.starts_with("vault-files.dev.bak-v90-")));
    }
}

#[cfg(all(test, windows))]
mod held_file_tests {
    use super::files_not_held;

    #[test]
    fn a_file_another_handle_holds_is_named_and_a_free_one_passes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ppm.db"), "x").unwrap();
        let names = ["ppm.db".to_owned(), "ppm.db-wal".to_owned()];
        assert!(files_not_held(dir.path(), &names).is_ok());
        let held = std::fs::File::open(dir.path().join("ppm.db")).unwrap();
        assert!(files_not_held(dir.path(), &names).unwrap_err().to_string().contains("ppm.db is still open"));
        drop(held);
        assert!(files_not_held(dir.path(), &names).is_ok());
    }
}
