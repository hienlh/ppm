//! The reminder on a clock: once a day per project, outside the user's quiet hours, the tasks waiting on the user with
//! nothing in front of them go to the project's manager in one unattended wake. When the manager cannot be woken (no
//! manager chat, or its wake budget is spent), or stays busy for [`MAX_BUSY_TRIES`] ticks, one Assistant card says the
//! same to the user instead.
use super::plan::{self, ProjectNudge, Told};
use crate::{
    assistant::telegram::ports::BoxFut,
    tasks::{child_alerts::teller::WakeOutcome, waiting_on_me::WaitingTask},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Ticks a busy manager is asked again before the card goes out instead.
pub(crate) const MAX_BUSY_TRIES: u32 = 12;

/// What the runner reads at a tick.
pub(crate) struct Snapshot {
    /// Open tasks waiting on the user, oldest wait first, with `covered` set.
    pub tasks: Vec<WaitingTask>,
    /// What was told about each task so far, by task id.
    pub told: HashMap<String, Told>,
    /// Projects already reminded on the local day `today`.
    pub reminded_today: HashSet<String>,
    pub today: String,
    /// The user's quiet hours are on now.
    pub quiet: bool,
    /// The Assistant setting `waiting_task_reminders` (default on).
    pub enabled: bool,
}

/// Everything the runner reads and does, so a test replays it.
pub(crate) trait Env: Send + Sync {
    fn now(&self) -> i64;
    /// `None` when the store cannot be read now (tried again at the next tick).
    fn read(&self, now: i64) -> Option<Snapshot>;
    fn manager_of(&self, project_key: &str) -> Option<String>;
    fn wake(&self, project_key: &str, lines: Vec<String>) -> BoxFut<WakeOutcome>;
    fn post_card(&self, nudge: &ProjectNudge, manager: Option<String>, title: String, body: String);
    /// Records that these tasks were told at `now`.
    fn record(&self, nudge: &ProjectNudge, now: i64);
}

pub(crate) struct Runner {
    env: Arc<dyn Env>,
    /// Busy ticks so far, by project key. Held for a whole tick: a tick that finds the previous one still running
    /// does nothing.
    busy: tokio::sync::Mutex<HashMap<String, u32>>,
}

impl Runner {
    pub(crate) fn new(env: Arc<dyn Env>) -> Arc<Self> {
        Arc::new(Self { env, busy: tokio::sync::Mutex::default() })
    }

    /// Reminds what is due now. Never fails: a project not told is tried again at the next tick.
    pub(crate) async fn tick(&self) {
        let Ok(mut busy) = self.busy.try_lock() else { return };
        let env = &*self.env;
        let now = env.now();
        let Some(snap) = env.read(now) else { return };
        if snap.quiet || !snap.enabled {
            return;
        }
        let due = plan::plan(&snap.tasks, &snap.told, &snap.reminded_today, now, &snap.today);
        busy.retain(|key, _| due.iter().any(|p| &p.project_key == key));
        for p in due {
            let tries = busy.get(&p.project_key).copied().unwrap_or(0);
            if tries >= MAX_BUSY_TRIES {
                let why = format!("Its manager chat stayed busy for {} minutes, so PPM did not wake it.", tries * 5);
                self.card(&p, &why, env.manager_of(&p.project_key), now);
                busy.remove(&p.project_key);
                continue;
            }
            match env.wake(&p.project_key, plan::wake_lines(&p, now)).await {
                WakeOutcome::Sent => {
                    env.record(&p, now);
                    busy.remove(&p.project_key);
                }
                WakeOutcome::Budget => {
                    let why = "PPM did not wake the project's manager: its send budget is used up for now.";
                    self.card(&p, why, env.manager_of(&p.project_key), now);
                    busy.remove(&p.project_key);
                }
                WakeOutcome::NoSession => {
                    self.card(&p, "This project has no manager chat to look after them.", None, now);
                    busy.remove(&p.project_key);
                }
                WakeOutcome::Busy | WakeOutcome::Failed(_) => *busy.entry(p.project_key.clone()).or_insert(0) += 1,
            }
        }
    }

    fn card(&self, p: &ProjectNudge, why: &str, manager: Option<String>, now: i64) {
        let (title, body) = plan::card_text(p, why, now);
        self.env.post_card(p, manager, title, body);
        self.env.record(p, now);
    }
}
