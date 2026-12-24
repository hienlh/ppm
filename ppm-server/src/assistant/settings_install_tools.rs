//! `settings_install` and `settings_install_status` (`settings-installs.ts`,
//! `settings-install-tools.ts`, `settings-approval-summary.ts:installSummary`).
//!
//! Every install and every removal is a card, Full mode included — it downloads and runs a
//! program, or deletes one. What is fetched, from where, and how it is checked is each installer's
//! own; the route called is the Settings pane's own route through `settings_route`.
use super::{
    approval_broker::{self as broker, Ask, Verdict},
    settings_log::{self, NewChange},
    settings_route,
    settings_tools::{self as tools},
    settings_write::{not_approved, Answer, Refusal},
    ASSISTANT_PROJECT,
};
use crate::{api, Server};
use serde_json::{json, Value};

#[path = "settings_install_voice_reply.rs"]
mod voice_reply;

pub(crate) const INSTALL_TOOL: &str = "settings_install";
pub(crate) const INSTALL_STATUS_TOOL: &str = "settings_install_status";
pub(crate) const INSTALL_COMPONENTS: [&str; 5] = [
    "whisper",
    "language_server",
    "database_driver",
    "webrtc_relay",
    voice_reply::COMPONENT,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentId {
    Whisper,
    LanguageServer,
    DatabaseDriver,
    WebrtcRelay,
    /// A voice-reply model (`tts`, or `tts:<model>`).
    VoiceReply,
}

impl ComponentId {
    fn parse(raw: &Value) -> Option<Self> {
        match raw.as_str()? {
            "whisper" => Some(Self::Whisper),
            "language_server" => Some(Self::LanguageServer),
            "database_driver" => Some(Self::DatabaseDriver),
            "webrtc_relay" => Some(Self::WebrtcRelay),
            voice_reply::COMPONENT => Some(Self::VoiceReply),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Whisper => "whisper",
            Self::LanguageServer => "language_server",
            Self::DatabaseDriver => "database_driver",
            Self::WebrtcRelay => "webrtc_relay",
            Self::VoiceReply => voice_reply::COMPONENT,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Whisper => "Whisper speech to text",
            Self::LanguageServer => "Language server",
            Self::DatabaseDriver => "Database driver",
            Self::WebrtcRelay => "WebRTC relay (MediaMTX)",
            Self::VoiceReply => "Voice replies model",
        }
    }
    fn needs_option(self) -> bool {
        !matches!(self, Self::WebrtcRelay)
    }
    fn background(self) -> bool {
        matches!(self, Self::Whisper | Self::WebrtcRelay | Self::VoiceReply)
    }
}

#[derive(Clone, Debug)]
struct InstallOption {
    id: String,
    label: String,
    installed: bool,
    removable: bool,
    detail: Option<String>,
}

impl InstallOption {
    fn to_json(&self) -> Value {
        let mut out = json!({
            "id": self.id,
            "label": self.label,
            "installed": self.installed,
            "removable": self.removable,
        });
        if let Some(d) = &self.detail {
            out["detail"] = json!(d);
        }
        out
    }
}

#[derive(Clone, Debug)]
struct RunningProgress {
    phase: String,
    received_bytes: u64,
    total_bytes: u64,
}

impl RunningProgress {
    fn to_json(&self) -> Value {
        json!({
            "phase": self.phase,
            "receivedBytes": self.received_bytes,
            "totalBytes": self.total_bytes,
        })
    }
    fn percent(&self) -> Value {
        if self.total_bytes > 0 {
            json!(((self.received_bytes as f64 / self.total_bytes as f64) * 100.0).floor() as i64)
        } else {
            Value::Null
        }
    }
}

#[derive(Clone, Debug)]
struct ComponentStatus {
    installed: bool,
    running: Option<RunningProgress>,
    error: Option<String>,
}

/// Exact match for TS `mb = (bytes) => \`${Math.max(0.1, Math.round(bytes / 100_000) / 10)} MB\``.
fn mb(bytes: u64) -> String {
    let tenths = ((bytes as f64 / 100_000.0 + 0.5).floor() as u64).max(1);
    if tenths % 10 == 0 {
        format!("{} MB", tenths / 10)
    } else {
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}

fn exact_fact(label: &str, value: impl Into<String>, tone: Option<&str>) -> Value {
    let mut out = json!({ "label": label, "value": value.into() });
    if let Some(t) = tone {
        out["tone"] = json!(t);
    }
    out
}

pub(crate) fn install_summary(
    label: &str,
    action: &str,
    option_label: Option<&str>,
    mut facts: Vec<Value>,
) -> Value {
    let what = match option_label {
        Some(opt) => format!("{label} — {opt}"),
        None => label.to_owned(),
    };
    facts.push(exact_fact(
        "Asks because",
        if action == "install" {
            "It downloads and runs a program on this machine — asks even in Full mode"
        } else {
            "It deletes a program PPM installed, with no copy kept — asks even in Full mode"
        },
        Some("warning"),
    ));
    json!({
        "headline": if action == "install" {
            format!("Download and install {what}")
        } else {
            format!("Remove {what}")
        },
        "facts": facts,
    })
}

async fn unavailable(s: &Server, component: ComponentId) -> Option<String> {
    match component {
        ComponentId::Whisper => {
            let st = crate::speech::install::get_whisper_status(&s.speech, &s.home);
            if st["installable"] == true {
                None
            } else {
                let hint = st["installHint"].as_str().unwrap_or("");
                Some(format!("PPM cannot install Whisper on this host. {hint}").trim().to_owned())
            }
        }
        ComponentId::LanguageServer | ComponentId::DatabaseDriver => None,
        ComponentId::WebrtcRelay => {
            let st = s.remote_desktop.relay_installer.status(&s.home);
            (st["available"] != true).then(|| "MediaMTX publishes no build for this host.".into())
        }
        ComponentId::VoiceReply => voice_reply::unavailable(&voice_reply::status_view(s).await),
    }
}

async fn options(s: &Server, component: ComponentId) -> Vec<InstallOption> {
    match component {
        ComponentId::Whisper => {
            let st = crate::speech::install::get_whisper_status(&s.speech, &s.home);
            let active_id = st["model"]["id"].as_str();
            st["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| {
                    let id = m["id"].as_str().unwrap_or_default().to_owned();
                    let label = m["label"].as_str().unwrap_or_default().to_owned();
                    let bytes = m["bytes"].as_u64().unwrap_or(0);
                    let note = m["note"].as_str().unwrap_or_default();
                    let installed = active_id == Some(id.as_str());
                    InstallOption {
                        id,
                        label,
                        installed,
                        removable: installed,
                        detail: Some(format!("{} · {note}", mb(bytes))),
                    }
                })
                .collect()
        }
        ComponentId::LanguageServer => crate::lsp::catalog::availability(&s.home, None, None)
            .await
            .into_iter()
            .map(|row| InstallOption {
                id: row["id"].as_str().unwrap_or_default().to_owned(),
                label: row["displayName"].as_str().unwrap_or_default().to_owned(),
                installed: row["installed"] == true,
                removable: row["removable"] == true,
                detail: (row["installable"] != true).then(|| "not installable by PPM".into()),
            })
            .collect(),
        ComponentId::DatabaseDriver => {
            let drivers = api::db(s.clone(), |db| crate::database::list_drivers(db))
                .await
                .unwrap_or_default();
            drivers
                .into_iter()
                .map(|d| {
                    let installed = !d["installed"].is_null();
                    InstallOption {
                        id: d["id"].as_str().unwrap_or_default().to_owned(),
                        label: d["displayName"].as_str().unwrap_or_default().to_owned(),
                        installed,
                        removable: installed,
                        detail: Some(format!(
                            "{}@{}, for {}",
                            d["package"].as_str().unwrap_or_default(),
                            d["version"].as_str().unwrap_or_default(),
                            d["usedFor"].as_str().unwrap_or_default()
                        )),
                    }
                })
                .collect()
        }
        ComponentId::WebrtcRelay => vec![],
        ComponentId::VoiceReply => voice_reply::options(&voice_reply::status_view(s).await),
    }
}

async fn status(s: &Server, component: ComponentId, option: Option<&str>) -> ComponentStatus {
    match component {
        ComponentId::Whisper => {
            let st = crate::speech::install::get_whisper_status(&s.speech, &s.home);
            let job = st.get("install").filter(|j| j.is_object());
            let running = job.filter(|j| j["done"] != true).map(|j| RunningProgress {
                phase: j["phase"].as_str().unwrap_or("download").to_owned(),
                received_bytes: j["receivedBytes"].as_u64().unwrap_or(0),
                total_bytes: j["totalBytes"].as_u64().unwrap_or(0),
            });
            let installed = st["ready"] == true
                && option.is_none_or(|o| st["model"]["id"].as_str() == Some(o));
            let error = job.and_then(|j| j["error"].as_str()).map(str::to_owned);
            ComponentStatus { installed, running, error }
        }
        ComponentId::LanguageServer | ComponentId::DatabaseDriver => {
            let opts = options(s, component).await;
            let found = option.and_then(|o| opts.iter().find(|x| x.id == o));
            ComponentStatus {
                installed: found.is_some_and(|x| x.installed),
                running: None,
                error: None,
            }
        }
        ComponentId::WebrtcRelay => {
            let st = s.remote_desktop.relay_installer.status(&s.home);
            let job = st.get("job").filter(|j| j.is_object());
            let running = job.filter(|j| j["done"] != true).map(|j| RunningProgress {
                phase: "download".into(),
                received_bytes: j["receivedBytes"].as_u64().unwrap_or(0),
                total_bytes: j["totalBytes"].as_u64().unwrap_or(0),
            });
            let error = job.and_then(|j| j["error"].as_str()).map(str::to_owned);
            ComponentStatus {
                installed: st["installed"] == true,
                running,
                error,
            }
        }
        ComponentId::VoiceReply => voice_reply::status(&voice_reply::status_view(s).await, option),
    }
}

async fn facts(s: &Server, component: ComponentId, option: Option<&str>, action: &str) -> Vec<Value> {
    match component {
        ComponentId::Whisper => {
            let st = crate::speech::install::get_whisper_status(&s.speech, &s.home);
            if action == "uninstall" {
                let model = st["model"]["label"]
                    .as_str()
                    .map(|l| format!(" ({l})"))
                    .unwrap_or_default();
                return vec![exact_fact(
                    "Removes",
                    format!("Whisper and its model{model} from PPM's folder"),
                    None,
                )];
            }
            let model = st["models"]
                .as_array()
                .and_then(|list| list.iter().find(|m| m["id"].as_str() == option));
            let label = model
                .and_then(|m| m["label"].as_str())
                .or(option)
                .unwrap_or("?");
            let size = model
                .and_then(|m| m["bytes"].as_u64())
                .map(mb)
                .unwrap_or_else(|| "?".into());
            vec![
                exact_fact(
                    "Downloads",
                    format!(
                        "whisper.cpp {} (build {}) and the {label} model ({size}), plus the Silero VAD model",
                        crate::speech::catalog::WHISPER_VERSION,
                        crate::speech::catalog::WHISPER_BUILD
                    ),
                    None,
                ),
                exact_fact(
                    "From",
                    "github.com/ggml-org/whisper.cpp and huggingface.co — each file checked against a pinned SHA-256",
                    None,
                ),
                exact_fact("Into", "PPM's folder (whisper)", None),
            ]
        }
        ComponentId::LanguageServer => {
            let def = option.and_then(|id| {
                crate::lsp::socket::REGISTRY
                    .iter()
                    .find(|d| d["id"].as_str() == Some(id))
            });
            let Some(def) = def else {
                return vec![exact_fact("Server", option.unwrap_or("null"), None)];
            };
            let display = def["displayName"].as_str().unwrap_or_default();
            if action == "uninstall" {
                vec![exact_fact("Removes", format!("{display} from PPM's folder"), None)]
            } else {
                let how = def["install"]["with"]
                    .as_str()
                    .or_else(|| def["installWith"].as_str())
                    .map(|w| format!("with {w}"))
                    .unwrap_or_else(|| "not installable by PPM".into());
                vec![
                    exact_fact("Installs", format!("{display} ({how})"), None),
                    exact_fact("Into", "PPM's folder (lsp-servers)", None),
                ]
            }
        }
        ComponentId::DatabaseDriver => {
            let drivers = api::db(s.clone(), |db| crate::database::list_drivers(db))
                .await
                .unwrap_or_default();
            let found = option.and_then(|id| drivers.iter().find(|d| d["id"].as_str() == Some(id)));
            let Some(d) = found else {
                return vec![exact_fact("Driver", option.unwrap_or("null"), None)];
            };
            if action == "uninstall" {
                vec![exact_fact(
                    "Removes",
                    format!("{} from PPM's folder", d["displayName"].as_str().unwrap_or_default()),
                    None,
                )]
            } else {
                vec![exact_fact(
                    "Installs",
                    format!(
                        "{}@{} ({}) from npm, for {}",
                        d["package"].as_str().unwrap_or_default(),
                        d["version"].as_str().unwrap_or_default(),
                        d["license"].as_str().unwrap_or_default(),
                        d["usedFor"].as_str().unwrap_or_default()
                    ),
                    None,
                )]
            }
        }
        ComponentId::WebrtcRelay => {
            let st = s.remote_desktop.relay_installer.status(&s.home);
            if action == "uninstall" {
                vec![exact_fact("Removes", "the MediaMTX relay PPM installed", None)]
            } else {
                vec![exact_fact(
                    "Downloads",
                    format!(
                        "MediaMTX {} from github.com/bluenviron/mediamtx, checked against a pinned SHA-256",
                        st["pinnedVersion"].as_str().unwrap_or_default()
                    ),
                    None,
                )]
            }
        }
        ComponentId::VoiceReply => voice_reply::facts(&voice_reply::status_view(s).await, option, action),
    }
}

fn route_call(
    component: ComponentId,
    action: &str,
    option: Option<&str>,
) -> (&'static str, String, Option<Value>) {
    match (component, action) {
        (ComponentId::Whisper, "install") => ("POST", "/api/speech/install".into(), Some(json!({"model": option}))),
        (ComponentId::Whisper, _) => ("POST", "/api/speech/uninstall".into(), Some(json!({"expectedModel": option}))),
        (ComponentId::LanguageServer, "install") => ("POST", "/api/lsp/install".into(), Some(json!({"serverId": option}))),
        (ComponentId::LanguageServer, _) => ("POST", "/api/lsp/uninstall".into(), Some(json!({"serverId": option}))),
        (ComponentId::DatabaseDriver, "install") => {
            ("POST", format!("/api/db/drivers/{}/install", option.unwrap_or_default()), Some(json!({})))
        }
        (ComponentId::DatabaseDriver, _) => {
            ("DELETE", format!("/api/db/drivers/{}", option.unwrap_or_default()), None)
        }
        (ComponentId::WebrtcRelay, "install") => ("POST", "/api/remote-desktop/relay/install".into(), Some(json!({}))),
        (ComponentId::WebrtcRelay, _) => ("POST", "/api/remote-desktop/relay/uninstall".into(), Some(json!({}))),
        (ComponentId::VoiceReply, _) => voice_reply::route_call(action, option),
    }
}

fn pick_option(
    component: ComponentId,
    opts: &[InstallOption],
    raw_option: Option<&Value>,
    action: &str,
) -> Result<Option<InstallOption>, String> {
    if !component.needs_option() {
        return Ok(None);
    }
    if action == "uninstall" && raw_option.is_none() {
        let installed: Vec<&InstallOption> = opts.iter().filter(|o| o.installed).collect();
        if installed.len() == 1 {
            return Ok(Some(installed[0].clone()));
        }
    }
    let want = raw_option.and_then(Value::as_str);
    if let Some(found) = want.and_then(|w| opts.iter().find(|o| o.id == w)) {
        return Ok(Some(found.clone()));
    }
    let choices = if opts.is_empty() {
        "none on this host".to_owned()
    } else {
        opts.iter()
            .map(|o| format!("{} ({})", o.id, o.label))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(format!("`option` must be one of: {choices}."))
}

pub(crate) async fn call_status(s: &Server, args: &Value) -> Result<Value, String> {
    let on = api::db(s.clone(), |db| Ok(tools::tools_on(db)))
        .await
        .unwrap_or(false);
    if !on {
        return Err(tools::OFF.into());
    }
    let args = &voice_reply::split(args);
    let Some(component) = ComponentId::parse(&args["component"]) else {
        return Err(format!(
            "`component` must be one of: {}.",
            INSTALL_COMPONENTS.join(", ")
        ));
    };
    let option = args.get("option").and_then(Value::as_str);
    let st = status(s, component, option).await;
    let opts = options(s, component).await;
    let unavail = unavailable(s, component).await;
    let mut out = json!({
        "component": component.id(),
        "installed": st.installed,
        "running": st.running.as_ref().map(RunningProgress::to_json),
        "error": st.error,
    });
    if let Some(running) = &st.running {
        out["percent"] = running.percent();
    }
    if !opts.is_empty() {
        out["options"] = json!(opts.iter().map(InstallOption::to_json).collect::<Vec<_>>());
    }
    if let Some(why) = unavail {
        out["unavailable"] = json!(why);
    }
    Ok(out)
}

pub(crate) async fn call_install(s: &Server, session: &str, args: &Value) -> Answer {
    let on = api::db(s.clone(), |db| Ok(tools::tools_on(db)))
        .await
        .unwrap_or(false);
    if !on {
        return Err(Refusal::Text(tools::OFF.into()));
    }
    let args = &voice_reply::split(args);
    let Some(component) = ComponentId::parse(&args["component"]) else {
        return Err(Refusal::Text(format!(
            "`component` must be one of: {}.",
            INSTALL_COMPONENTS.join(", ")
        )));
    };
    let action = match args.get("action") {
        None => "install",
        Some(v) if v == "install" => "install",
        Some(v) if v == "uninstall" => "uninstall",
        Some(_) => return Err(Refusal::Text("`action` must be install or uninstall.".into())),
    };
    if action == "install" {
        if let Some(why) = unavailable(s, component).await {
            return Err(Refusal::Text(why));
        }
    }
    let opts = options(s, component).await;
    let picked = pick_option(component, &opts, args.get("option"), action).map_err(Refusal::Text)?;
    let option_id = picked.as_ref().map(|o| o.id.as_str());
    let st = status(s, component, option_id).await;
    if st.running.is_some() {
        return Err(Refusal::Text(format!(
            "An install of {} is already running. Check it with {INSTALL_STATUS_TOOL}.",
            component.label()
        )));
    }
    if action == "install" && st.installed {
        return Ok(json!({
            "outcome": "unchanged",
            "changes": [],
            "note": format!("{} is already installed.", component.label()),
        }));
    }
    if action == "uninstall" && !st.installed {
        return Ok(json!({
            "outcome": "unchanged",
            "changes": [],
            "note": format!("{} is not installed.", component.label()),
        }));
    }
    if action == "uninstall" {
        if let Some(opt) = picked.as_ref().filter(|o| !o.removable) {
            return Err(Refusal::Text(format!(
                "{} was not installed by PPM (it is on PATH or in the project), so PPM does not remove it.",
                opt.label
            )));
        }
    }

    // Read turn origin before the card waits.
    let origin = s
        .chats
        .turn_origin(ASSISTANT_PROJECT, session)
        .map_or("ppm", |o| o.change_origin());

    let card_facts = facts(s, component, option_id, action).await;
    let ask = Ask {
        tool: INSTALL_TOOL,
        input: json!({
            "component": component.id(),
            "action": action,
            "option": option_id,
        }),
        summary: install_summary(
            component.label(),
            action,
            picked.as_ref().map(|o| o.label.as_str()),
            card_facts,
        ),
        connection_id: None,
        touches_private: false,
        always_ask: Some(
            if action == "install" {
                "It downloads and runs a program on this machine"
            } else {
                "It deletes a program PPM installed"
            }
            .into(),
        ),
    };
    let verdict = broker::request(s, ASSISTANT_PROJECT, session, ask).await;
    let Verdict::Approved { auto } = verdict else {
        return Err(not_approved(
            &format!("{action} {}", component.label()),
            &verdict,
        ));
    };

    let (method, path, body) = route_call(component, action, option_id);
    let route = settings_route::in_process(s.clone());
    let res = route(method, path, body).await;
    if !res.ok {
        return Err(Refusal::Text(format!(
            "{} was not {}: {}",
            component.label(),
            if action == "install" { "installed" } else { "removed" },
            res.error_text()
        )));
    }

    let label = match &picked {
        Some(opt) => format!("{} — {}", component.label(), opt.label),
        None => component.label().to_owned(),
    };
    let key = match option_id {
        Some(id) => format!("install:{}:{id}", component.id()),
        None => format!("install:{}", component.id()),
    };
    let after_text = if action == "install" { "Installed" } else { "Removed" };
    let approval = if auto { "full" } else { "card" };
    let session_owned = session.to_owned();
    let label_db = label.clone();
    let key_db = key.clone();
    let now_ms = crate::notifications::now_ms();
    let recorded = api::db(s.clone(), move |db| {
        settings_log::record(
            db,
            &NewChange {
                session_id: Some(session_owned),
                origin,
                approval,
                kind: action,
                key: key_db,
                label: label_db,
                before: Value::Null,
                after: Value::Null,
                before_text: None,
                after_text: Some(after_text.into()),
                note: None,
                undoes: None,
            },
            now_ms,
        )
    })
    .await;

    let (row_approval, change, history_warning) = match recorded {
        Ok(row) => {
            settings_log::announce(s);
            let change = json!({
                "changeId": row["id"],
                "key": row["key"],
                "label": label,
                "before": Value::Null,
                "after": row["afterText"],
            });
            (row["approval"].clone(), change, None)
        }
        Err(err) => {
            let happened = if action == "install" && component.background() {
                "install started"
            } else if action == "install" {
                "install completed"
            } else {
                "removal completed"
            };
            let warning = format!(
                "The {happened}, but PPM could not record it in Settings → Changes history: {}",
                err.1
            );
            plog!(Warn, "assistant-settings", "", "assistant settings_install history write failed ({key}): {}", err.1);
            let change = json!({
                "changeId": Value::Null,
                "key": key,
                "label": label,
                "before": Value::Null,
                "after": after_text,
            });
            (json!(approval), change, Some(warning))
        }
    };

    if action == "install" && component.background() {
        let base_note = format!(
            "It downloads in the background; the user sees its progress. Check it with {INSTALL_STATUS_TOOL}."
        );
        let mut out = json!({
            "outcome": "installing",
            "approval": row_approval,
            "changes": [change],
            "install": { "component": component.id(), "option": option_id },
            "note": match &history_warning {
                Some(w) => format!("{base_note} {w}"),
                None => base_note,
            },
        });
        if let Some(w) = history_warning {
            out["historyRecorded"] = json!(false);
            out["historyWarning"] = json!(w);
        }
        return Ok(out);
    }
    let mut out = json!({
        "outcome": if action == "install" { "installed" } else { "uninstalled" },
        "approval": row_approval,
        "changes": [change],
    });
    if let Some(w) = history_warning {
        out["historyRecorded"] = json!(false);
        out["historyWarning"] = json!(w);
        out["note"] = json!(w);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mb_matches_ts_rounding_and_floor() {
        assert_eq!(mb(0), "0.1 MB");
        assert_eq!(mb(100_000_000), "100 MB");
        assert_eq!(mb(142_300_000), "142.3 MB");
        assert_eq!(mb(574_000_000), "574 MB");
        assert_eq!(mb(1_550_000), "1.6 MB");
    }

    #[test]
    fn install_summary_always_explains_full_mode_card() {
        let sum = install_summary(
            "Whisper speech to text",
            "install",
            Some("Base"),
            vec![exact_fact("Into", "PPM's folder (whisper)", None)],
        );
        assert_eq!(sum["headline"], "Download and install Whisper speech to text — Base");
        assert_eq!(
            sum["facts"][1],
            json!({
                "label": "Asks because",
                "value": "It downloads and runs a program on this machine — asks even in Full mode",
                "tone": "warning"
            })
        );

        let rm = install_summary("WebRTC relay (MediaMTX)", "uninstall", None, vec![]);
        assert_eq!(rm["headline"], "Remove WebRTC relay (MediaMTX)");
        assert!(rm["facts"][0]["value"]
            .as_str()
            .unwrap()
            .contains("asks even in Full mode"));
    }

    #[test]
    fn pick_option_defaults_single_installed_on_uninstall_and_rejects_unknown() {
        let opts = vec![
            InstallOption { id: "a".into(), label: "Alpha".into(), installed: false, removable: false, detail: None },
            InstallOption { id: "b".into(), label: "Beta".into(), installed: true, removable: true, detail: None },
        ];
        assert_eq!(
            pick_option(ComponentId::Whisper, &opts, None, "uninstall").unwrap().unwrap().id,
            "b"
        );
        let err = pick_option(ComponentId::Whisper, &opts, None, "install").unwrap_err();
        assert_eq!(err, "`option` must be one of: a (Alpha), b (Beta).");
        assert!(pick_option(ComponentId::WebrtcRelay, &[], None, "install").unwrap().is_none());
    }

    #[tokio::test]
    async fn status_and_install_respect_settings_tools_switch_and_validate_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path().join("ppm-home"));

        // Off by default.
        assert_eq!(
            call_status(&server, &json!({"component": "whisper"})).await.unwrap_err(),
            tools::OFF
        );
        let Err(Refusal::Text(off)) = call_install(&server, "s1", &json!({"component": "whisper"})).await else {
            panic!("expected refusal while settings_tools is off");
        };
        assert_eq!(off, tools::OFF);

        // Turn settings_tools on.
        api::db(server.clone(), |db| {
            let mut cur = super::super::settings::current(db)?;
            cur["settings_tools"] = json!(true);
            db.execute(
                "INSERT INTO settings(key, value) VALUES('assistant', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [cur.to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        // Unknown component, null action, and bad action refuse cleanly.
        let err = call_status(&server, &json!({"component": "bogus"})).await.unwrap_err();
        assert_eq!(err, "`component` must be one of: whisper, language_server, database_driver, webrtc_relay, tts.");
        for bad in [json!("repair"), json!(null)] {
            let Err(Refusal::Text(bad_action)) =
                call_install(&server, "s1", &json!({"component": "webrtc_relay", "action": bad})).await
            else {
                panic!("expected bad action refusal for {bad}");
            };
            assert_eq!(bad_action, "`action` must be install or uninstall.");
        }

        // Status works for every component.
        for comp in INSTALL_COMPONENTS {
            let st = call_status(&server, &json!({"component": comp})).await.unwrap();
            assert_eq!(st["component"], comp);
            assert!(st["installed"].is_boolean());
        }

        // Uninstalling a not-installed component answers unchanged without showing a card.
        let unch = call_install(&server, "s1", &json!({"component": "webrtc_relay", "action": "uninstall"})).await.ok().unwrap();
        assert_eq!(unch["outcome"], "unchanged");
        assert_eq!(unch["note"], "WebRTC relay (MediaMTX) is not installed.");

        // Negative check: even in Full mode on a user-started Ws turn, `settings_install` MUST NOT
        // auto-approve — it opens an approval card (which we verify became pending, then withdraw).
        api::db(server.clone(), |db| {
            let mut cur = super::super::settings::current(db)?;
            cur["permission_mode"] = json!("full");
            db.execute(
                "INSERT INTO settings(key, value) VALUES('assistant', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [cur.to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, "s1", Some(super::super::full_mode::TurnOrigin::Ws));
        let srv_withdraw = server.clone();
        let watcher = tokio::spawn(async move {
            for _ in 0..200 {
                if srv_withdraw.assistant_approvals.pending_for("s1") > 0 {
                    return srv_withdraw.assistant_approvals.withdraw_session("s1", "test-withdrawn");
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            0
        });
        let Err(Refusal::NotApproved(denied)) = call_install(
            &server,
            "s1",
            &json!({"component": "database_driver", "action": "uninstall", "option": "mysql"}),
        )
        .await
        else {
            panic!("settings_install must still ask even in Full mode");
        };
        assert_eq!(watcher.await.unwrap(), 1, "expected exactly one approval card to be shown in Full mode");
        assert_eq!(denied["outcome"], "withdrawn");
        // MySQL driver remains installed because nothing ran without card approval.
        let after = call_status(&server, &json!({"component": "database_driver", "option": "mysql"})).await.unwrap();
        assert_eq!(after["installed"], true);

        // In-process settings_route reaches the real database driver install/uninstall routes.
        let route = settings_route::in_process(server.clone());
        let rm = route("DELETE", "/api/db/drivers/mysql".into(), None).await;
        assert!(rm.ok, "DELETE /api/db/drivers/mysql failed: {rm:?}");
        assert_eq!(call_status(&server, &json!({"component": "database_driver", "option": "mysql"})).await.unwrap()["installed"], false);
        let add = route("POST", "/api/db/drivers/mysql/install".into(), Some(json!({}))).await;
        assert!(add.ok, "POST /api/db/drivers/mysql/install failed: {add:?}");
        assert_eq!(call_status(&server, &json!({"component": "database_driver", "option": "mysql"})).await.unwrap()["installed"], true);
    }

    async fn enable_settings_tools(server: &Server) {
        api::db(server.clone(), |db| {
            let mut cur = super::super::settings::current(db)?;
            cur["settings_tools"] = json!(true);
            db.execute(
                "INSERT INTO settings(key, value) VALUES('assistant', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [cur.to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    fn seed_whisper_install(home: &std::path::Path, model_id: &str) {
        let model = crate::speech::catalog::model_by_id(model_id).unwrap();
        let bin_dir = crate::speech::catalog::whisper_bin_dir(home);
        let model_dir = crate::speech::catalog::whisper_model_dir(home);
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&model_dir).unwrap();
        let cli = bin_dir.join(crate::speech::catalog::cli_name(
            crate::speech::catalog::current_platform(),
        ));
        std::fs::write(&cli, b"fake-whisper-cli").unwrap();
        std::fs::write(crate::speech::catalog::vad_model_path(home), b"fake-vad").unwrap();
        std::fs::write(model_dir.join(model.file), b"fake-model").unwrap();
    }

    #[tokio::test]
    async fn whisper_uninstall_binds_expected_model_and_refuses_if_model_changes_while_pending() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let server = crate::test_server(home.clone());
        enable_settings_tools(&server).await;
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, "s-whisper", Some(super::super::full_mode::TurnOrigin::Ws));

        seed_whisper_install(&home, "base-q5_1");
        assert_eq!(
            call_status(&server, &json!({"component": "whisper", "option": "base-q5_1"}))
                .await
                .unwrap()["installed"],
            true
        );

        // Start uninstall while `base-q5_1` is active; while the card is pending, swap to `small-q5_1`,
        // then approve the stale card. The installer's mutation guard must reject removal and preserve disk.
        let srv_swap = server.clone();
        let home_swap = home.clone();
        let approver = tokio::spawn(async move {
            for _ in 0..200 {
                let ids = srv_swap.assistant_approvals.pending_ids("s-whisper");
                if let Some(id) = ids.first() {
                    let model_dir = crate::speech::catalog::whisper_model_dir(&home_swap);
                    let base = crate::speech::catalog::model_by_id("base-q5_1").unwrap();
                    let small = crate::speech::catalog::model_by_id("small-q5_1").unwrap();
                    std::fs::remove_file(model_dir.join(base.file)).unwrap();
                    std::fs::write(model_dir.join(small.file), b"replacement-model").unwrap();
                    assert!(srv_swap.assistant_approvals.settle("s-whisper", id, true));
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            false
        });

        let Err(Refusal::Text(msg)) = call_install(
            &server,
            "s-whisper",
            &json!({"component": "whisper", "action": "uninstall"}),
        )
        .await
        else {
            panic!("expected stale Whisper uninstall approval to be refused");
        };
        assert!(approver.await.unwrap(), "expected approval card to become pending");
        assert!(
            msg.contains("base-q5_1") && msg.contains("small-q5_1") && msg.contains("nothing was removed"),
            "unexpected refusal message: {msg}"
        );

        let small_path = crate::speech::catalog::whisper_model_dir(&home)
            .join(crate::speech::catalog::model_by_id("small-q5_1").unwrap().file);
        assert!(small_path.exists(), "replacement model must remain on disk");
        let rows = api::db(server.clone(), |db| settings_log::list(db, 10, None))
            .await
            .unwrap();
        assert!(rows.is_empty(), "refused uninstall must not record a history row");

        // Also refuse when a second unapproved model appears alongside the expected model.
        let base_path = crate::speech::catalog::whisper_model_dir(&home)
            .join(crate::speech::catalog::model_by_id("base-q5_1").unwrap().file);
        std::fs::write(&base_path, b"extra-model").unwrap();
        let multi_err = crate::speech::install::uninstall_whisper_expected(
            &server.speech,
            &home,
            Some("small-q5_1"),
        )
        .unwrap_err();
        assert!(multi_err.contains("nothing was removed"), "unexpected error: {multi_err}");
        assert!(small_path.exists() && base_path.exists());
        std::fs::remove_file(&base_path).unwrap();

        // When the model does NOT change while pending, approving removes Whisper and logs the change.
        let srv_ok = server.clone();
        let ok_approver = tokio::spawn(async move {
            for _ in 0..200 {
                let ids = srv_ok.assistant_approvals.pending_ids("s-whisper");
                if let Some(id) = ids.first() {
                    assert!(srv_ok.assistant_approvals.settle("s-whisper", id, true));
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            false
        });
        let res = call_install(
            &server,
            "s-whisper",
            &json!({"component": "whisper", "action": "uninstall", "option": "small-q5_1"}),
        )
        .await
        .ok()
        .expect("matching Whisper uninstall should succeed");
        assert!(ok_approver.await.unwrap());
        assert_eq!(res["outcome"], "uninstalled");
        assert_eq!(res["approval"], "card");
        assert_eq!(res["changes"][0]["key"], "install:whisper:small-q5_1");
        assert!(!crate::speech::catalog::whisper_dir(&home).exists());

        // Direct route validation: malformed `expectedModel` returns 400, while unqualified `{}`
        // (the Settings pane's own button) still succeeds cleanly.
        let route = settings_route::in_process(server.clone());
        let bad = route("POST", "/api/speech/uninstall".into(), Some(json!({"expectedModel": ""}))).await;
        assert_eq!(bad.status, 400);
        let ui_call = route("POST", "/api/speech/uninstall".into(), Some(json!({}))).await;
        assert!(ui_call.ok, "unqualified Settings UI uninstall should still succeed: {ui_call:?}");
    }

    #[tokio::test]
    async fn approved_dispatch_returns_real_outcome_with_warning_when_history_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path().join("ppm-home"));
        enable_settings_tools(&server).await;
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, "s-hist", Some(super::super::full_mode::TurnOrigin::Ws));

        // Force `settings_log::record` to fail via a local SQLite trigger while allowing
        // `saved_driver_state` (the real installer route) to succeed cleanly.
        api::db(server.clone(), |db| {
            db.execute_batch(
                "CREATE TRIGGER fail_settings_log_insert \
                 BEFORE INSERT ON assistant_setting_changes \
                 BEGIN \
                   SELECT RAISE(ABORT, 'simulated history write failure'); \
                 END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        let srv_ok = server.clone();
        let approver = tokio::spawn(async move {
            for _ in 0..200 {
                let ids = srv_ok.assistant_approvals.pending_ids("s-hist");
                if let Some(id) = ids.first() {
                    assert!(srv_ok.assistant_approvals.settle("s-hist", id, true));
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            false
        });

        let res = call_install(
            &server,
            "s-hist",
            &json!({"component": "database_driver", "action": "uninstall", "option": "mysql"}),
        )
        .await
        .ok()
        .expect("approved installer route that succeeded must return actual outcome even if history write fails");
        assert!(approver.await.unwrap(), "expected approval card");
        assert_eq!(res["outcome"], "uninstalled");
        assert_eq!(res["approval"], "card");
        assert_eq!(res["historyRecorded"], false);
        assert_eq!(res["changes"][0]["key"], "install:database_driver:mysql");
        assert!(res["changes"][0]["changeId"].is_null());
        let warning = res["historyWarning"].as_str().unwrap_or("");
        assert!(
            warning.contains("removal completed") && warning.contains("simulated history write failure"),
            "expected explicit history warning, got: {warning}"
        );
        assert_eq!(res["note"].as_str(), Some(warning));

        // Confirm the installer route really completed its removal despite the history write error.
        let st = call_status(&server, &json!({"component": "database_driver", "option": "mysql"}))
            .await
            .unwrap();
        assert_eq!(st["installed"], false);
        let rows = api::db(server.clone(), |db| settings_log::list(db, 10, None))
            .await
            .unwrap();
        assert!(rows.is_empty());
    }
}
