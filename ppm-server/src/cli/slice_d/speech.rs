//! Slice (d) Family 4 — `ppm speech` and `ppm speech learned` (`speech-cmd.ts`,
//! `speech-cmd-learned.ts`, `b22b8718`): speech to text for the chat mic (Whisper on the host),
//! through the routes Settings → Voice calls. An install runs inside PPM; the command starts it,
//! then follows its progress until it ends, for at most ten minutes.

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component,
    ext::{js_stringify, request},
    js_field, js_number_string, js_to_number, js_truthy, js_value_string, ReqOpts, C_CYAN, C_DIM, C_GREEN,
    C_RESET, C_YELLOW, LONG_REQUEST_TIMEOUT,
};
use crate::{basic::appearance::js_trim, cli::client::CliClient};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_secs(2);
const PROGRESS_EVERY: Duration = Duration::from_secs(15);
const ASSISTANT_PROJECT: &str = "__assistant__";

fn project_help() -> String {
    format!("Which project's lists (default: the PPM Assistant, \"{ASSISTANT_PROJECT}\")")
}

pub(super) fn family() -> Cmd {
    let project_help = project_help();
    Cmd::new("speech", "Speech to text for the chat mic (Whisper on this machine)")
        .sub(
            Cmd::new(
                "status",
                "Show whether Whisper is installed, which model, and any install in progress",
            )
            .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("install", "Download Whisper and a model (may take minutes); waits until it is done")
                .opt("--model <id>", "Which model (see `ppm speech status`); PPM's default when left out"),
        )
        .sub(Cmd::new("remove", "Remove the Whisper build and models PPM installed"))
        .sub(
            Cmd::new(
                "learned",
                "Words voice messages taught PPM: list them, undo one, or restore one",
            )
            .sub(
                Cmd::new(
                    "list",
                    "List a project's learned words, the pairs still being learned, and the undone ones",
                )
                .opt("--project <name>", &project_help)
                .opt("--json", "Print JSON"),
            )
            .sub(
                Cmd::new(
                    "remove <word>",
                    "Undo a learned word, or stop learning a pair (by the word it means); it is not learned again until restored",
                )
                .opt("--project <name>", &project_help),
            )
            .sub(
                Cmd::new(
                    "restore <word>",
                    "Bring back an undone word: learned again, or counted again where it left off",
                )
                .opt("--project <name>", &project_help),
            ),
        )
}

// =========================================================================
// status and install
// =========================================================================

/// `Number.prototype.toFixed(0)`: a half rounds away from zero, a magnitude from 1e21 up prints as
/// `String(x)`, and zero (either sign) prints `0`.
fn to_fixed0(x: f64) -> String {
    if !x.is_finite() || x.abs() >= 1e21 {
        return js_number_string(x);
    }
    if x == 0.0 {
        return "0".to_owned();
    }
    format!("{}", x.round())
}

/// `mb`: the size in megabytes with `toFixed(0)`; `bytes` is the field as JS arithmetic reads it.
fn mb(bytes: f64) -> String {
    format!("{} MB", to_fixed0(bytes / 1024.0 / 1024.0))
}

/// `describeJob`: the phase, and the bytes received of the total once the total is known.
fn describe_job(job: &Value) -> String {
    let total = js_to_number(job.get("totalBytes"));
    let size = if total > 0.0 {
        format!(" {} / {}", mb(js_to_number(job.get("receivedBytes"))), mb(total))
    } else {
        String::new()
    };
    format!("{}{size}", js_field(job, "phase"))
}

/// The lines `ppm speech status` prints.
fn status_lines(s: &Value) -> Vec<String> {
    let mut lines = vec![format!("Ready:   {}", if js_truthy(&s["ready"]) { "yes" } else { "no" })];
    lines.push(format!(
        "Binary:  {}",
        if js_truthy(&s["binary"]) {
            format!("{} ({})", js_field(&s["binary"], "path"), js_field(&s["binary"], "source"))
        } else {
            "(none)".to_owned()
        }
    ));
    lines.push(format!(
        "Model:   {}",
        if js_truthy(&s["model"]) {
            format!("{} — {}", js_field(&s["model"], "id"), js_field(&s["model"], "label"))
        } else {
            "(none)".to_owned()
        }
    ));
    let install = &s["install"];
    if js_truthy(install) && !js_truthy(&install["done"]) {
        lines.push(format!("Install: {}", describe_job(install)));
    } else if js_truthy(&install["error"]) {
        lines.push(format!("Install: failed — {}", js_field(install, "error")));
    }
    if !js_truthy(&s["installable"]) {
        let hint = if js_truthy(&s["installHint"]) {
            format!(" {}", js_field(s, "installHint"))
        } else {
            String::new()
        };
        lines.push(format!("{C_YELLOW}PPM cannot install Whisper on this machine.{C_RESET}{hint}"));
    }
    let models: Vec<String> = s["models"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|m| js_field(m, "id"))
        .collect();
    lines.push(format!("Models:  {}", models.join(", ")));
    lines
}

/// What one poll of the install means (`followInstall`).
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The install is over: the status to report.
    Finished,
    /// It failed.
    Failed(String),
    /// Still going: the progress line to print first (stderr), and whether time has run out.
    Wait { line: Option<String>, timed_out: bool },
}

/// One turn of `followInstall`'s loop. `since_start` is the time since the follow began and
/// `since_line` the time since the last progress line (`None`: none printed yet, which TS counts
/// from the epoch, so the first poll always prints one).
fn install_step(status: &Value, since_start: Duration, since_line: Option<Duration>) -> Step {
    let job = &status["install"];
    if !js_truthy(job) || js_truthy(&job["done"]) {
        if js_truthy(job) && js_truthy(&job["error"]) {
            return Step::Failed(format!("Install failed: {}", js_field(job, "error")));
        }
        return Step::Finished;
    }
    let line = since_line.is_none_or(|d| d >= PROGRESS_EVERY).then(|| {
        // `Math.round` of a positive number rounds a half up.
        let seconds = (since_start.as_millis() as f64 / 1000.0 + 0.5).floor();
        format!("… {} ({}s)", describe_job(job), js_number_string(seconds))
    });
    Step::Wait { line, timed_out: since_start > LONG_REQUEST_TIMEOUT }
}

/// Follows the install PPM is running until it ends or the time runs out.
async fn follow_install(client: &mut CliClient) -> Result<Value, String> {
    let started = Instant::now();
    let mut last_line: Option<Instant> = None;
    loop {
        let status = super::ppm_api_request(client, "GET", "/speech/status", None, TIMEOUT, None).await?;
        match install_step(&status, started.elapsed(), last_line.map(|t| t.elapsed())) {
            Step::Finished => return Ok(status),
            Step::Failed(message) => return Err(message),
            Step::Wait { line, timed_out } => {
                if let Some(line) = line {
                    last_line = Some(Instant::now());
                    eprintln!("{line}");
                }
                if timed_out {
                    return Err("Still installing after ten minutes; PPM keeps going in the background. Check with `ppm speech status`.".to_owned());
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

// =========================================================================
// learned
// =========================================================================

/// `same`: equal after `trim().toLowerCase()`.
fn same(a: &str, b: &str) -> bool {
    js_trim(a).to_lowercase() == js_trim(b).to_lowercase()
}

/// The `pair` helper of TS: `from → to` of one entry; an absent key prints `undefined`.
fn pair(item: &Value, from: &str, to: &str) -> String {
    format!("{} → {}", js_field(item, from), js_field(item, to))
}

/// `projectOf`: `opts.project?.trim() || "__assistant__"`.
fn project_of(flag: Option<&str>) -> String {
    match flag.map(js_trim) {
        Some(p) if !p.is_empty() => p.to_owned(),
        _ => ASSISTANT_PROJECT.to_owned(),
    }
}

fn items<'a>(view: &'a Value, key: &str) -> &'a [Value] {
    view[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// What `remove` acts on: a learned word, or a pair still being counted, named by its meant word.
#[derive(Debug, PartialEq, Eq)]
struct Removable {
    learned: bool,
    word: Value,
    items: Vec<String>,
}

/// `findRemovable`.
fn find_removable(view: &Value, word: &str) -> Option<Removable> {
    let learned: Vec<&Value> = items(view, "projectLearned").iter().filter(|l| same(text(l, "word"), word)).collect();
    if let Some(first) = learned.first() {
        return Some(Removable {
            learned: true,
            word: first["word"].clone(),
            items: learned.iter().map(|l| pair(l, "from", "word")).collect(),
        });
    }
    let learning: Vec<&Value> = items(view, "projectLearning").iter().filter(|c| same(text(c, "to"), word)).collect();
    learning.first().map(|first| Removable {
        learned: false,
        word: first["to"].clone(),
        items: learning.iter().map(|c| pair(c, "from", "to")).collect(),
    })
}

/// `at.slice(0, 10)`: ten UTF-16 units, as JS cuts them.
fn date_part(at: &Value) -> String {
    let units: Vec<u16> = at.as_str().unwrap_or_default().encode_utf16().take(10).collect();
    String::from_utf16_lossy(&units)
}

/// `value ?? fallback` interpolated into a template.
fn or_default(v: &Value, key: &str, fallback: &str) -> String {
    match v.get(key) {
        None | Some(Value::Null) => fallback.to_owned(),
        Some(other) => js_value_string(other),
    }
}

/// The lines `ppm speech learned list` prints.
fn learned_lines(project: &str, view: &Value) -> Vec<String> {
    let none = format!("  {C_DIM}(none){C_RESET}");
    let mut lines = vec![format!("{C_CYAN}Learned{C_RESET} ({project})")];
    let learned = items(view, "projectLearned");
    if learned.is_empty() {
        lines.push(none.clone());
    }
    for l in learned {
        lines.push(format!(
            "  {}  {C_DIM}{} · {}× · {}{C_RESET}",
            pair(l, "from", "word"),
            or_default(l, "source", "edit"),
            or_default(l, "hits", "1"),
            date_part(&l["at"])
        ));
    }
    lines.push(format!("{C_CYAN}Being learned{C_RESET}"));
    let learning = items(view, "projectLearning");
    if learning.is_empty() {
        lines.push(none);
    }
    for c in learning {
        let progress = if c["source"].as_str() == Some("chat") {
            format!("{} of 3 chats or days", js_field(c, "chats"))
        } else {
            format!("seen {}×", js_field(c, "hits"))
        };
        lines.push(format!(
            "  {}  {C_DIM}{} · {progress} · {}{C_RESET}",
            pair(c, "from", "to"),
            js_field(c, "source"),
            date_part(&c["at"])
        ));
    }
    let blocked = items(view, "projectBlocked");
    if !blocked.is_empty() {
        lines.push(format!("{C_CYAN}Undone{C_RESET} {C_DIM}(never learned again until restored){C_RESET}"));
        for b in blocked {
            let stopped = match &b["learning"] {
                Value::Array(a) => !a.is_empty(),
                Value::String(s) => !s.is_empty(),
                _ => false,
            };
            lines.push(format!(
                "  {}{}",
                pair(b, "from", "word"),
                if stopped { format!("  {C_DIM}stopped while being learned{C_RESET}") } else { String::new() }
            ));
        }
    }
    lines
}

async fn read_lists(client: &mut CliClient, project: &str) -> Value {
    let path = format!("/speech/voice-settings?project={}", encode_uri_component(project));
    request(client, "GET", &path, None, TIMEOUT, ReqOpts::default()).await
}

async fn learned(client: &mut CliClient, m: &Matches) {
    let project = project_of(m.value("--project"));
    let word = m.arg(0).unwrap_or_default();
    match m.path.get(2).map(String::as_str) {
        Some("list") => {
            let view = read_lists(client, &project).await;
            if m.flag("--json") {
                let out = json!({
                    "project": project,
                    "learned": view["projectLearned"],
                    "learning": view["projectLearning"],
                    "undone": view["projectBlocked"],
                });
                println!("{}", js_stringify(&out, Some(2)));
            } else {
                for line in learned_lines(&project, &view) {
                    println!("{line}");
                }
            }
        }
        Some("remove") => {
            let view = read_lists(client, &project).await;
            let Some(found) = find_removable(&view, word) else {
                super::fail(&format!(
                    "\"{word}\" is neither learned nor being learned in {project}. See `ppm speech learned list --project {project}`."
                ));
            };
            let body = if found.learned {
                json!({ "project": project, "removeLearned": [found.word] })
            } else {
                json!({ "project": project, "skipLearning": [found.word] })
            };
            request(client, "PUT", "/speech/voice-settings", Some(body), TIMEOUT, ReqOpts::default()).await;
            let what = if found.learned { "Undid" } else { "Stopped learning" };
            let shown = js_value_string(&found.word);
            println!(
                "{C_GREEN}✓{C_RESET} {what} {} in {project}. Put it back with `ppm speech learned restore \"{shown}\" --project {project}`.",
                found.items.join(", ")
            );
        }
        Some("restore") => {
            let view = read_lists(client, &project).await;
            let blocked: Vec<&Value> =
                items(&view, "projectBlocked").iter().filter(|b| same(text(b, "word"), word)).collect();
            let Some(first) = blocked.first() else {
                super::fail(&format!("\"{word}\" is not in {project}'s undone list."));
            };
            let body = json!({ "project": project, "restoreBlocked": [first["word"]] });
            request(client, "PUT", "/speech/voice-settings", Some(body), TIMEOUT, ReqOpts::default()).await;
            let pairs: Vec<String> = blocked.iter().map(|b| pair(b, "from", "word")).collect();
            println!("{C_GREEN}✓{C_RESET} Restored {} in {project}.", pairs.join(", "));
        }
        other => unreachable!("not a speech learned command: {other:?}"),
    }
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("status") => {
            let status = request(client, "GET", "/speech/status", None, TIMEOUT, ReqOpts::default()).await;
            if m.flag("--json") {
                println!("{}", js_stringify(&status, Some(2)));
            } else {
                for line in status_lines(&status) {
                    println!("{line}");
                }
            }
        }
        Some("install") => {
            // `opts.model ? { model } : {}`: an empty `--model ""` leaves PPM's default.
            let body = match m.value("--model").filter(|v| !v.is_empty()) {
                Some(model) => json!({ "model": model }),
                None => json!({}),
            };
            request(client, "POST", "/speech/install", Some(body), TIMEOUT, ReqOpts::default()).await;
            println!("{C_DIM}Installing...{C_RESET}");
            let status = follow_install(client).await.unwrap_or_else(|e| super::fail(&e));
            let ready = if js_truthy(&status["ready"]) { "ready" } else { "installed" };
            let model = if js_truthy(&status["model"]) {
                format!(" ({})", js_field(&status["model"], "id"))
            } else {
                String::new()
            };
            println!("{C_GREEN}✓{C_RESET} Speech to text is {ready}{model}.");
        }
        Some("remove") => {
            request(client, "POST", "/speech/uninstall", Some(json!({})), TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Removed the Whisper build and models PPM installed.");
        }
        Some("learned") => learned(client, &m).await,
        other => unreachable!("not a speech command: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn to_fixed_zero_rounds_a_half_away_from_zero_like_javascript() {
        for (x, want) in [
            (0.0, "0"),
            (-0.0, "0"),
            (0.4, "0"),
            (0.5, "1"),
            (1.5, "2"),
            (2.5, "3"),
            (-0.4, "-0"),
            (-0.5, "-1"),
            (-1.5, "-2"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
        ] {
            assert_eq!(to_fixed0(x), want, "{x}");
        }
        assert_eq!(to_fixed0(f64::NAN), "NaN");
        assert_eq!(to_fixed0(f64::INFINITY), "Infinity");
    }

    #[test]
    fn sizes_print_in_megabytes_and_a_job_names_its_phase() {
        assert_eq!(mb(1_572_864.0), "2 MB"); // 1.5 MB: a half rounds up
        assert_eq!(mb(524_288.0), "1 MB"); // 0.5 MB
        assert_eq!(mb(f64::NAN), "NaN MB");
        assert_eq!(describe_job(&json!({"phase": "download", "receivedBytes": 3_145_728, "totalBytes": 10_485_760})), "download 3 MB / 10 MB");
        assert_eq!(describe_job(&json!({"phase": "build", "receivedBytes": 5, "totalBytes": 0})), "build");
        assert_eq!(describe_job(&json!({})), "undefined");
    }

    #[test]
    fn the_status_page_has_a_line_for_each_part() {
        let ready = json!({
            "ready": true,
            "binary": {"path": "/usr/bin/whisper", "source": "PATH"},
            "model": {"id": "base", "label": "Base"},
            "installable": true,
            "models": [{"id": "tiny"}, {"id": "base"}],
        });
        assert_eq!(
            status_lines(&ready),
            [
                "Ready:   yes",
                "Binary:  /usr/bin/whisper (PATH)",
                "Model:   base — Base",
                "Models:  tiny, base",
            ]
        );
        let busy = json!({"ready": false, "install": {"phase": "download", "done": false, "receivedBytes": 0, "totalBytes": 2_097_152}, "installable": false, "installHint": "no curl", "models": []});
        assert_eq!(
            status_lines(&busy),
            [
                "Ready:   no",
                "Binary:  (none)",
                "Model:   (none)",
                "Install: download 0 MB / 2 MB",
                "\x1b[33mPPM cannot install Whisper on this machine.\x1b[0m no curl",
                "Models:  ",
            ]
        );
        let failed = json!({"install": {"done": true, "error": "boom"}, "installable": true});
        assert_eq!(status_lines(&failed)[3], "Install: failed — boom");
    }

    #[test]
    fn following_an_install_prints_a_line_at_once_then_every_fifteen_seconds() {
        let going = json!({"install": {"phase": "download", "done": false, "receivedBytes": 0, "totalBytes": 0}});
        assert_eq!(
            install_step(&going, secs(0), None),
            Step::Wait { line: Some("… download (0s)".into()), timed_out: false }
        );
        assert_eq!(install_step(&going, secs(14), Some(secs(14))), Step::Wait { line: None, timed_out: false });
        assert_eq!(
            install_step(&going, Duration::from_millis(15_500), Some(secs(15))),
            Step::Wait { line: Some("… download (16s)".into()), timed_out: false }
        );
        // Ten minutes exactly is still waiting; one millisecond more is the end of the wait.
        assert_eq!(install_step(&going, secs(600), Some(secs(1))), Step::Wait { line: None, timed_out: false });
        assert_eq!(
            install_step(&going, Duration::from_millis(600_001), Some(secs(1))),
            Step::Wait { line: None, timed_out: true }
        );
    }

    #[test]
    fn an_install_that_is_over_finishes_or_fails() {
        assert_eq!(install_step(&json!({}), secs(0), None), Step::Finished);
        assert_eq!(install_step(&json!({"install": {"done": true}}), secs(0), None), Step::Finished);
        assert_eq!(
            install_step(&json!({"install": {"done": true, "error": "no space"}}), secs(0), None),
            Step::Failed("Install failed: no space".into())
        );
        // An error on a job that is not done is not the end: `status` shows it, the loop goes on.
        assert!(matches!(
            install_step(&json!({"install": {"done": false, "error": "x"}}), secs(0), Some(secs(0))),
            Step::Wait { .. }
        ));
    }

    #[test]
    fn learned_words_match_after_trimming_and_lowercasing() {
        let view = json!({
            "projectLearned": [{"from": "gitt", "word": "Git"}, {"from": "get", "word": "git"}],
            "projectLearning": [{"from": "cube", "to": "kubectl", "source": "chat", "chats": 2}],
        });
        let found = find_removable(&view, "  GIT ").unwrap();
        assert!(found.learned);
        assert_eq!(found.word, json!("Git"));
        assert_eq!(found.items, ["gitt → Git", "get → git"]);
        let learning = find_removable(&view, "Kubectl").unwrap();
        assert!(!learning.learned);
        assert_eq!(learning.items, ["cube → kubectl"]);
        assert_eq!(find_removable(&view, "nothing"), None);
    }

    #[test]
    fn the_lists_page_shows_learned_learning_and_undone() {
        let view = json!({
            "projectLearned": [{"from": "gitt", "word": "git", "source": "chat", "hits": 4, "at": "2026-11-30T10:00:00Z"}, {"from": "a", "word": "b", "at": "2026-01-02T00:00:00Z"}],
            "projectLearning": [
                {"from": "x", "to": "y", "source": "chat", "chats": 2, "hits": 5, "at": "2026-12-01T00:00:00Z"},
                {"from": "p", "to": "q", "source": "edit", "chats": 0, "hits": 3, "at": "2026-12-02T00:00:00Z"},
            ],
            "projectBlocked": [{"from": "m", "word": "n", "learning": [{}]}, {"from": "o", "word": "p"}],
        });
        let dim = |s: &str| format!("{C_DIM}{s}{C_RESET}");
        assert_eq!(
            learned_lines("demo", &view),
            [
                format!("{C_CYAN}Learned{C_RESET} (demo)"),
                format!("  gitt → git  {}", dim("chat · 4× · 2026-11-30")),
                format!("  a → b  {}", dim("edit · 1× · 2026-01-02")),
                format!("{C_CYAN}Being learned{C_RESET}"),
                format!("  x → y  {}", dim("chat · 2 of 3 chats or days · 2026-12-01")),
                format!("  p → q  {}", dim("edit · seen 3× · 2026-12-02")),
                format!("{C_CYAN}Undone{C_RESET} {}", dim("(never learned again until restored)")),
                format!("  m → n  {}", dim("stopped while being learned")),
                "  o → p".to_owned(),
            ]
        );
        let empty = learned_lines("demo", &json!({}));
        assert_eq!(empty[1], format!("  {C_DIM}(none){C_RESET}"));
        assert_eq!(empty.len(), 4);
    }

    #[test]
    fn the_project_defaults_to_the_assistant_and_is_trimmed() {
        assert_eq!(project_of(None), "__assistant__");
        assert_eq!(project_of(Some("  ")), "__assistant__");
        assert_eq!(project_of(Some(" demo ")), "demo");
    }

    #[test]
    fn dates_are_cut_at_ten_utf16_units() {
        assert_eq!(date_part(&json!("2026-11-30T10:00:00Z")), "2026-11-30");
        assert_eq!(date_part(&json!("short")), "short");
        assert_eq!(date_part(&Value::Null), "");
        // Nine ASCII units then an astral character: only its first surrogate fits.
        assert_eq!(date_part(&json!("123456789😀")), "123456789\u{fffd}");
    }

    #[test]
    fn a_job_reads_its_byte_counts_the_way_javascript_arithmetic_does() {
        let job = |received: Value| {
            describe_job(&json!({"phase": "download", "totalBytes": 1_048_576, "receivedBytes": received}))
        };
        // A missing count is `undefined` (NaN), an explicit null is 0, text and booleans coerce.
        assert_eq!(describe_job(&json!({"phase": "download", "totalBytes": 1_048_576})), "download NaN MB / 1 MB");
        assert_eq!(describe_job(&json!({"phase": "download", "totalBytes": 1_048_576, "receivedBytes": null})), "download 0 MB / 1 MB");
        assert_eq!(job(json!("1048576")), "download 1 MB / 1 MB");
        assert_eq!(job(json!(" 0x100000 ")), "download 1 MB / 1 MB");
        assert_eq!(job(json!("")), "download 0 MB / 1 MB");
        assert_eq!(job(json!("lots")), "download NaN MB / 1 MB");
        assert_eq!(job(json!(true)), "download 0 MB / 1 MB");
        assert_eq!(job(json!([1_048_576])), "download 1 MB / 1 MB");
        // A radix literal takes no inner sign and may run past 64 bits (2^64 / 2^20 MB).
        assert_eq!(job(json!("0x+10")), "download NaN MB / 1 MB");
        assert_eq!(job(json!("0x10000000000000000")), "download 17592186044416 MB / 1 MB");
        // The total decides whether sizes show at all: text that reads as a positive number does.
        assert_eq!(describe_job(&json!({"phase": "p", "totalBytes": "2097152", "receivedBytes": 0})), "p 0 MB / 2 MB");
        assert_eq!(describe_job(&json!({"phase": "p", "totalBytes": null})), "p");
        assert_eq!(describe_job(&json!({"phase": "p"})), "p");
        assert_eq!(describe_job(&json!({"phase": "p", "totalBytes": "x"})), "p");
    }
}
