//! Which installed model reads, in which voice (ppm/177). Two questions, kept apart:
//!
//! - [`default_reads`]: before any language is known. What Settings shows ("Reads with"), its Listen preview and the
//!   status fields describe. Never used to read an answer.
//! - [`resolve`]: once the language of an answer's opening is known. The only place that asks which model can read
//!   which language, so detecting the language never drops one some installed model could read.
//!
//! Both take whether this CPU has VNNI ([`catalog::vnni_supported`]): without it a model that needs it is never read
//! with, and choosing it reads with its stand-in ([`catalog::for_cpu`]) when that is installed.
use super::catalog::{self, ModelSpec};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reads {
    pub model: &'static ModelSpec,
    pub sid: i64,
}

impl PartialEq for ModelSpec {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for ModelSpec {}

impl Reads {
    pub(crate) fn view(&self) -> Value {
        serde_json::json!({"model": self.model.id, "sid": self.sid})
    }
}

/// Why no model reads an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    /// No model is installed.
    NotInstalled,
    /// Models are installed, but none reads this language.
    Language,
}

impl Reason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Reason::NotInstalled => "not_installed",
            Reason::Language => "language",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    pub reason: Reason,
    pub lang: String,
}

/// The model the settings row chose (Supertonic 3 when it names none).
pub(crate) fn chosen_model(settings: &Value) -> &'static ModelSpec {
    settings["model"].as_str().and_then(catalog::model).unwrap_or(catalog::MODELS[0])
}

fn chosen_sid(settings: &Value) -> i64 {
    settings["sid"].as_i64().unwrap_or(0)
}

fn fallback(installed: &[&'static ModelSpec]) -> Option<&'static ModelSpec> {
    installed.iter().copied().find(|m| m.id == catalog::MODEL_ID)
}

/// The chosen model as this CPU can read it, and the installed models it can read with.
fn on_cpu(chosen: &'static ModelSpec, installed: &[&'static ModelSpec], vnni: bool) -> (&'static ModelSpec, Vec<&'static ModelSpec>) {
    (catalog::for_cpu(chosen, vnni), installed.iter().copied().filter(|m| vnni || !m.needs_vnni).collect())
}

/// Before the language is known: the chosen model in the chosen voice when installed, else Supertonic 3 in its own
/// default voice when installed, else none.
pub(crate) fn default_reads(settings: &Value, installed: &[&'static ModelSpec], vnni: bool) -> Option<Reads> {
    default_reads_of(chosen_model(settings), chosen_sid(settings), installed, vnni)
}

fn default_reads_of(chosen: &'static ModelSpec, sid: i64, installed: &[&'static ModelSpec], vnni: bool) -> Option<Reads> {
    let (chosen, installed) = on_cpu(chosen, installed, vnni);
    let installed = &installed[..];
    if installed.contains(&chosen) {
        return Some(Reads { model: chosen, sid });
    }
    fallback(installed).map(|m| Reads { model: m, sid: i64::from(m.default_voice) })
}

/// For an answer in `lang`: the chosen model when installed and it reads `lang`, else Supertonic 3 when installed and
/// it does (in Supertonic's default voice, never the chosen model's: its voice 24 is not one of Supertonic's ten), else
/// why not.
pub(crate) fn resolve(settings: &Value, installed: &[&'static ModelSpec], lang: &str, vnni: bool) -> Result<Reads, Refused> {
    resolve_of(chosen_model(settings), chosen_sid(settings), installed, lang, vnni)
}

fn resolve_of(chosen: &'static ModelSpec, sid: i64, installed: &[&'static ModelSpec], lang: &str, vnni: bool) -> Result<Reads, Refused> {
    let (chosen, installed) = on_cpu(chosen, installed, vnni);
    let installed = &installed[..];
    if installed.contains(&chosen) && chosen.speaks(lang) {
        return Ok(Reads { model: chosen, sid });
    }
    if let Some(m) = fallback(installed).filter(|m| m.speaks(lang)) {
        return Ok(Reads { model: m, sid: i64::from(m.default_voice) });
    }
    let reason = if installed.is_empty() { Reason::NotInstalled } else { Reason::Language };
    Err(Refused { reason, lang: lang.to_owned() })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::speech::tts::catalog::{License, LicenseKind, Voice, SUPERTONIC};
    use serde_json::json;

    /// A Vietnamese/English model with 30 voices, standing in for VieNeu until it is in the catalog.
    pub(crate) static VI_EN: ModelSpec = VI_EN_FIELDS;

    /// [`VI_EN`]'s fields, for tests that make up models of their own.
    pub(crate) const VI_EN_FIELDS: ModelSpec = ModelSpec {
        id: "test-vi-en",
        engine: super::super::catalog::Engine::Supertonic,
        name: "Test vi/en",
        langs: &["vi", "en"],
        voices: &[Voice { sid: 0, name: "A", gender: "female" }; 30],
        default_voice: 3,
        sample_rate: 48_000,
        license: License { id: "apache-2.0", name: "Apache 2.0", url: "https://example.invalid", kind: LicenseKind::OpenRail, restrictions: &[], notice: "", caveats: &[] },
        components: &[],
        files: &super::super::catalog::SUPERTONIC_FILES,
        needs_mb: 1_000,
        timeout_factor: 3,
        high_steps: 8,
        needs_vnni: false,
        cpu_note: "",
    };

    fn settings_for(model: &str, sid: i64) -> Value {
        json!({"model": model, "sid": sid})
    }

    #[test]
    fn a_japanese_answer_with_vieneu_chosen_falls_back_to_supertonic_in_its_own_voice_or_says_why_not() {
        assert_eq!(resolve_of(&VI_EN, 24, &[&VI_EN, &SUPERTONIC], "ja", true), Ok(Reads { model: &SUPERTONIC, sid: 0 }));
        assert_eq!(resolve_of(&VI_EN, 24, &[&VI_EN], "ja", true), Err(Refused { reason: Reason::Language, lang: "ja".into() }));
        assert_eq!(resolve_of(&VI_EN, 24, &[&VI_EN, &SUPERTONIC], "vi", true), Ok(Reads { model: &VI_EN, sid: 24 }));
        assert_eq!(resolve_of(&VI_EN, 24, &[&SUPERTONIC], "vi", true), Ok(Reads { model: &SUPERTONIC, sid: 0 }), "chosen but not installed");
        assert_eq!(resolve_of(&VI_EN, 24, &[], "vi", true), Err(Refused { reason: Reason::NotInstalled, lang: "vi".into() }));
    }

    #[test]
    fn supertonic_chosen_reads_its_languages_in_the_chosen_voice() {
        let s = settings_for("supertonic-3", 7);
        assert_eq!(resolve(&s, &[&SUPERTONIC], "vi", true), Ok(Reads { model: &SUPERTONIC, sid: 7 }));
        assert_eq!(resolve(&s, &[&SUPERTONIC], "zh", true), Err(Refused { reason: Reason::Language, lang: "zh".into() }));
        assert_eq!(resolve(&s, &[], "vi", true), Err(Refused { reason: Reason::NotInstalled, lang: "vi".into() }));
        assert_eq!(resolve(&json!({}), &[&SUPERTONIC], "en", true), Ok(Reads { model: &SUPERTONIC, sid: 0 }), "a row naming no model reads with Supertonic");
    }

    #[test]
    fn the_default_needs_no_language_and_falls_back_to_supertonics_default_voice() {
        assert_eq!(default_reads(&settings_for("supertonic-3", 7), &[&SUPERTONIC], true), Some(Reads { model: &SUPERTONIC, sid: 7 }));
        assert_eq!(default_reads_of(&VI_EN, 24, &[&VI_EN, &SUPERTONIC], true), Some(Reads { model: &VI_EN, sid: 24 }));
        assert_eq!(default_reads_of(&VI_EN, 24, &[&SUPERTONIC], true), Some(Reads { model: &SUPERTONIC, sid: 0 }));
        assert_eq!(default_reads(&settings_for("gone", 7), &[&SUPERTONIC], true), Some(Reads { model: &SUPERTONIC, sid: 7 }), "an unknown id is Supertonic itself");
        assert_eq!(default_reads(&settings_for("supertonic-3", 7), &[], true), None);
        assert_eq!(Reads { model: &SUPERTONIC, sid: 2 }.view(), json!({"model": "supertonic-3", "sid": 2}));
        assert_eq!(Reason::NotInstalled.as_str(), "not_installed");
    }

    #[test]
    fn int8_chosen_on_a_cpu_without_vnni_reads_with_fp32_in_the_same_voice_and_never_with_int8() {
        use crate::speech::tts::catalog::{VIENEU_TURBO as FP32, VIENEU_TURBO_INT8 as INT8};
        let s = settings_for(INT8.id, 11);
        // With VNNI, int8 reads as chosen.
        assert_eq!(default_reads(&s, &[&INT8, &FP32, &SUPERTONIC], true), Some(Reads { model: &INT8, sid: 11 }));
        assert_eq!(resolve(&s, &[&INT8], "vi", true), Ok(Reads { model: &INT8, sid: 11 }));
        // Without: fp32 when installed, keeping voice 11 (the two share their voices).
        assert_eq!(default_reads(&s, &[&INT8, &FP32, &SUPERTONIC], false), Some(Reads { model: &FP32, sid: 11 }));
        assert_eq!(resolve(&s, &[&INT8, &FP32], "en", false), Ok(Reads { model: &FP32, sid: 11 }));
        // No fp32: Supertonic in its own voice when installed, as for any chosen model not installed; else nothing.
        assert_eq!(default_reads(&s, &[&INT8, &SUPERTONIC], false), Some(Reads { model: &SUPERTONIC, sid: 0 }));
        assert_eq!(resolve(&s, &[&INT8, &SUPERTONIC], "vi", false), Ok(Reads { model: &SUPERTONIC, sid: 0 }));
        assert_eq!(default_reads(&s, &[&INT8], false), None);
        assert_eq!(resolve(&s, &[&INT8], "vi", false), Err(Refused { reason: Reason::NotInstalled, lang: "vi".into() }), "int8 alone cannot read here");
        // Another model chosen: int8 is never its fallback either.
        assert_eq!(default_reads(&settings_for("gone", 3), &[&INT8], false), None);
        assert_eq!(default_reads(&settings_for(FP32.id, 5), &[&INT8, &FP32], false), Some(Reads { model: &FP32, sid: 5 }));
    }
}
