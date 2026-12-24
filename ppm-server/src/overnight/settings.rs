//! A project's Overnight settings, and who may change what (ppm/162 design §5.4, §10).
//!
//! The rule that matters most: **only a person can make a night more autonomous or more expensive.** An AI caller
//! (the PPM Assistant's in-process route calls, any MCP tool) may only make it safer: lower the autonomy level,
//! switch a dangerous category back on, add to the lists, lower the caps, turn Overnight off. Nothing in code or a
//! default ever sets the level above *Off*.

use super::danger::Category;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Autonomy {
    /// The user ticks the evening card; the dangerous list is refused and queued for the morning.
    #[default]
    Off,
    /// The manager picks and runs the night's work; only the dangerous list waits for the morning.
    ManagerDecides,
    /// The manager may merge, push, deploy, migrate and touch production; only PPM's hard limits apply.
    NoLimits,
}

impl Autonomy {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Autonomy::Off => "off",
            Autonomy::ManagerDecides => "manager_decides",
            Autonomy::NoLimits => "no_limits",
        }
    }
    /// The badge every card, journal line and report shows.
    pub(crate) const fn badge(self) -> &'static str {
        match self {
            Autonomy::Off => "Off",
            Autonomy::ManagerDecides => "Manager decides",
            Autonomy::NoLimits => "No limits",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Dangerous {
    /// Categories the user switched off (everything else waits for the morning).
    pub off: Vec<Category>,
    /// Command words and paths the user added.
    pub extra_commands: Vec<String>,
    pub extra_paths: Vec<String>,
    /// What the manager added, with its reason (it may only add).
    pub manager_commands: Vec<ManagerEntry>,
    pub manager_paths: Vec<ManagerEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ManagerEntry {
    pub value: String,
    pub reason: String,
}

impl Dangerous {
    pub(crate) fn enabled(&self) -> Vec<Category> {
        Category::ALL.into_iter().filter(|c| !self.off.contains(c)).collect()
    }
    pub(crate) fn commands(&self) -> Vec<String> {
        self.extra_commands.iter().cloned().chain(self.manager_commands.iter().map(|e| e.value.clone())).collect()
    }
    pub(crate) fn paths(&self) -> Vec<String> {
        self.extra_paths.iter().cloned().chain(self.manager_paths.iter().map(|e| e.value.clone())).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub autonomy: Autonomy,
    /// When the manager is asked for the night's list.
    pub plan_at: String,
    /// When the evening card goes out.
    pub card_at: String,
    /// No answer by then = the night is skipped (level Off).
    pub answer_by: String,
    pub start_at: String,
    pub wake_at: String,
    pub max_items: u32,
    pub max_children: u32,
    pub providers: Vec<String>,
    /// Percent of a week.
    pub weekly_cap: f64,
    pub morning_reserve: f64,
    /// Percent of the 5-hour window.
    pub five_hour_stop: f64,
    pub dangerous: Dangerous,
    /// Who last changed the level, and when. Written by the server from the request's sender; a request's own value is
    /// ignored. The evening and FYI cards show it.
    pub level_set: Option<LevelSet>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct LevelSet {
    /// `user` (a person pressed Allow on the change's card), `request` (a request without the AI chat's header, which a
    /// chat's own `curl` can send too: never shown as the user) or `ai`.
    pub by: String,
    pub at: i64,
    /// Where the person pressed: `ppm` or `telegram`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            autonomy: Autonomy::Off,
            plan_at: "21:30".into(),
            card_at: "22:00".into(),
            answer_by: "00:30".into(),
            start_at: "23:30".into(),
            wake_at: "07:30".into(),
            max_items: 3,
            max_children: 2,
            providers: vec!["claude".into()],
            weekly_cap: 25.0,
            morning_reserve: 20.0,
            five_hour_stop: 90.0,
            dangerous: Dangerous::default(),
            level_set: None,
        }
    }
}

/// Latest wake time: the host's auto-update reboots it at 08:05 whatever runs.
pub(crate) const LATEST_WAKE: &str = "07:45";
/// Providers a night may run. Claude only: its chats pass every tool call through PPM's PreToolUse hook, the fence a
/// night relies on (`hook.rs`). Codex and Antigravity have no such hook yet, so a night on them would run unfenced.
pub(crate) const PROVIDERS: [&str; 1] = ["claude"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Actor {
    Person,
    Ai,
}

/// `HH:MM` → minutes after midnight.
pub(crate) fn minutes(hhmm: &str) -> Option<u32> {
    let (h, m) = hhmm.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Minutes of the night clock, where the evening counts below the morning: 21:30 < 23:30 < 00:30 < 07:30.
fn night_order(hhmm: &str) -> Option<u32> {
    minutes(hhmm).map(|m| if m >= 12 * 60 { m - 12 * 60 } else { m + 12 * 60 })
}

fn validate(s: &Settings) -> Result<(), String> {
    for (name, t) in [
        ("planAt", &s.plan_at),
        ("cardAt", &s.card_at),
        ("answerBy", &s.answer_by),
        ("startAt", &s.start_at),
        ("wakeAt", &s.wake_at),
    ] {
        night_order(t).ok_or_else(|| format!("{name} must be a time like 23:30"))?;
    }
    let o = |t: &str| night_order(t).unwrap_or(0);
    if !(o(&s.plan_at) <= o(&s.card_at) && o(&s.card_at) <= o(&s.answer_by) && o(&s.start_at) < o(&s.wake_at)) {
        return Err("the times must run plan → card → answer-by, and start before wake".into());
    }
    if o(&s.wake_at) > o(LATEST_WAKE) || o(&s.wake_at) < o("12:00") + 1 {
        return Err(format!("wakeAt must be in the night and no later than {LATEST_WAKE} (the 08:05 reboot)"));
    }
    if !(1..=10).contains(&s.max_items) || !(1..=3).contains(&s.max_children) {
        return Err("maxItems must be 1–10 and maxChildren 1–3".into());
    }
    if s.providers.is_empty() || s.providers.iter().any(|p| !PROVIDERS.contains(&p.as_str())) {
        return Err("providers must be claude: Codex and Antigravity have no hook PPM can fence a night with yet".into());
    }
    for (name, v) in [("weeklyCap", s.weekly_cap), ("morningReserve", s.morning_reserve), ("fiveHourStop", s.five_hour_stop)] {
        if !(0.0..=100.0).contains(&v) || !v.is_finite() {
            return Err(format!("{name} must be 0–100"));
        }
    }
    let d = &s.dangerous;
    if d.off.contains(&Category::Custom) {
        return Err("the custom list cannot be switched off; empty it instead".into());
    }
    for e in d.extra_commands.iter().chain(&d.extra_paths).chain(d.manager_commands.iter().map(|e| &e.value)).chain(d.manager_paths.iter().map(|e| &e.value)) {
        if e.trim().is_empty() || e.len() > 200 {
            return Err("list entries must be 1–200 characters".into());
        }
    }
    Ok(())
}

/// The settings after `actor` asks for `new`, or why not. `confirmed`: the request carried the project's name as
/// `confirm`, which a person types in Settings; the two riskiest changes need it even from a person, because a request
/// that merely lacks the AI-chat header is not proof that a person sent it.
/// Raising the level to No limits, or switching a dangerous category off.
pub(crate) fn needs_confirm(old: &Settings, new: &Settings) -> bool {
    (new.autonomy == Autonomy::NoLimits && old.autonomy != Autonomy::NoLimits)
        || new.dangerous.off.iter().any(|c| !old.dangerous.off.contains(c))
}

/// Every way `new` lets a night do more than `old` (review M2 round 3): `(what an AI is told it may not do, the line a
/// person reads on the card)`. Empty when `new` is no looser. A request that loosens anything is never saved as it is:
/// from an AI it is refused, otherwise it becomes a card a person must press (`super::raise`).
pub(crate) fn loosenings(old: &Settings, new: &Settings) -> Vec<(&'static str, String)> {
    // Each line names one raised field with its old and new value: the card is what the person decides on.
    let mut out = Vec::new();
    if new.enabled && !old.enabled {
        out.push(("turn Overnight on", "Overnight for this project: Off → On.".to_owned()));
    }
    if new.autonomy > old.autonomy {
        let warn = if new.autonomy == Autonomy::NoLimits {
            ": night chats may push, merge, deploy and do everything on the dangerous list without asking"
        } else {
            ": the manager starts the night's work without the evening card"
        };
        out.push(("raise the autonomy level", format!("Level [{}] → [{}]{warn}.", old.autonomy.badge(), new.autonomy.badge())));
    }
    if new.weekly_cap > old.weekly_cap {
        out.push(("raise a budget cap", format!("Budget: {}% → {}% of the week.", old.weekly_cap, new.weekly_cap)));
    }
    if new.five_hour_stop > old.five_hour_stop {
        out.push(("raise a budget cap", format!("Stop at this share of the 5-hour window: {}% → {}%.", old.five_hour_stop, new.five_hour_stop)));
    }
    if new.morning_reserve < old.morning_reserve {
        out.push(("lower the morning reserve", format!("Morning reserve: {}% → {}%.", old.morning_reserve, new.morning_reserve)));
    }
    if new.max_items > old.max_items {
        out.push(("let the night do more", format!("Items a night: {} → {}.", old.max_items, new.max_items)));
    }
    if new.max_children > old.max_children {
        out.push(("let the night do more", format!("Chats per item: {} → {}.", old.max_children, new.max_children)));
    }
    if new.providers.iter().any(|p| !old.providers.contains(p)) {
        out.push(("let the night do more", format!("Providers: {} → {}.", old.providers.join(", "), new.providers.join(", "))));
    }
    let (o, n) = (&old.dangerous, &new.dangerous);
    for c in n.off.iter().filter(|c| !o.off.contains(c)) {
        out.push(("switch a dangerous category off", format!("Dangerous category \"{}\": waits for the morning → night chats may do it without asking.", c.label())));
    }
    // Each list on its own: an entry moved from the commands to the paths no longer matches a command (review n1).
    let gone_from = |o: &[String], n: &[String]| o.iter().filter(|c| !n.contains(c)).cloned().collect::<Vec<String>>();
    let gone_entry = |o: &[ManagerEntry], n: &[ManagerEntry]| {
        o.iter().filter(|e| !n.iter().any(|m| m.value == e.value)).map(|e| e.value.clone()).collect::<Vec<String>>()
    };
    let gone: Vec<String> = [
        gone_from(&o.extra_commands, &n.extra_commands),
        gone_from(&o.extra_paths, &n.extra_paths),
        gone_entry(&o.manager_commands, &n.manager_commands),
        gone_entry(&o.manager_paths, &n.manager_paths),
    ]
    .concat();
    if !gone.is_empty() {
        out.push(("remove an entry from the dangerous list", format!("No longer on the dangerous list: {}.", gone.join(", "))));
    }
    if [&new.plan_at, &new.card_at, &new.answer_by, &new.start_at, &new.wake_at] != [&old.plan_at, &old.card_at, &old.answer_by, &old.start_at, &old.wake_at]
        && (night_order(&new.start_at) < night_order(&old.start_at) || night_order(&new.wake_at) > night_order(&old.wake_at))
    {
        out.push(("make the night longer", format!("The night: {}–{} → {}–{}.", old.start_at, old.wake_at, new.start_at, new.wake_at)));
    }
    out
}

/// What a request with no AI header needs a person's press for: every loosening, and entries recorded as the manager's
/// (adding one only refuses more, but a request is not the manager and must not write in its name).
pub(crate) fn card_lines(old: &Settings, new: &Settings) -> Vec<String> {
    let mut lines: Vec<String> = loosenings(old, new).into_iter().map(|(_, line)| line).collect();
    let (o, n) = (&old.dangerous, &new.dangerous);
    let added: Vec<&str> = n
        .manager_commands
        .iter()
        .chain(&n.manager_paths)
        .filter(|e| !o.manager_commands.contains(e) && !o.manager_paths.contains(e))
        .map(|e| e.value.as_str())
        .collect();
    if !added.is_empty() {
        lines.push(format!("Recorded as added by the manager: {}.", added.join(", ")));
    }
    lines
}

pub(crate) fn apply(old: &Settings, new: Settings, actor: Actor, confirmed: bool) -> Result<Settings, String> {
    validate(&new)?;
    if actor == Actor::Person {
        if needs_confirm(old, &new) && !confirmed {
            return Err("No limits, and switching a dangerous category off, need the project's name typed to confirm (`confirm`).".into());
        }
        return Ok(new);
    }
    if let Some((what, _)) = loosenings(old, &new).first() {
        return Err(format!("only a person can {what}; ask the user to change it in Settings → Overnight"));
    }
    let (o, n) = (&old.dangerous, &new.dangerous);
    if n.extra_commands != o.extra_commands || n.extra_paths != o.extra_paths {
        return Err("only a person can edit the user's own entries (add to the manager's list instead); ask the user to change it in Settings → Overnight".into());
    }
    if n.manager_commands.iter().chain(&n.manager_paths).any(|e| e.reason.trim().is_empty()) {
        return Err("each entry the manager adds needs a reason".into());
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_and_valid() {
        let s = Settings::default();
        assert!(!s.enabled);
        assert_eq!(s.autonomy, Autonomy::Off);
        assert_eq!(s.dangerous.enabled().len(), Category::ALL.len());
        assert_eq!(validate(&s), Ok(()));
        // An empty JSON object reads as the defaults: a stored row from an older build never raises anything.
        let parsed: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, s);
        let level: Settings = serde_json::from_str(r#"{"autonomy":"no_limits"}"#).unwrap();
        assert_eq!(level.autonomy, Autonomy::NoLimits);
    }

    #[test]
    fn only_a_person_raises() {
        let old = Settings { enabled: true, ..Settings::default() };
        let raised = Settings { autonomy: Autonomy::NoLimits, ..old.clone() };
        assert!(apply(&old, raised.clone(), Actor::Ai, false).unwrap_err().contains("only a person"));
        assert_eq!(apply(&old, raised.clone(), Actor::Person, true).unwrap().autonomy, Autonomy::NoLimits);
        // A request that only lacks the AI-chat header (a chat's own curl) is not enough: No limits needs the name.
        assert!(apply(&old, raised.clone(), Actor::Person, false).unwrap_err().contains("confirm"));
        // Lowering is fine for anyone.
        let lowered = Settings { autonomy: Autonomy::Off, ..raised.clone() };
        assert!(apply(&raised, lowered, Actor::Ai, false).is_ok());
        // Turning on, switching a category off, removing an entry, raising a cap: person only.
        let off = Settings::default();
        assert!(apply(&off, Settings { enabled: true, ..off.clone() }, Actor::Ai, false).is_err());
        let mut no_push = old.clone();
        no_push.dangerous.off.push(Category::Push);
        assert!(apply(&old, no_push.clone(), Actor::Ai, false).is_err());
        assert!(apply(&no_push, old.clone(), Actor::Ai, false).is_ok(), "switching a category back on is safer");
        assert!(apply(&old, Settings { weekly_cap: 50.0, ..old.clone() }, Actor::Ai, false).is_err());
        assert!(apply(&old, Settings { weekly_cap: 10.0, ..old.clone() }, Actor::Ai, false).is_ok());
        assert!(apply(&old, Settings { wake_at: "07:45".into(), ..old.clone() }, Actor::Ai, false).is_err());
    }

    #[test]
    fn the_manager_only_adds_with_a_reason() {
        let old = Settings::default();
        let mut add = old.clone();
        add.dangerous.manager_paths.push(ManagerEntry { value: "migrations/".into(), reason: "schema".into() });
        assert!(apply(&old, add.clone(), Actor::Ai, false).is_ok());
        let mut no_reason = old.clone();
        no_reason.dangerous.manager_paths.push(ManagerEntry { value: "x".into(), reason: " ".into() });
        assert!(apply(&old, no_reason, Actor::Ai, false).is_err());
        assert!(apply(&add, old.clone(), Actor::Ai, false).is_err(), "removing needs a person");
        let mut user = old.clone();
        user.dangerous.extra_commands.push("seed".into());
        assert!(apply(&old, user.clone(), Actor::Ai, false).is_err());
        // Review n1 round 4: an entry moved to the other list no longer matches as it did, so it is a removal.
        let mut moved = old.clone();
        moved.dangerous.extra_paths.push("seed".into());
        assert!(loosenings(&user, &moved).iter().any(|(_, l)| l.contains("No longer on the dangerous list: seed")));
        let mut manager_moved = add.clone();
        manager_moved.dangerous.manager_commands = std::mem::take(&mut manager_moved.dangerous.manager_paths);
        assert!(!loosenings(&add, &manager_moved).is_empty());
    }

    #[test]
    fn times_and_limits_are_checked() {
        let s = Settings::default();
        assert!(apply(&s, Settings { wake_at: "08:30".into(), ..s.clone() }, Actor::Person, true).is_err());
        assert!(apply(&s, Settings { start_at: "08:00".into(), ..s.clone() }, Actor::Person, true).is_err());
        assert!(apply(&s, Settings { plan_at: "7pm".into(), ..s.clone() }, Actor::Person, true).is_err());
        assert!(apply(&s, Settings { providers: vec!["gemini".into()], ..s.clone() }, Actor::Person, true).is_err());
        // No fence on Codex or Antigravity yet (review nit): a person cannot add them either.
        for p in ["codex", "antigravity"] {
            let err = apply(&s, Settings { providers: vec!["claude".into(), p.into()], ..s.clone() }, Actor::Person, true).unwrap_err();
            assert!(err.contains("no hook"), "{err}");
        }
        let mut custom_off = s.clone();
        custom_off.dangerous.off.push(Category::Custom);
        assert!(apply(&s, custom_off, Actor::Person, true).is_err());
        assert_eq!(minutes("23:30"), Some(1410));
        assert_eq!(minutes("24:00"), None);
    }

    /// The raise card is what the person decides on: one line per raised field, its old value and its new one.
    #[test]
    fn each_raised_field_is_named_with_its_old_and_new_value() {
        let old = Settings { dangerous: Dangerous { extra_commands: vec!["terraform".into()], ..Dangerous::default() }, ..Settings::default() };
        let new = Settings {
            enabled: true,
            autonomy: Autonomy::ManagerDecides,
            weekly_cap: 60.0,
            five_hour_stop: 95.0,
            morning_reserve: 5.0,
            max_items: 5,
            max_children: 3,
            providers: vec!["claude".into(), "codex".into()],
            start_at: "22:30".into(),
            wake_at: "07:45".into(),
            dangerous: Dangerous { off: vec![Category::Push], ..Dangerous::default() },
            ..Settings::default()
        };
        let lines = card_lines(&old, &new).join("\n");
        for want in [
            "Overnight for this project: Off → On.",
            "Level [Off] → [Manager decides]",
            "Budget: 25% → 60% of the week.",
            "Stop at this share of the 5-hour window: 90% → 95%.",
            "Morning reserve: 20% → 5%.",
            "Items a night: 3 → 5.",
            "Chats per item: 2 → 3.",
            "Providers: claude → claude, codex.",
            "The night: 23:30–07:30 → 22:30–07:45.",
            "waits for the morning → night chats may do it without asking.",
            "No longer on the dangerous list: terraform.",
        ] {
            assert!(lines.contains(want), "missing {want:?} in:\n{lines}");
        }
        assert!(card_lines(&new, &old).is_empty(), "lowering every field raises nothing");
    }
}
