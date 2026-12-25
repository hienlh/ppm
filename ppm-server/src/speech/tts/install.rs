//! Installs a voice model (TS `tts-install.service.ts`; several models since ppm/177): every component it still lacks
//! (the sherpa-onnx library for this platform, the model's own files), each downloaded onto a `.part` file and kept only
//! if its SHA-256 matches ([`download_verified`](crate::speech::install::download_verified)) and unpacked into a staging
//! folder beside its target. Nothing replaces a working install until the staged files have read one word aloud; then
//! the folders, the license agreement and `installed.json` go in as one step that is undone whole on any failure
//! ([`super::txn`]).
//!
//! Each model's license is agreed to per model: an install without `acceptLicense` is refused before anything downloads,
//! and the agreement is written only once the install succeeded. Remove deletes one model (and only the components no
//! other installed model uses), or everything when asked by name or when Supertonic 3 is all there is.
use super::catalog::{self, Asset, FileAsset, ModelSpec};
use super::runner::{self, RunOptions};
use super::synth::Request;
use super::txn;
use serde::Serialize;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Job {
    pub model_id: String,
    /// `library`, `model` or `verify`.
    pub phase: &'static str,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub done: bool,
    pub error: Option<String>,
}

/// The install running or last finished in this server.
pub(crate) type JobSlot = Arc<Mutex<Option<Job>>>;

#[derive(Debug, PartialEq)]
pub(crate) enum Refused {
    /// The license was not accepted (TS `LicenseNotAcceptedError`).
    License(String),
    Other(String),
}
impl Refused {
    pub(crate) fn message(&self) -> &str {
        match self {
            Refused::License(m) | Refused::Other(m) => m,
        }
    }
}

/// Test seams: archives other than the pinned ones, and the speech process.
#[derive(Default, Clone)]
pub(crate) struct InstallOptions {
    pub platform: Option<&'static str>,
    pub lib_asset: Option<Asset>,
    pub model_asset: Option<Asset>,
    /// Files of a file-by-file component, by component id, in place of the catalog's (tests).
    pub files: Vec<(&'static str, Vec<FileAsset>)>,
    pub synth_command: Option<Vec<OsString>>,
    pub which: Option<fn(&str) -> bool>,
    pub faults: txn::Faults,
    /// The probe's free-memory check ([`runner::MemoryGate`]); the real one when `None`.
    pub memory_low: Option<fn(i64) -> bool>,
    /// Whether this CPU has VNNI ([`catalog::vnni_supported`] when `None`).
    pub vnni: Option<bool>,
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
}

/// The program the archives cannot be unpacked without, if this host lacks it. bsdtar (Windows 10+, macOS) reads bzip2
/// itself; GNU tar runs `bzip2`, which a minimal Linux install often does not have.
pub(crate) fn missing_archive_tool(platform: &str, which: fn(&str) -> bool) -> Option<&'static str> {
    if platform == "win32" || platform == "darwin" || which("bzip2") {
        None
    } else {
        Some("bzip2")
    }
}

/// The `tar` to unpack with. On Windows it is Windows' own `tar.exe` by full path: a GNU tar earlier on `PATH` (Git for
/// Windows puts one there) reads `C:\…` as a remote host named `C` and fails.
pub(crate) fn tar_command(platform: &str, system_root: Option<&str>) -> PathBuf {
    if platform == "win32" {
        let own = Path::new(system_root.unwrap_or("C:\\Windows")).join("System32").join("tar.exe");
        if own.exists() {
            return own;
        }
    }
    PathBuf::from("tar")
}

/// The agreements kept per model id, each `{ model, license, at }`. A file written before ppm/177 holds one agreement
/// at its top level: it was Supertonic 3's.
fn read_acceptances(home: &Path) -> serde_json::Map<String, Value> {
    let raw = std::fs::read_to_string(catalog::license_file(home)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
    if raw["license"].is_string() {
        let mut one = serde_json::Map::new();
        one.insert(catalog::MODEL_ID.into(), raw);
        return one;
    }
    raw.as_object().map(|m| m.iter().filter(|(_, v)| v["license"].is_string()).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

fn acceptance_of(home: &Path, id: &str) -> Value {
    read_acceptances(home).remove(id).unwrap_or(Value::Null)
}

/// The model ids `installed.json` lists, or `None` on an install made before it existed.
fn read_manifest(home: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(catalog::manifest_file(home)).ok()?;
    let v = serde_json::from_str::<Value>(&text).ok()?;
    Some(v["models"].as_array()?.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect())
}

fn components_complete(home: &Path, model: &ModelSpec) -> bool {
    model.components.iter().all(|c| catalog::component_complete(c, &catalog::component_dir(home, c)))
}

/// The models that can read now: listed in `installed.json` (or, on an install from before it, simply present) with
/// every component in place.
pub(crate) fn installed_models(home: &Path) -> Vec<&'static ModelSpec> {
    installed_in(home, catalog::MODELS)
}

fn installed_in(home: &Path, models: &[&'static ModelSpec]) -> Vec<&'static ModelSpec> {
    let listed = read_manifest(home);
    models
        .iter()
        .copied()
        .filter(|m| listed.as_ref().is_none_or(|l| l.iter().any(|id| id == m.id)))
        .filter(|m| components_complete(home, m))
        .collect()
}

/// Whether any model can read on this host.
pub(crate) fn installed(home: &Path) -> bool {
    catalog::lib_asset_for(crate::speech::catalog::current_platform(), crate::speech::catalog::current_arch()).is_some() && !installed_models(home).is_empty()
}

/// What installing `model` would still download here.
fn download_bytes(home: &Path, model: &ModelSpec, platform: &str, arch: &str) -> u64 {
    model
        .components
        .iter()
        .filter(|c| !catalog::component_complete(c, &catalog::component_dir(home, c)))
        .map(|c| match catalog::component_files(c) {
            Some(files) => files.iter().map(|f| f.bytes).sum(),
            None => catalog::component_asset(c, platform, arch).map_or(0, |a| a.bytes),
        })
        .sum()
}

fn license_view(m: &ModelSpec) -> Value {
    json!({"id": m.license.id, "name": m.license.name, "url": m.license.url})
}

/// Why `model` is not installed on this CPU, if it is not ([`ModelSpec::needs_vnni`]).
fn cpu_refusal(model: &'static ModelSpec, vnni: bool) -> Option<String> {
    (model.needs_vnni && !vnni).then(|| format!("{} needs a CPU with AVX-VNNI or AVX-512 VNNI, which this computer does not have; install {} instead", model.name, catalog::for_cpu(model, false).name))
}

/// TS `getTtsStatus`. Its fields describe one model: the one replies read with before any language is known
/// ([`super::choice::default_reads`]), or the chosen one when none is installed. `models` lists every model and `reads`
/// says which reads (ppm/177). `vnni`: whether this CPU has it ([`catalog::vnni_supported`]).
pub(crate) fn status(home: &Path, slot: &JobSlot, platform: &str, arch: &str, settings: &Value, vnni: bool) -> Value {
    let lib = catalog::lib_asset_for(platform, arch);
    let installed = installed_models(home);
    let reads = super::choice::default_reads(settings, &installed, vnni);
    let shown = reads.map_or_else(|| super::choice::chosen_model(settings), |r| r.model);
    let models: Vec<Value> = catalog::MODELS
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "name": m.name,
                // Speed and quality apply to the Supertonic engine's models only.
                "engine": m.engine,
                "langs": m.langs,
                "voices": m.voices,
                "defaultVoice": m.default_voice,
                "sampleRate": m.sample_rate,
                "license": {"id": m.license.id, "name": m.license.name, "url": m.license.url, "kind": m.license.kind, "notice": m.license.notice, "caveats": m.license.caveats, "restrictions": m.license.restrictions},
                "installed": lib.is_some() && installed.contains(m),
                "downloadBytes": download_bytes(home, m, platform, arch),
                "cpuNote": m.cpu_note,
                // False only for a model this CPU cannot run: Install is refused and it is never read with.
                "int8Supported": !m.needs_vnni || vnni,
            })
        })
        .collect();
    json!({
        "supported": lib.is_some(),
        // Whether a reply can be read at all: an installed model this CPU cannot run (int8 without VNNI) does not count.
        "installed": lib.is_some() && reads.is_some(),
        "modelId": shown.id,
        "downloadBytes": download_bytes(home, shown, platform, arch),
        "license": license_view(shown),
        "licenseAccepted": acceptance_of(home, shown.id),
        "job": slot.lock().unwrap().clone(),
        "missingTool": missing_archive_tool(platform, on_path),
        "voices": shown.voices,
        "restrictions": shown.license.restrictions,
        "models": models,
        "reads": reads.map(|r| r.view()),
    })
}

/// What an install transaction may touch: every catalog component's folder and the two metadata files (and, for a
/// model the tests make up, its own components; a catalog model's are all in [`catalog::COMPONENT_IDS`]).
fn txn_scope(home: &Path, model: Option<&ModelSpec>) -> txn::Scope {
    let ids = catalog::COMPONENT_IDS.iter().chain(model.map_or(&[][..], |m| m.components));
    let dirs: Vec<PathBuf> = ids.map(|id| catalog::component_dir(home, id)).collect();
    txn::Scope::new(&catalog::tts_dir(home), &dirs, &[catalog::license_file(home), catalog::manifest_file(home)])
}

/// `path` under the voice folder with no symbolic link on the way ([`txn::checked`]), before anything is created, downloaded,
/// probed or removed there.
fn safe(home: &Path, path: &Path) -> Result<PathBuf, String> {
    txn::checked(&catalog::tts_dir(home), path).map_err(|e| format!("The voice folder cannot be used: {e}"))
}

fn recover(home: &Path) -> Result<Option<&'static str>, String> {
    txn::recover(&catalog::tts_dir(home), &catalog::txn_file(home), &txn_scope(home, None))
}

/// At server start: finishes or undoes an install a crash interrupted ([`txn::recover`]).
pub(crate) fn recover_at_start(home: &Path) {
    match recover(home) {
        Ok(None) => {}
        Ok(Some(done)) => plog!(Warn, "tts", "", "an interrupted voice model install was found at start: {done}"),
        Err(e) => plog!(Error, "tts", "", "an interrupted voice model install could not be dealt with: {e}"),
    }
}

/// Before an install or a removal: an interrupted install is finished or undone first (tried again each time), and while
/// it cannot be, nothing else changes the voice folder.
fn settle_interrupted(home: &Path) -> Result<(), String> {
    if !txn::unresolved(&catalog::txn_file(home)) {
        return Ok(());
    }
    let every: Vec<&'static str> = catalog::MODELS.iter().flat_map(|m| m.components.iter().copied()).collect();
    let done = super::lease::unless_leased(&every, || recover(home)).map_err(|_| "A reply is being read aloud; try again in a moment".to_string())?;
    match done {
        Ok(_) => Ok(()),
        Err(e) => {
            plog!(Error, "tts", "", "{e}");
            Err("An earlier voice model install was interrupted and could not be finished or undone; see the PPM log".into())
        }
    }
}

async fn extract(tar: &Path, archive: &Path, dest: &Path) -> Result<(), String> {
    let out = tokio::process::Command::new(tar)
        .arg("-xjf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("could not run tar: {e}"))?;
    if !out.status.success() {
        let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let stderr: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect();
        return Err(format!("could not unpack {name} (tar exit {}): {stderr}", out.status.code().unwrap_or(-1)));
    }
    Ok(())
}

fn set_job(slot: &JobSlot, f: impl FnOnce(&mut Job)) {
    if let Some(job) = slot.lock().unwrap().as_mut() {
        f(job);
    }
}

/// Downloads `asset`, unpacks it into a fresh staging folder and returns the folder the archive's root became. Refuses
/// an archive whose root is not the one pinned.
async fn fetch_and_unpack(home: &Path, asset: &Asset, staging: &Path, slot: &JobSlot, tar: &Path) -> Result<PathBuf, String> {
    let tmp = safe(home, &catalog::tmp_dir(home))?;
    safe(home, staging)?;
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let archive = tmp.join(&asset.file);
    let total = asset.bytes;
    set_job(slot, |j| {
        j.received_bytes = 0;
        j.total_bytes = total;
    });
    let result = async {
        let progress = slot.clone();
        crate::speech::install::download_verified(&asset.url, &archive, &asset.sha256, move |received, t| {
            set_job(&progress, |j| {
                j.received_bytes = received;
                j.total_bytes = if t > 0 { t } else { total };
            })
        })
        .await?;
        clear_dir(staging)?;
        std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
        extract(tar, &archive, staging).await?;
        let entries: Vec<String> = std::fs::read_dir(staging)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        if entries != [asset.root.clone()] {
            return Err(format!("unexpected archive layout in {}", asset.file));
        }
        Ok(staging.join(&asset.root))
    }
    .await;
    let _ = std::fs::remove_file(&archive);
    result
}

/// Where a component comes from: an archive (and which of its folders is kept), or files fetched one by one.
enum Source {
    Archive { asset: Asset, keep: Option<&'static str> },
    Files(Vec<FileAsset>),
}

/// Removes a leftover folder before it is filled again: one that cannot be removed would mix stale files into the new
/// one, so that is an error (a folder already gone is not).
fn clear_dir(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not clear {}: {e}", dir.display())),
        _ => Ok(()),
    }
}

/// A component this install downloads: its id, where it goes and what to fetch.
struct Missing {
    id: &'static str,
    target: PathBuf,
    source: Source,
}

/// Fetches each file into `stage` (made afresh), checking its SHA-256 and size; progress counts the files together.
async fn fetch_files(home: &Path, files: &[FileAsset], stage: &Path, slot: &JobSlot) -> Result<(), String> {
    safe(home, stage)?;
    clear_dir(stage)?;
    std::fs::create_dir_all(stage).map_err(|e| e.to_string())?;
    let total: u64 = files.iter().map(|f| f.bytes).sum();
    set_job(slot, |j| {
        j.received_bytes = 0;
        j.total_bytes = total;
    });
    let mut done = 0u64;
    for f in files {
        let dest = stage.join(&f.name);
        let progress = slot.clone();
        crate::speech::install::download_verified(&f.url, &dest, &f.sha256, move |received, _| set_job(&progress, |j| j.received_bytes = done + received)).await?;
        let got = std::fs::metadata(&dest).map_err(|e| e.to_string())?.len();
        if got != f.bytes {
            return Err(format!("{} is {got} bytes, expected {}", f.name, f.bytes));
        }
        done += f.bytes;
    }
    Ok(())
}

fn staged(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.new", target.display()))
}

fn unpack_dir(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.new-unpack", target.display()))
}

/// The probe that reads one word with `model`, its components taken from `dir_of` (staged or installed).
fn probe_request(model: &ModelSpec, dir_of: &dyn Fn(&str) -> PathBuf, out: PathBuf) -> Request {
    let mut req = Request::for_model(model, dir_of, super::synth::Reading { text: "OK.", lang: "en", sid: model.default_voice, speed: 1.0, steps: 2, out_path: out, stream: false });
    if model.engine == catalog::Engine::Supertonic {
        req.num_threads = 2;
    }
    req
}

/// `installed.json` and the license agreements after `model` is installed with `acceptance`.
fn metadata_after_install(home: &Path, model: &ModelSpec, acceptance: Value) -> Vec<txn::FileWrite> {
    let mut models: Vec<String> = installed_models(home).iter().map(|m| m.id.to_owned()).collect();
    if !models.iter().any(|m| m == model.id) {
        models.push(model.id.to_owned());
    }
    let mut accepted = read_acceptances(home);
    accepted.insert(model.id.into(), acceptance);
    vec![
        txn::FileWrite { path: catalog::license_file(home), bytes: Value::Object(accepted).to_string().into_bytes() },
        txn::FileWrite { path: catalog::manifest_file(home), bytes: json!({"models": models}).to_string().into_bytes() },
    ]
}

async fn run_install(home: &Path, model: &'static ModelSpec, missing: &[Missing], acceptance: Value, slot: &JobSlot, opts: &InstallOptions, tar: &Path) -> Result<(), String> {
    let result = async {
        for m in missing {
            set_job(slot, |j| j.phase = if m.id == catalog::SHERPA_LIB { "library" } else { "model" });
            // Checked in `start` too; again here, as the download took a while.
            safe(home, &m.target)?;
            let (stage, unpack) = (staged(&m.target), unpack_dir(&m.target));
            if let Some(parent) = m.target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let missing_from_download = || if m.id == catalog::SHERPA_LIB { "the sherpa-onnx library is missing from the download".to_string() } else { "the model files are missing from the download".to_string() };
            match &m.source {
                Source::Archive { asset, keep } => {
                    let root = fetch_and_unpack(home, asset, &unpack, slot, tar).await?;
                    clear_dir(&stage)?;
                    let kept = keep.map_or_else(|| root.clone(), |k| root.join(k));
                    std::fs::rename(&kept, &stage).map_err(|_| missing_from_download())?;
                }
                Source::Files(files) => fetch_files(home, files, &stage, slot).await?,
            }
            // KorvaTTS ships two files in Supertonic 3's formats: converted here, so the probe reads what will be
            // swapped in.
            if m.id == catalog::KORVA_ONNX_ID {
                super::korva::convert(&stage)?;
            }
            if !catalog::component_complete(m.id, &stage) {
                return Err(missing_from_download());
            }
        }
        // Read one word with the staged components before anything is swapped in: a library this host cannot load, or
        // a model it cannot read, fails here and changes nothing.
        set_job(slot, |j| j.phase = "verify");
        safe(home, &catalog::tmp_dir(home))?;
        // The probe reads the components already installed from where they are: checked like the new ones.
        for id in model.components {
            safe(home, &catalog::component_dir(home, id))?;
        }
        std::fs::create_dir_all(catalog::tmp_dir(home)).map_err(|e| e.to_string())?;
        let probe = catalog::tmp_dir(home).join(format!("verify-{}.wav", &uuid::Uuid::new_v4().simple().to_string()[..8]));
        let dir_of = |id: &str| match missing.iter().find(|m| m.id == id) {
            Some(m) => staged(&m.target),
            None => catalog::component_dir(home, id),
        };
        let res = runner::run(
            &probe_request(model, &dir_of, probe.clone()),
            RunOptions {
                command: opts.synth_command.clone(),
                timeout: Some(runner::SYNTH_TIMEOUT * model.timeout_factor),
                memory_max_mb: runner::memory_max_mb(model),
                memory: Some(runner::MemoryGate::of(model, opts.memory_low)),
                ..Default::default()
            },
        )
        .await;
        let _ = std::fs::remove_file(&probe);
        if res.error() == Some(runner::OUT_OF_MEMORY) {
            return Err("Too little memory is free to check the downloaded voice; nothing was installed. Try again when more is free".into());
        }
        if let Some(e) = res.error() {
            return Err(format!("the downloaded engine does not run on this machine: {e}"));
        }
        let swaps: Vec<txn::Swap> = missing.iter().map(|m| txn::Swap { staged: staged(&m.target), target: m.target.clone() }).collect();
        let ids: Vec<&'static str> = missing.iter().map(|m| m.id).collect();
        let writes = metadata_after_install(home, model, acceptance);
        // A component a reply is reading is never swapped (only missing ones are installed, so this is a guard).
        super::lease::unless_leased(&ids, || txn::commit(&catalog::tts_dir(home), &catalog::txn_file(home), &txn_scope(home, Some(model)), &swaps, &writes, &opts.faults))
            .map_err(|c| format!("{c} is being read aloud with; try again in a moment"))?
    }
    .await;
    // Only what is still checked: a link put on the way meanwhile would take the removal elsewhere.
    for m in missing.iter().filter(|m| safe(home, &m.target).is_ok()) {
        let _ = std::fs::remove_dir_all(staged(&m.target));
        let _ = std::fs::remove_dir_all(unpack_dir(&m.target));
    }
    result
}

/// Starts installing `model_id` in the background and returns at once; the UI polls [`status`]. Refused when the model
/// is unknown or its license was not accepted, when the platform has no library or lacks bzip2, or while a job runs.
pub(crate) fn start(home: &Path, slot: &JobSlot, model_id: &str, accept_license: bool, opts: InstallOptions) -> Result<Job, Refused> {
    if slot.lock().unwrap().as_ref().is_some_and(|j| !j.done) {
        return Err(Refused::Other("An install is already running".into()));
    }
    let Some(model) = catalog::model(model_id) else {
        return Err(Refused::Other(format!("unknown voice model: {model_id}")));
    };
    start_model(home, slot, model, accept_license, opts)
}

/// [`start_model`] with the license accepted, for a model only a test knows (the VieNeu parity test).
#[cfg(test)]
pub(crate) fn start_model_for_test(home: &Path, slot: &JobSlot, model: &'static ModelSpec, opts: InstallOptions) -> Result<Job, Refused> {
    start_model(home, slot, model, true, opts)
}

fn start_model(home: &Path, slot: &JobSlot, model: &'static ModelSpec, accept_license: bool, opts: InstallOptions) -> Result<Job, Refused> {
    // Held from the check until the job is in place, so two installs asked for at once cannot both start.
    let mut held = slot.lock().unwrap();
    if held.as_ref().is_some_and(|j| !j.done) {
        return Err(Refused::Other("An install is already running".into()));
    }
    if let Some(why) = cpu_refusal(model, opts.vnni.unwrap_or_else(catalog::vnni_supported)) {
        return Err(Refused::Other(why));
    }
    if !accept_license {
        return Err(Refused::License(format!("The voice model's license ({}) has to be accepted before it is downloaded", model.license.name)));
    }
    let platform = opts.platform.unwrap_or(crate::speech::catalog::current_platform());
    if let Some(missing) = missing_archive_tool(platform, opts.which.unwrap_or(on_path)) {
        return Err(Refused::Other(format!("Installing needs {missing} on this host (for example: sudo apt install {missing})")));
    }
    let arch = crate::speech::catalog::current_arch();
    if opts.lib_asset.is_none() && catalog::lib_asset_for(platform, arch).is_none() {
        return Err(Refused::Other(format!("sherpa-onnx publishes no library for {platform}/{arch}")));
    }
    settle_interrupted(home).map_err(Refused::Other)?;
    let mut missing = Vec::new();
    for &id in model.components {
        let target = catalog::component_dir(home, id);
        if catalog::component_complete(id, &target) {
            continue;
        }
        let files = opts.files.iter().find(|(c, _)| *c == id).map(|(_, f)| f.clone()).or_else(|| catalog::component_files(id));
        let source = if let Some(files) = files {
            Source::Files(files)
        } else {
            let pinned = catalog::component_asset(id, platform, arch);
            let asset = match id {
                catalog::SHERPA_LIB => opts.lib_asset.clone(),
                catalog::MODEL_ID => opts.model_asset.clone(),
                _ => None,
            }
            .or(pinned);
            let Some(asset) = asset else { return Err(Refused::Other(format!("nothing to download for {id} on {platform}/{arch}"))) };
            Source::Archive { asset, keep: catalog::component_keep(id) }
        };
        missing.push(Missing { id, target, source });
    }
    // Before the folder is made or anything downloads: every place this install will write, stage, unpack or probe,
    // the components already installed included (the probe reads them).
    let every: Vec<PathBuf> = model.components.iter().map(|id| catalog::component_dir(home, id)).collect();
    for p in every.iter().chain([&catalog::tmp_dir(home)]) {
        safe(home, p).map_err(Refused::Other)?;
    }
    std::fs::create_dir_all(catalog::tts_dir(home)).map_err(|e| Refused::Other(e.to_string()))?;
    let at = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    // Written with the install, never before it: a failed install leaves no agreement behind.
    let acceptance = json!({"model": model.id, "license": model.license.id, "at": at});
    let job = Job { model_id: model.id.into(), phase: "library", received_bytes: 0, total_bytes: 0, done: false, error: None };
    *held = Some(job.clone());
    drop(held);
    let files: Vec<&str> = missing
        .iter()
        .flat_map(|m| match &m.source {
            Source::Archive { asset, .. } => vec![asset.file.as_str()],
            Source::Files(files) => files.iter().map(|f| f.name.as_str()).collect(),
        })
        .collect();
    plog!(Info, "tts", "", "voice reply install started: {} (downloads: {})", model.id, if files.is_empty() { "none".to_owned() } else { files.join(", ") });
    let (home, slot) = (home.to_path_buf(), slot.clone());
    let tar = tar_command(platform, std::env::var("SystemRoot").ok().as_deref());
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let result = run_install(&home, model, &missing, acceptance, &slot, &opts, &tar).await;
        let phase = slot.lock().unwrap().as_ref().map_or("", |j| j.phase);
        match &result {
            Ok(()) => plog!(Info, "tts", "", "voice reply engine installed ({}) in {:.1} s", model.id, started.elapsed().as_secs_f64()),
            Err(e) => plog!(Error, "tts", "", "voice reply install failed ({}, phase={phase}): {e}", model.id),
        }
        set_job(&slot, |j| {
            j.error = result.err();
            j.done = true;
        });
    });
    Ok(job)
}

/// What Remove was asked to remove.
#[derive(Debug, PartialEq)]
pub(crate) enum Removal {
    /// `{}`, as clients from before ppm/177 send: everything, but only while Supertonic 3 is all that is installed.
    Unnamed,
    /// `{ all: true }`.
    All,
    /// `{ model }`.
    Model(&'static ModelSpec),
}

#[derive(Debug, PartialEq)]
pub(crate) enum RemoveRefused {
    /// Something runs or reads: try again later (409).
    Busy(String),
    /// `{}` with more than Supertonic 3 installed (409).
    Ambiguous,
}

impl RemoveRefused {
    pub(crate) fn message(&self) -> &str {
        match self {
            RemoveRefused::Busy(m) => m,
            RemoveRefused::Ambiguous => "Several voice models are installed; name the one to remove",
        }
    }
}

fn remove_dir(p: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Removes what `what` names: a model with the components only it uses and its license agreement, or everything voice
/// replies downloaded. A model still being read aloud is never removed.
pub(crate) fn uninstall(home: &Path, slot: &JobSlot, what: Removal) -> Result<(), RemoveRefused> {
    uninstall_in(home, slot, what, catalog::MODELS)
}

fn uninstall_in(home: &Path, slot: &JobSlot, what: Removal, models: &[&'static ModelSpec]) -> Result<(), RemoveRefused> {
    // Both held until the files are gone: no install starts, and no reading loads the library, while they are removed.
    // A reading asked for meanwhile waits for the queue and then finds nothing installed.
    let mut held = slot.lock().unwrap();
    if held.as_ref().is_some_and(|j| !j.done) {
        return Err(RemoveRefused::Busy("An install is running".into()));
    }
    let queue = runner::hold_queue();
    if runner::busy() || queue.is_none() {
        return Err(RemoveRefused::Busy("A reply is being read aloud; try again in a moment".into()));
    }
    settle_interrupted(home).map_err(RemoveRefused::Busy)?;
    safe(home, &catalog::tts_dir(home)).map_err(RemoveRefused::Busy)?;
    let installed = installed_in(home, models);
    let model = match what {
        Removal::Unnamed if installed.iter().any(|m| m.id != catalog::MODEL_ID) => return Err(RemoveRefused::Ambiguous),
        Removal::Unnamed | Removal::All => None,
        Removal::Model(m) => Some(m).filter(|m| installed.iter().any(|i| i.id != m.id)),
    };
    let busy = |c: &str| RemoveRefused::Busy(format!("A reply is being read aloud with {c}; try again in a moment"));
    match model {
        // Everything, or the last model installed: the whole folder, agreements included.
        None => {
            let every: Vec<&'static str> = models.iter().flat_map(|m| m.components.iter().copied()).collect();
            super::lease::unless_leased(&every, || remove_dir(&catalog::tts_dir(home))).map_err(busy)?.map_err(RemoveRefused::Busy)?
        }
        Some(model) => {
            let others: Vec<&ModelSpec> = installed.iter().copied().filter(|m| m.id != model.id).collect();
            let only_its: Vec<&'static str> = model.components.iter().copied().filter(|c| !others.iter().any(|o| o.components.contains(c))).collect();
            for c in &only_its {
                safe(home, &catalog::component_dir(home, c)).map_err(RemoveRefused::Busy)?;
            }
            // Only what this removal deletes must be free: a reply reading another model shares the library.
            super::lease::unless_leased(&only_its, || -> Result<(), String> {
                // Off the list first: from here on nothing counts it as installed, whatever the removal leaves.
                let ids: Vec<&str> = others.iter().map(|m| m.id).collect();
                txn::write_durable(&catalog::manifest_file(home), json!({"models": ids}).to_string().as_bytes()).map_err(|e| e.to_string())?;
                let mut accepted = read_acceptances(home);
                accepted.remove(model.id);
                txn::write_durable(&catalog::license_file(home), Value::Object(accepted).to_string().as_bytes()).map_err(|e| e.to_string())?;
                for c in &only_its {
                    remove_dir(&catalog::component_dir(home, c))?;
                }
                Ok(())
            })
            .map_err(busy)?
            .map_err(RemoveRefused::Busy)?
        }
    }
    *held = None;
    Ok(())
}

/// For tests elsewhere: Supertonic 3 "installed" as files only (no library that loads), as an install made before
/// ppm/177 left it.
#[cfg(test)]
pub(crate) fn fake_install(home: &Path) {
    let lib_name = catalog::library_name(crate::speech::catalog::current_platform());
    std::fs::create_dir_all(catalog::lib_dir(home)).unwrap();
    std::fs::write(catalog::lib_dir(home).join(lib_name), b"x").unwrap();
    std::fs::create_dir_all(catalog::model_dir(home)).unwrap();
    for f in catalog::SUPERTONIC_FILES {
        std::fs::write(catalog::model_dir(home).join(f), b"x").unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Serves `files` by path over plain HTTP on loopback, as GitHub's release downloads would.
    async fn serve(files: HashMap<String, Vec<u8>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let files = Arc::new(files);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let files = files.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let reply = match files.get(&path) {
                        Some(body) => [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes(), body.clone()].concat(),
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    };
                    let _ = sock.write_all(&reply).await;
                });
            }
        });
        format!("http://{addr}")
    }

    /// A `.tar.bz2` holding `root/` with `files` in it.
    fn archive(dir: &Path, root: &str, files: &[&str]) -> Vec<u8> {
        let src = dir.join(format!("src-{root}"));
        for f in files {
            let p = src.join(root).join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        let out = dir.join(format!("{root}.tar.bz2"));
        let ok = std::process::Command::new("tar").arg("-cjf").arg(&out).arg("-C").arg(&src).arg(root).status().unwrap();
        assert!(ok.success());
        std::fs::read(out).unwrap()
    }

    fn asset(base: &str, root: &str, bytes: &[u8]) -> Asset {
        Asset { file: format!("{root}.tar.bz2"), url: format!("{base}/{root}.tar.bz2"), sha256: format!("{:x}", Sha256::digest(bytes)), bytes: bytes.len() as u64, root: root.into() }
    }

    #[cfg(unix)]
    fn synth(dir: &Path, answer: &str) -> Vec<OsString> {
        let path = dir.join(format!("synth-{}.sh", answer.len()));
        crate::test_fakes::write_fake(&path, &format!("#!/bin/sh\ncat > /dev/null\necho '{answer}'\n"));
        vec![path.into_os_string()]
    }

    async fn finished(slot: &JobSlot) -> Job {
        for _ in 0..400 {
            if let Some(j) = slot.lock().unwrap().clone().filter(|j| j.done) {
                return j;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the install never finished: {:?}", slot.lock().unwrap());
    }

    async fn setup(dir: &Path) -> (Asset, Asset) {
        let lib_name = catalog::library_name(crate::speech::catalog::current_platform());
        let lib_bytes = archive(dir, "sherpa-lib", &[&format!("lib/{lib_name}"), "lib/libonnxruntime.so", "bin/sherpa-onnx-offline-tts"]);
        let model_bytes = archive(dir, "supertonic", &catalog::SUPERTONIC_FILES);
        let base = serve(HashMap::from([("/sherpa-lib.tar.bz2".into(), lib_bytes.clone()), ("/supertonic.tar.bz2".into(), model_bytes.clone())])).await;
        (asset(&base, "sherpa-lib", &lib_bytes), asset(&base, "supertonic", &model_bytes))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_install_downloads_checks_unpacks_reads_one_word_and_then_swaps_in() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let slot = JobSlot::default();
        let opts = InstallOptions {
            lib_asset: Some(lib),
            model_asset: Some(model),
            synth_command: Some(synth(dir.path(), r#"{"ok":true,"durationSec":0.4,"sampleRate":44100,"loadMs":1,"synthMs":1}"#)),
            which: Some(|_| true),
            memory_low: Some(|_| false),
            ..Default::default()
        };
        assert_eq!(start(&home, &slot, catalog::MODEL_ID, false, opts.clone()).unwrap_err().message(), "The voice model's license (BigScience OpenRAIL-M) has to be accepted before it is downloaded");
        assert!(!catalog::license_file(&home).exists(), "nothing is written before the license is accepted");
        start(&home, &slot, catalog::MODEL_ID, true, opts.clone()).unwrap();
        let job = finished(&slot).await;
        assert_eq!(job.error, None);
        assert_eq!(job.phase, "verify");
        assert!(catalog::library_installed(&catalog::lib_dir(&home)));
        assert!(catalog::lib_dir(&home).join("libonnxruntime.so").exists());
        assert!(!catalog::tts_dir(&home).join("bin").exists() && !catalog::lib_dir(&home).join("bin").exists(), "only lib/ is kept");
        assert!(catalog::supertonic_installed(&catalog::model_dir(&home)));
        let names: Vec<String> = std::fs::read_dir(catalog::tts_dir(&home)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| ["lib", "models", "tmp", "license-accepted.json", "installed.json"].contains(&n.as_str())), "{names:?}");
        assert!(std::fs::read_dir(catalog::tmp_dir(&home)).unwrap().next().is_none(), "no archive or probe is left");
        let accepted: Value = serde_json::from_str(&std::fs::read_to_string(catalog::license_file(&home)).unwrap()).unwrap();
        let ours = &accepted["supertonic-3"];
        assert_eq!((ours["model"].as_str(), ours["license"].as_str()), (Some("supertonic-3"), Some("openrail-m-2022-08-18")));
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(catalog::manifest_file(&home)).unwrap()).unwrap();
        assert_eq!(manifest, json!({"models": ["supertonic-3"]}));
        assert!(!catalog::txn_file(&home).exists(), "the journal is gone once the install is in");
        let st = status(&home, &slot, "linux", "x64", &json!({}), true);
        assert_eq!((st["installed"].clone(), st["downloadBytes"].clone()), (json!(true), json!(0)));
        assert_eq!(st["licenseAccepted"]["license"], "openrail-m-2022-08-18", "the status shows the agreement in its old shape");
        assert_eq!(st["reads"], json!({"model": "supertonic-3", "sid": 0}));

        // A reading holding the queue keeps the files: nothing is deleted under a library being loaded.
        let reading = runner::hold_queue().unwrap();
        assert_eq!(uninstall(&home, &slot, Removal::Unnamed).unwrap_err().message(), "A reply is being read aloud; try again in a moment");
        assert!(catalog::library_installed(&catalog::lib_dir(&home)));
        drop(reading);
        // A reply between two of its pieces holds no process, but its lease keeps the model.
        let lease = super::super::lease::take(catalog::SUPERTONIC.components);
        assert_eq!(uninstall(&home, &slot, Removal::Unnamed).unwrap_err().message(), "A reply is being read aloud with sherpa-lib; try again in a moment");
        drop(lease);
        // `{}` from an older client, with Supertonic all there is: everything goes, as before.
        uninstall(&home, &slot, Removal::Unnamed).unwrap();
        assert!(!catalog::tts_dir(&home).exists());
        assert_eq!(status(&home, &slot, "linux", "x64", &json!({}), true)["job"], Value::Null);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_does_not_run_here_is_never_swapped_in() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let slot = JobSlot::default();
        let opts = InstallOptions {
            lib_asset: Some(lib),
            model_asset: Some(model),
            synth_command: Some(synth(dir.path(), r#"{"ok":false,"error":"could not load libsherpa-onnx-c-api.so: GLIBC_2.38 not found"}"#)),
            which: Some(|_| true),
            memory_low: Some(|_| false),
            ..Default::default()
        };
        start(&home, &slot, catalog::MODEL_ID, true, opts).unwrap();
        let job = finished(&slot).await;
        assert_eq!(job.error.as_deref(), Some("the downloaded engine does not run on this machine: could not load libsherpa-onnx-c-api.so: GLIBC_2.38 not found"));
        assert!(!catalog::lib_dir(&home).exists() && !catalog::model_dir(&home).exists());
        let left: Vec<String> = std::fs::read_dir(catalog::models_dir(&home)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(left.is_empty(), "no staging folder is left: {left:?}");
        assert!(!catalog::license_file(&home).exists(), "a failed install leaves no agreement");
        assert!(!catalog::manifest_file(&home).exists());
        assert_eq!(status(&home, &slot, "linux", "x64", &json!({}), true)["installed"], false);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn too_little_memory_for_the_probe_starts_no_process_and_installs_nothing() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let slot = JobSlot::default();
        let ran = dir.path().join("probe-ran");
        let script = dir.path().join("probe.sh");
        crate::test_fakes::write_fake(
            &script,
            &format!("#!/bin/sh\ncat > /dev/null\ntouch '{}'\necho '{{\"ok\":true,\"durationSec\":0.4,\"sampleRate\":44100,\"loadMs\":1,\"synthMs\":1}}'\n", ran.display()),
        );
        let opts = InstallOptions {
            lib_asset: Some(lib),
            model_asset: Some(model),
            synth_command: Some(vec![script.into_os_string()]),
            which: Some(|_| true),
            // Short only when asked for this model's own need: the model's figure reaches the check.
            memory_low: Some(|needs| needs == catalog::SUPERTONIC.needs_mb),
            ..Default::default()
        };
        start(&home, &slot, catalog::MODEL_ID, true, opts).unwrap();
        let job = finished(&slot).await;
        assert_eq!(job.error.as_deref(), Some("Too little memory is free to check the downloaded voice; nothing was installed. Try again when more is free"));
        assert!(!ran.exists(), "the probe's process never started");
        assert!(!catalog::lib_dir(&home).exists() && !catalog::model_dir(&home).exists(), "nothing was swapped in");
        let left: Vec<String> = std::fs::read_dir(catalog::models_dir(&home)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(left.is_empty(), "no staging folder is left: {left:?}");
        assert!(!catalog::license_file(&home).exists() && !catalog::manifest_file(&home).exists(), "no agreement, no manifest");
        assert_eq!(status(&home, &slot, "linux", "x64", &json!({}), true)["installed"], false);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_download_that_does_not_match_its_checksum_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (mut lib, model) = setup(dir.path()).await;
        lib.sha256 = "0".repeat(64);
        let slot = JobSlot::default();
        let opts = InstallOptions { lib_asset: Some(lib), model_asset: Some(model), synth_command: Some(synth(dir.path(), "{}")), which: Some(|_| true), ..Default::default() };
        start(&home, &slot, catalog::MODEL_ID, true, opts).unwrap();
        let job = finished(&slot).await;
        assert_eq!(job.phase, "library");
        assert!(job.error.unwrap().contains("checksum"), "the download is refused for its hash");
        assert!(!catalog::lib_dir(&home).exists());
    }

    #[test]
    fn a_host_without_bzip2_is_told_before_anything_downloads() {
        assert_eq!(missing_archive_tool("linux", |_| false), Some("bzip2"));
        assert_eq!(missing_archive_tool("linux", |_| true), None);
        assert_eq!(missing_archive_tool("darwin", |_| false), None);
        assert_eq!(missing_archive_tool("win32", |_| false), None);
        let dir = tempfile::tempdir().unwrap();
        let slot = JobSlot::default();
        let opts = InstallOptions { which: Some(|_| false), platform: Some("linux"), ..Default::default() };
        assert_eq!(start(dir.path(), &slot, catalog::MODEL_ID, true, opts).unwrap_err().message(), "Installing needs bzip2 on this host (for example: sudo apt install bzip2)");
        assert_eq!(*slot.lock().unwrap(), None);
    }

    /// A home with the library and VieNeu int8's components (files of the pinned sizes, sparse) listed as installed.
    fn home_with_int8_only(dir: &Path) -> PathBuf {
        let home = dir.join("home");
        let lib_name = catalog::library_name(crate::speech::catalog::current_platform());
        std::fs::create_dir_all(catalog::lib_dir(&home)).unwrap();
        std::fs::write(catalog::lib_dir(&home).join(lib_name), b"x").unwrap();
        for c in catalog::VIENEU_TURBO_INT8.components.iter().filter(|c| **c != catalog::SHERPA_LIB) {
            for f in catalog::component_files(c).unwrap() {
                let path = catalog::component_dir(&home, c).join(&f.name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::File::create(&path).unwrap().set_len(f.bytes).unwrap();
            }
        }
        std::fs::write(catalog::manifest_file(&home), r#"{"models":["vieneu-v3-turbo-int8"]}"#).unwrap();
        home
    }

    #[test]
    fn int8_alone_on_a_cpu_without_vnni_is_installed_for_remove_but_reads_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_with_int8_only(dir.path());
        assert_eq!(installed_models(&home), vec![&catalog::VIENEU_TURBO_INT8]);
        let settings = json!({"model": catalog::VIENEU_INT8_MODEL_ID, "sid": 4});
        let st = status(&home, &JobSlot::default(), "linux", "x64", &settings, false);
        assert_eq!((st["installed"].clone(), st["reads"].clone()), (json!(false), Value::Null), "nothing reads, so the top level says not installed");
        assert_eq!((st["models"][2]["installed"].clone(), st["models"][2]["int8Supported"].clone()), (json!(true), json!(false)), "the card still offers Remove");
        let st = status(&home, &JobSlot::default(), "linux", "x64", &settings, true);
        assert_eq!((st["installed"].clone(), st["reads"].clone()), (json!(true), json!({"model": catalog::VIENEU_INT8_MODEL_ID, "sid": 4})));
    }

    #[test]
    fn on_a_cpu_without_vnni_int8_is_marked_and_its_install_refused_before_the_license_or_any_download() {
        let dir = tempfile::tempdir().unwrap();
        let slot = JobSlot::default();
        let st = status(dir.path(), &slot, "linux", "x64", &json!({}), false);
        let flags: Vec<bool> = st["models"].as_array().unwrap().iter().map(|m| m["int8Supported"].as_bool().unwrap()).collect();
        assert_eq!(flags, [true, true, false, true]);
        let opts = InstallOptions { vnni: Some(false), which: Some(|_| true), platform: Some("linux"), ..Default::default() };
        for accept in [true, false] {
            let refused = start(dir.path(), &slot, catalog::VIENEU_INT8_MODEL_ID, accept, opts.clone()).unwrap_err();
            assert_eq!(refused.message(), "VieNeu-TTS v3 Turbo (int8) needs a CPU with AVX-VNNI or AVX-512 VNNI, which this computer does not have; install VieNeu-TTS v3 Turbo instead");
        }
        assert_eq!(*slot.lock().unwrap(), None, "no job");
        assert!(!catalog::tts_dir(dir.path()).exists(), "nothing written");
        // fp32 is not held back by the same CPU: it gets as far as the license check.
        assert!(matches!(start(dir.path(), &slot, catalog::VIENEU_ID, false, opts).unwrap_err(), Refused::License(_)));
    }

    #[test]
    fn windows_unpacks_with_its_own_tar_and_others_with_the_one_on_path() {
        assert_eq!(tar_command("linux", None), PathBuf::from("tar"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("System32")).unwrap();
        std::fs::write(dir.path().join("System32").join("tar.exe"), b"").unwrap();
        assert_eq!(tar_command("win32", dir.path().to_str()), dir.path().join("System32").join("tar.exe"));
    }

    #[tokio::test]
    async fn status_names_what_a_fresh_install_downloads_and_an_install_refuses_a_second_one() {
        let dir = tempfile::tempdir().unwrap();
        let slot = JobSlot::default();
        let st = status(dir.path(), &slot, "linux", "x64", &json!({}), true);
        assert_eq!(st["supported"], true);
        assert_eq!(st["downloadBytes"], 10_072_252 + 128_774_318u64);
        assert_eq!(st["licenseAccepted"], Value::Null);
        assert_eq!((st["modelId"].as_str(), st["reads"].clone()), (Some("supertonic-3"), Value::Null));
        assert_eq!(st["models"][0]["id"], "supertonic-3");
        assert_eq!(st["models"][0]["license"]["kind"], "openRail");
        // A model fetched file by file counts its files too, not only the library (the status once said 10 MB for ~600 MB).
        let files = |id: &str| catalog::component_files(id).unwrap().iter().map(|f| f.bytes).sum::<u64>();
        let vieneu = 10_072_252 + files(catalog::VIENEU_COMMON_ID) + files(catalog::MOSS_CODEC_ID) + files(catalog::SEA_G2P_DICT_ID);
        assert_eq!(st["models"][1]["id"], catalog::VIENEU_ID);
        assert_eq!(st["models"][1]["downloadBytes"], vieneu + files(catalog::VIENEU_FP32_ID));
        assert_eq!(st["models"][2]["downloadBytes"], vieneu + files(catalog::VIENEU_INT8_ID));
        assert!(st["models"][1]["downloadBytes"].as_u64().unwrap() > 500_000_000);
        assert_eq!(st["voices"], json!(catalog::VOICES));
        assert_eq!(st["restrictions"], json!(catalog::RESTRICTIONS));
        assert_eq!(status(dir.path(), &slot, "freebsd", "x64", &json!({}), true)["supported"], false);
        // Each model says what it asks of the computer, and VieNeu's card carries its NOTICE and caveats.
        assert!(st["models"].as_array().unwrap().iter().all(|m| !m["cpuNote"].as_str().unwrap().is_empty() && m["int8Supported"] == true));
        assert_eq!(st["models"][1]["license"]["notice"], catalog::VIENEU_TURBO.license.notice);
        assert_eq!(st["models"][1]["license"]["caveats"].as_array().unwrap().len(), 2);
        // KorvaTTS: read by the Supertonic engine, downloads the library and its own files (~400 MB), Apache-2.0 with no
        // NOTICE of its own and its caveats.
        let korva = &st["models"][3];
        assert_eq!((korva["id"].as_str(), korva["engine"].as_str(), st["models"][1]["engine"].as_str()), (Some(catalog::KORVA_ID), Some("supertonic"), Some("vieneu")));
        assert_eq!(korva["downloadBytes"], 10_072_252 + files(catalog::KORVA_ONNX_ID));
        assert!((390_000_000..410_000_000).contains(&files(catalog::KORVA_ONNX_ID)), "{}", files(catalog::KORVA_ONNX_ID));
        assert_eq!((korva["license"]["kind"].as_str(), korva["license"]["notice"].as_str()), (Some("apache2"), Some("")));
        assert_eq!(korva["license"]["caveats"].as_array().unwrap().len(), 3);
        assert_eq!(korva["voices"].as_array().unwrap().len(), 10);
        assert_eq!((st["models"][0]["license"]["notice"].as_str(), st["models"][0]["license"]["caveats"].clone()), (Some(""), json!([])));
        assert_eq!((st["models"][0]["license"]["restrictions"].clone(), st["models"][1]["license"]["restrictions"].clone()), (json!(catalog::RESTRICTIONS), json!([])));
        *slot.lock().unwrap() = Some(Job { model_id: "supertonic-3".into(), phase: "model", received_bytes: 1, total_bytes: 2, done: false, error: None });
        assert_eq!(start(dir.path(), &slot, catalog::MODEL_ID, true, InstallOptions::default()).unwrap_err().message(), "An install is already running");
        assert_eq!(uninstall(dir.path(), &slot, Removal::All).unwrap_err().message(), "An install is running");
        assert_eq!(start(dir.path(), &JobSlot::default(), "nope", true, InstallOptions::default()).unwrap_err().message(), "unknown voice model: nope");
    }

    #[cfg(unix)]
    fn opts_with(lib: Asset, model: Asset, dir: &Path, faults: txn::Faults) -> InstallOptions {
        InstallOptions {
            lib_asset: Some(lib),
            model_asset: Some(model),
            synth_command: Some(synth(dir, r#"{"ok":true,"durationSec":0.4,"sampleRate":44100,"loadMs":1,"synthMs":1}"#)),
            which: Some(|_| true),
            faults,
            memory_low: Some(|_| false),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_metadata_write_installs_nothing_and_records_no_agreement() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let slot = JobSlot::default();
        start(&home, &slot, catalog::MODEL_ID, true, opts_with(lib, model, dir.path(), txn::Faults { fail: Some("write:1".into()), ..Default::default() })).unwrap();
        let job = finished(&slot).await;
        assert!(job.error.unwrap().contains("write:1"));
        assert!(!catalog::lib_dir(&home).exists() && !catalog::model_dir(&home).exists(), "both new folders are taken out again");
        assert!(!catalog::license_file(&home).exists() && !catalog::manifest_file(&home).exists() && !catalog::txn_file(&home).exists());
        assert!(installed_models(&home).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_install_cut_after_its_last_rename_is_undone_at_the_next_start() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let slot = JobSlot::default();
        start(&home, &slot, catalog::MODEL_ID, true, opts_with(lib, model, dir.path(), txn::Faults { crash: Some("after-renames".into()), ..Default::default() })).unwrap();
        finished(&slot).await;
        assert!(catalog::model_dir(&home).exists(), "the process 'died' with the new folders in place");
        recover_at_start(&home);
        assert!(!catalog::lib_dir(&home).exists() && !catalog::model_dir(&home).exists());
        assert!(!catalog::txn_file(&home).exists() && !catalog::license_file(&home).exists());
    }

    #[tokio::test]
    async fn a_journal_that_cannot_be_dealt_with_stops_installs_and_removals_and_is_kept() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        fake_install(&home);
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "K").unwrap();
        let journal = r#"{"phase":"swapping","dirs":[{"path":"../../outside","had_old":false}],"files":[]}"#;
        std::fs::write(catalog::txn_file(&home), journal).unwrap();
        recover_at_start(&home);
        let refused = start(&home, &JobSlot::default(), catalog::MODEL_ID, true, InstallOptions { which: Some(|_| true), ..Default::default() }).unwrap_err();
        assert!(refused.message().contains("could not be finished or undone"), "{}", refused.message());
        let refused = uninstall(&home, &JobSlot::default(), Removal::All).unwrap_err();
        assert!(refused.message().contains("could not be finished or undone"), "{}", refused.message());
        assert_eq!(std::fs::read_to_string(catalog::txn_file(&home)).unwrap(), journal, "kept as it was");
        assert!(installed(&home), "nothing was removed");
        assert_eq!(std::fs::read_to_string(outside.join("keep")).unwrap(), "K");
        // Once it is dealt with (here: taken away by hand), removals work again.
        std::fs::remove_file(catalog::txn_file(&home)).unwrap();
        uninstall(&home, &JobSlot::default(), Removal::All).unwrap();
        assert!(!catalog::tts_dir(&home).exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_install_through_a_symbolic_link_is_refused_before_it_creates_downloads_or_removes_anything() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let outside = dir.path().join("outside");
        let name = catalog::model_dir(&home).file_name().unwrap().to_string_lossy().into_owned();
        // What a staged and an unpacked model folder would be, had `models` been followed.
        for d in [name.clone(), format!("{name}.new"), format!("{name}.new-unpack")] {
            std::fs::create_dir_all(outside.join(&d)).unwrap();
            std::fs::write(outside.join(&d).join("marker"), &d).unwrap();
        }
        let snapshot = |p: &Path| {
            let mut v: Vec<(String, String)> = std::fs::read_dir(p).unwrap().map(|e| {
                let e = e.unwrap().path();
                (e.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(e.join("marker")).unwrap())
            }).collect();
            v.sort();
            v
        };
        let before = snapshot(&outside);
        std::fs::create_dir_all(catalog::tts_dir(&home)).unwrap();
        std::os::unix::fs::symlink(&outside, catalog::models_dir(&home)).unwrap();
        let slot = JobSlot::default();
        let refused = start(&home, &slot, catalog::MODEL_ID, true, opts_with(lib.clone(), model.clone(), dir.path(), txn::Faults::default())).unwrap_err();
        assert!(refused.message().contains("symbolic link"), "{}", refused.message());
        assert!(slot.lock().unwrap().is_none(), "no install started");
        assert_eq!(snapshot(&outside), before, "nothing outside was created, written or removed");
        assert!(!catalog::lib_dir(&home).exists() && !catalog::tmp_dir(&home).exists(), "nothing was downloaded");
        // The same for the folder the archives and the probe go in.
        std::fs::remove_file(catalog::models_dir(&home)).unwrap();
        std::os::unix::fs::symlink(&outside, catalog::tmp_dir(&home)).unwrap();
        let refused = start(&home, &slot, catalog::MODEL_ID, true, opts_with(lib.clone(), model.clone(), dir.path(), txn::Faults::default())).unwrap_err();
        assert!(refused.message().contains("symbolic link"), "{}", refused.message());
        assert_eq!(snapshot(&outside), before);
        // A component already installed is read by the probe from where it is: through a link, that is refused too.
        std::fs::remove_file(catalog::tmp_dir(&home)).unwrap();
        let complete = dir.path().join("outside-complete");
        std::fs::create_dir_all(complete.join(&name)).unwrap();
        for f in catalog::SUPERTONIC_FILES {
            std::fs::write(complete.join(&name).join(f), b"x").unwrap();
        }
        std::os::unix::fs::symlink(&complete, catalog::models_dir(&home)).unwrap();
        assert!(catalog::component_complete(catalog::MODEL_ID, &catalog::model_dir(&home)), "Supertonic counts as there, only the library is missing");
        let refused = start(&home, &slot, catalog::MODEL_ID, true, opts_with(lib.clone(), model.clone(), dir.path(), txn::Faults::default())).unwrap_err();
        assert!(refused.message().contains("symbolic link"), "{}", refused.message());
        assert!(slot.lock().unwrap().is_none() && !catalog::lib_dir(&home).exists());
        std::fs::remove_file(catalog::models_dir(&home)).unwrap();
        // And a removal through it.
        std::os::unix::fs::symlink(&outside, catalog::models_dir(&home)).unwrap();
        assert!(uninstall(&home, &JobSlot::default(), Removal::All).is_ok(), "removing everything unlinks `models`, never follows it");
        assert_eq!(snapshot(&outside), before);
    }

    #[test]
    fn an_install_from_before_ppm177_reads_as_supertonic_with_its_agreement() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let lib_name = catalog::library_name(crate::speech::catalog::current_platform());
        std::fs::create_dir_all(catalog::lib_dir(home)).unwrap();
        std::fs::write(catalog::lib_dir(home).join(lib_name), b"x").unwrap();
        std::fs::create_dir_all(catalog::model_dir(home)).unwrap();
        for f in catalog::SUPERTONIC_FILES {
            std::fs::write(catalog::model_dir(home).join(f), b"x").unwrap();
        }
        std::fs::write(catalog::license_file(home), r#"{"model":"supertonic-3","license":"openrail-m-2022-08-18","at":"2026-12-01T00:00:00.000Z"}"#).unwrap();
        assert_eq!(installed_models(home), vec![&catalog::SUPERTONIC]);
        let st = status(home, &JobSlot::default(), "linux", "x64", &json!({"sid": 4}), true);
        assert_eq!(st["installed"], true);
        assert_eq!(st["licenseAccepted"]["at"], "2026-12-01T00:00:00.000Z");
        assert_eq!(st["reads"], json!({"model": "supertonic-3", "sid": 4}));
        // Once `installed.json` exists, a model it does not list is not installed, whatever files are there.
        std::fs::write(catalog::manifest_file(home), r#"{"models":[]}"#).unwrap();
        assert!(installed_models(home).is_empty());
    }

    static SHARED_A: ModelSpec = test_model("test-model-a", &[catalog::SHERPA_LIB, "test-shared", "test-own-a"]);
    static SHARED_B: ModelSpec = test_model("test-model-b", &[catalog::SHERPA_LIB, "test-shared", "test-own-b"]);

    const fn test_model(id: &'static str, components: &'static [&'static str]) -> ModelSpec {
        ModelSpec { id, components, ..super::super::choice::tests::VI_EN_FIELDS }
    }

    /// A home with the library, Supertonic, and the two made-up models above installed.
    fn home_with_three(dir: &Path) -> PathBuf {
        let home = dir.join("home");
        let lib_name = catalog::library_name(crate::speech::catalog::current_platform());
        std::fs::create_dir_all(catalog::lib_dir(&home)).unwrap();
        std::fs::write(catalog::lib_dir(&home).join(lib_name), b"x").unwrap();
        std::fs::create_dir_all(catalog::model_dir(&home)).unwrap();
        for f in catalog::SUPERTONIC_FILES {
            std::fs::write(catalog::model_dir(&home).join(f), b"x").unwrap();
        }
        for c in ["test-shared", "test-own-a", "test-own-b"] {
            std::fs::create_dir_all(catalog::component_dir(&home, c)).unwrap();
            std::fs::write(catalog::component_dir(&home, c).join("ok"), b"").unwrap();
        }
        std::fs::write(catalog::manifest_file(&home), r#"{"models":["supertonic-3","test-model-a","test-model-b"]}"#).unwrap();
        std::fs::write(catalog::license_file(&home), r#"{"supertonic-3":{"model":"supertonic-3","license":"x","at":"t"},"test-model-a":{"model":"test-model-a","license":"y","at":"t"}}"#).unwrap();
        home
    }

    #[tokio::test]
    async fn removing_one_model_keeps_what_another_model_still_uses_and_an_unnamed_remove_is_refused() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = home_with_three(dir.path());
        let models: &[&'static ModelSpec] = &[&catalog::SUPERTONIC, &SHARED_A, &SHARED_B];
        let slot = JobSlot::default();
        assert_eq!(installed_in(&home, models).len(), 3);
        // `{}` from an older client cannot mean "everything" any more: nothing is removed.
        assert_eq!(uninstall_in(&home, &slot, Removal::Unnamed, models), Err(RemoveRefused::Ambiguous));
        assert_eq!(installed_in(&home, models).len(), 3);
        // A reply reading model A between two pieces keeps A's own component.
        let reading = super::super::lease::take(SHARED_A.components);
        assert!(matches!(uninstall_in(&home, &slot, Removal::Model(&SHARED_A), models), Err(RemoveRefused::Busy(_))));
        // B can go meanwhile: what only B uses is free, the shared parts stay.
        uninstall_in(&home, &slot, Removal::Model(&SHARED_B), models).unwrap();
        drop(reading);
        assert!(!catalog::component_dir(&home, "test-own-b").exists());
        assert!(catalog::component_dir(&home, "test-shared").join("ok").exists() && catalog::lib_dir(&home).exists());
        assert_eq!(installed_in(&home, models), vec![&catalog::SUPERTONIC, &SHARED_A]);
        uninstall_in(&home, &slot, Removal::Model(&SHARED_A), models).unwrap();
        assert!(!catalog::component_dir(&home, "test-shared").exists() && !catalog::component_dir(&home, "test-own-a").exists());
        let accepted = read_acceptances(&home);
        assert!(accepted.contains_key("supertonic-3") && !accepted.contains_key("test-model-a"), "{accepted:?}");
        // Supertonic is all that is left, so `{}` removes everything again.
        uninstall_in(&home, &slot, Removal::Unnamed, models).unwrap();
        assert!(!catalog::tts_dir(&home).exists());
    }

    static FILES_MODEL: ModelSpec = test_model("test-files-model", &[catalog::SHERPA_LIB, "test-files"]);

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_by_file_component_is_fetched_checked_and_swapped_in_and_a_bad_file_installs_nothing() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (lib, model) = setup(dir.path()).await;
        let (ok, data) = (b"ok".to_vec(), vec![7u8; 5000]);
        let base = serve(HashMap::from([("/r/ok".into(), ok.clone()), ("/r/sub/data.bin".into(), data.clone())])).await;
        let file = |path: &str, bytes: &[u8], sha: Option<&str>| FileAsset {
            name: path.rsplit('/').next().unwrap().into(),
            url: format!("{base}/r/{path}"),
            sha256: sha.map_or_else(|| format!("{:x}", Sha256::digest(bytes)), str::to_owned),
            bytes: bytes.len() as u64,
        };
        // A file whose hash does not match: nothing is installed, nothing is left staged.
        let mut opts = opts_with(lib.clone(), model.clone(), dir.path(), txn::Faults::default());
        opts.files = vec![("test-files", vec![file("ok", &ok, None), file("sub/data.bin", &data, Some(&"0".repeat(64)))])];
        let slot = JobSlot::default();
        start_model(&home, &slot, &FILES_MODEL, true, opts).unwrap();
        let job = finished(&slot).await;
        assert!(job.error.is_some(), "{job:?}");
        let target = catalog::component_dir(&home, "test-files");
        assert!(!target.exists() && !PathBuf::from(format!("{}.new", target.display())).exists());
        assert!(!catalog::manifest_file(&home).exists());
        // The right files: fetched into the stage, checked, swapped in with the library, and recorded.
        let mut opts = opts_with(lib, model, dir.path(), txn::Faults::default());
        opts.files = vec![("test-files", vec![file("ok", &ok, None), file("sub/data.bin", &data, None)])];
        let slot = JobSlot::default();
        start_model(&home, &slot, &FILES_MODEL, true, opts).unwrap();
        let job = finished(&slot).await;
        assert!(job.error.is_none(), "{job:?}");
        assert_eq!(std::fs::read(target.join("data.bin")).unwrap(), data);
        assert_eq!(std::fs::read(target.join("ok")).unwrap(), ok);
        assert!(installed_in(&home, &[&FILES_MODEL]).contains(&&FILES_MODEL));
        assert!(!PathBuf::from(format!("{}.new", target.display())).exists() && !catalog::txn_file(&home).exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn removing_one_model_through_a_symbolic_link_is_refused_before_anything_changes() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let home = home_with_three(dir.path());
        let models: &[&'static ModelSpec] = &[&catalog::SUPERTONIC, &SHARED_A, &SHARED_B];
        let components = catalog::tts_dir(&home).join("components");
        let outside = dir.path().join("outside-components");
        std::fs::rename(&components, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &components).unwrap();
        let manifest = std::fs::read(catalog::manifest_file(&home)).unwrap();
        let refused = uninstall_in(&home, &JobSlot::default(), Removal::Model(&SHARED_B), models).unwrap_err();
        assert!(refused.message().contains("symbolic link"), "{}", refused.message());
        assert!(outside.join("test-own-b").join("ok").exists(), "B's folder outside is still there");
        assert_eq!(std::fs::read(catalog::manifest_file(&home)).unwrap(), manifest, "the list is unchanged");
    }

    #[tokio::test]
    async fn remove_all_takes_everything_and_removing_the_last_model_removes_the_folder() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let models: &[&'static ModelSpec] = &[&catalog::SUPERTONIC, &SHARED_A, &SHARED_B];
        let home = home_with_three(dir.path());
        uninstall_in(&home, &JobSlot::default(), Removal::All, models).unwrap();
        assert!(!catalog::tts_dir(&home).exists());
        let home = home_with_three(&dir.path().join("again"));
        std::fs::write(catalog::manifest_file(&home), r#"{"models":["test-model-a"]}"#).unwrap();
        uninstall_in(&home, &JobSlot::default(), Removal::Model(&SHARED_A), models).unwrap();
        assert!(!catalog::tts_dir(&home).exists(), "the last model takes the library and agreements with it");
    }

    #[test]
    fn a_leftover_stage_that_cannot_be_cleared_is_an_error_and_a_missing_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("never-made");
        assert_eq!(clear_dir(&gone), Ok(()));
        let stale = dir.path().join("stage");
        std::fs::create_dir_all(stale.join("sub")).unwrap();
        std::fs::write(stale.join("sub/old.onnx"), b"stale").unwrap();
        assert_eq!(clear_dir(&stale), Ok(()));
        assert!(!stale.exists());
        // A file where the folder should be: remove_dir_all fails with something other than NotFound.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a folder").unwrap();
        assert!(clear_dir(&blocked).unwrap_err().starts_with("Could not clear"), "the install stops instead of mixing old files in");
    }
}
