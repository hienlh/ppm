//! `settings_install` for a voice-reply model (component `tts` with `option: <model>`, or `tts:<model>`): what
//! Settings → Voice's Install and Remove do, through their routes (`POST /api/speech/tts/install|uninstall`).
//!
//! Both ask with a card, Full mode included, like every install. The model's license is on the install card (name, link,
//! use restrictions, notice, what to know), and pressing Allow there is the user's acceptance of it: only then does the
//! call send `acceptLicense`, which the route needs before it downloads anything.
use super::{exact_fact, mb, ComponentStatus, InstallOption, RunningProgress};
use crate::speech::tts::{catalog, install};
use crate::{api, Server};
use serde_json::{json, Value};

pub(super) const COMPONENT: &str = "tts";

/// `tts:<model>` → `tts` and the model as the option (an explicit `option` wins); any other value as it came.
pub(super) fn split(args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(model) = args["component"].as_str().and_then(|c| c.strip_prefix("tts:")) {
        out["component"] = json!(COMPONENT);
        if args.get("option").is_none_or(Value::is_null) {
            out["option"] = json!(model);
        }
    }
    out
}

/// Settings → Voice's own status view.
pub(super) async fn status_view(s: &Server) -> Value {
    let settings = api::db(s.clone(), |db| Ok(crate::speech::tts::settings::read(db))).await.unwrap_or_else(|_| json!({}));
    install::status(&s.home, &s.speech.tts_job, crate::speech::catalog::current_platform(), crate::speech::catalog::current_arch(), &settings, catalog::vnni_supported())
}

pub(super) fn unavailable(st: &Value) -> Option<String> {
    if st["supported"] != true {
        return Some("Voice replies have no build for this host.".into());
    }
    st["missingTool"].as_str().map(|tool| format!("PPM needs {tool} on this host to unpack a voice model."))
}

pub(super) fn options(st: &Value) -> Vec<InstallOption> {
    st["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let installed = m["installed"] == true;
            let runs_here = m["int8Supported"] != false;
            InstallOption {
                id: m["id"].as_str().unwrap_or_default().to_owned(),
                label: m["name"].as_str().unwrap_or_default().to_owned(),
                installed,
                removable: installed,
                detail: Some(format!("{} · {}{}", mb(m["downloadBytes"].as_u64().unwrap_or(0)), m["license"]["name"].as_str().unwrap_or_default(), if runs_here { "" } else { " · this CPU cannot run it" })),
            }
        })
        .collect()
}

pub(super) fn status(st: &Value, option: Option<&str>) -> ComponentStatus {
    let job = st.get("job").filter(|j| j.is_object());
    let running = job.filter(|j| j["done"] != true).map(|j| RunningProgress {
        phase: j["phase"].as_str().unwrap_or("model").to_owned(),
        received_bytes: j["receivedBytes"].as_u64().unwrap_or(0),
        total_bytes: j["totalBytes"].as_u64().unwrap_or(0),
    });
    let installed = match option {
        Some(id) => st["models"].as_array().into_iter().flatten().any(|m| m["id"].as_str() == Some(id) && m["installed"] == true),
        None => st["installed"] == true,
    };
    let error = job.and_then(|j| j["error"].as_str()).map(str::to_owned);
    ComponentStatus { installed, running, error }
}

pub(super) fn facts(st: &Value, option: Option<&str>, action: &str) -> Vec<Value> {
    let model = st["models"].as_array().and_then(|list| list.iter().find(|m| m["id"].as_str() == option));
    let name = model.and_then(|m| m["name"].as_str()).or(option).unwrap_or("?");
    if action == "uninstall" {
        return vec![exact_fact("Removes", format!("the {name} voice model from PPM's folder (parts another installed model uses stay)"), None)];
    }
    let mut out = vec![
        exact_fact("Downloads", format!("the {name} voice model ({}), and the sherpa-onnx {} library if it is not here yet", mb(model.and_then(|m| m["downloadBytes"].as_u64()).unwrap_or(0)), catalog::SHERPA_VERSION), None),
        exact_fact("From", "github.com/k2-fsa/sherpa-onnx and huggingface.co — each file checked against a pinned SHA-256", None),
        exact_fact("Into", "PPM's folder (tts)", None),
    ];
    let Some(spec) = option.and_then(catalog::model) else { return out };
    out.push(exact_fact("License", format!("{} — {}. Pressing Allow accepts it for this model.", spec.license.name, spec.license.url), Some("warning")));
    if !spec.license.restrictions.is_empty() {
        out.push(exact_fact("Use restrictions", format!("{} in the license, among them: {}", spec.license.restrictions.len(), spec.license.restrictions[0]), Some("warning")));
    }
    if !spec.license.notice.is_empty() {
        out.push(exact_fact("Notice", spec.license.notice.trim(), None));
    }
    if !spec.license.caveats.is_empty() {
        out.push(exact_fact("Good to know", spec.license.caveats.join(" "), None));
    }
    out
}

pub(super) fn route_call(action: &str, option: Option<&str>) -> (&'static str, String, Option<Value>) {
    if action == "install" {
        // The card the user pressed showed the license: that press is the acceptance the route asks for.
        ("POST", "/api/speech/tts/install".into(), Some(json!({"model": option, "acceptLicense": true})))
    } else {
        ("POST", "/api/speech/tts/uninstall".into(), Some(json!({"model": option})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tts_colon_model_names_the_model() {
        assert_eq!(split(&json!({"component": "tts:korva-tts"})), json!({"component": "tts", "option": "korva-tts"}));
        assert_eq!(split(&json!({"component": "tts:a", "option": "b"}))["option"], "b", "an explicit option wins");
        assert_eq!(split(&json!({"component": "whisper"})), json!({"component": "whisper"}));
    }

    #[test]
    fn the_install_card_carries_the_license_and_the_call_accepts_it() {
        let st = json!({"supported": true, "models": [{"id": "supertonic-3", "name": "Supertonic 3", "installed": false, "downloadBytes": 300_000_000, "license": {"name": "BigScience OpenRAIL-M"}}]});
        let facts = facts(&st, Some("supertonic-3"), "install");
        let license = facts.iter().find(|f| f["label"] == "License").expect("a License fact");
        assert!(license["value"].as_str().unwrap().contains(catalog::LICENSE_URL));
        assert!(facts.iter().any(|f| f["label"] == "Use restrictions"), "OpenRAIL-M lists use restrictions");
        assert_eq!(route_call("install", Some("supertonic-3")).2, Some(json!({"model": "supertonic-3", "acceptLicense": true})));
        assert_eq!(route_call("uninstall", Some("supertonic-3")), ("POST", "/api/speech/tts/uninstall".into(), Some(json!({"model": "supertonic-3"}))));
        assert!(!status(&st, Some("supertonic-3")).installed);
        assert_eq!(options(&st)[0].id, "supertonic-3");
        assert_eq!(unavailable(&json!({"supported": false})).as_deref(), Some("Voice replies have no build for this host."));
        assert_eq!(unavailable(&st), None);
    }
}
