//! How a project's chat findings are told: one unattended wake of its manager chat; when the manager cannot be woken —
//! none, or its wake budget is spent — one Assistant card says the same instead (its phone copy waits out quiet hours).
//! A busy manager is asked again each tick, and after [`MAX_BUSY_TRIES`] tries the card goes out instead.
use super::findings::{card_text, finding_key, wake_lines, Finding};
use crate::assistant::telegram::{ports::BoxFut, tasks_deck::format_task_ref};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Ticks a finding waits for a busy manager before it goes out as a card instead.
pub(crate) const MAX_BUSY_TRIES: u32 = 15;

/// How a wake of the manager went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WakeOutcome {
    Sent,
    /// A turn runs or a card is up in the manager chat, or another wake of it is on its way.
    Busy,
    /// The wake budget is spent.
    Budget,
    /// The project has no manager chat.
    NoSession,
    Failed(String),
}

/// What the teller does to tell.
pub(crate) trait TellerEnv: Send + Sync {
    fn project_name(&self, project_key: &str) -> String;
    fn manager_of(&self, project_key: &str) -> Option<String>;
    fn wake(&self, project_key: &str, lines: Vec<String>) -> BoxFut<WakeOutcome>;
    /// `tasks`: which tasks the card is about and the chat on each, for an "Open chat" per task.
    fn post_card(&self, project_key: &str, project_name: &str, manager: Option<String>, title: String, body: String, tasks: Vec<Value>);
}

/// Findings not told yet because the manager was busy, by [`finding_key`]: tries so far.
#[derive(Default)]
pub(crate) struct Teller {
    pub(crate) retry: HashMap<String, u32>,
}

impl Teller {
    /// Tells one project's findings; `on_told` hears each finding that went out (wake or card).
    pub(crate) async fn tell<E: TellerEnv + ?Sized>(&mut self, env: &E, project_key: &str, findings: Vec<Finding>, on_told: &(dyn Fn(&Finding) + Sync)) {
        let project_name = env.project_name(project_key);
        let tries = findings.iter().map(|f| self.retry.get(&finding_key(f)).copied().unwrap_or(0)).max().unwrap_or(0);
        if tries >= MAX_BUSY_TRIES {
            let why = format!("The manager chat has been busy for {tries} minutes, so PPM did not wake it.");
            let manager = env.manager_of(project_key);
            return self.card(env, project_key, &project_name, findings, &why, manager, on_told);
        }
        match env.wake(project_key, wake_lines(&findings, &project_name)).await {
            WakeOutcome::Sent => self.told(&findings, on_told),
            WakeOutcome::Budget => {
                let manager = env.manager_of(project_key);
                self.card(env, project_key, &project_name, findings, "PPM did not wake the manager: its send budget is used up for now.", manager, on_told)
            }
            WakeOutcome::NoSession => {
                self.card(env, project_key, &project_name, findings, "This project has no manager chat to look into it.", None, on_told)
            }
            // Busy, or the wake failed: nothing was told; ask again at the next tick.
            WakeOutcome::Busy | WakeOutcome::Failed(_) => {
                for f in &findings {
                    *self.retry.entry(finding_key(f)).or_insert(0) += 1;
                }
            }
        }
    }

    fn told(&mut self, findings: &[Finding], on_told: &(dyn Fn(&Finding) + Sync)) {
        for f in findings {
            on_told(f);
            self.retry.remove(&finding_key(f));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn card<E: TellerEnv + ?Sized>(&mut self, env: &E, project_key: &str, project_name: &str, findings: Vec<Finding>, why: &str, manager: Option<String>, on_told: &(dyn Fn(&Finding) + Sync)) {
        let (title, body) = card_text(&findings, project_name, why);
        let tasks = findings
            .iter()
            .filter_map(|f| {
                let t = f.task.as_ref()?;
                let title = t.title.split_whitespace().collect::<Vec<_>>().join(" ");
                Some(json!({"taskId": t.id, "sessionId": f.session_id, "ref": format_task_ref(t.number, project_name), "title": super::findings::cut16(&title, 200)}))
            })
            .collect();
        env.post_card(project_key, project_name, manager, title, body, tasks);
        self.told(&findings, on_told);
    }
}
