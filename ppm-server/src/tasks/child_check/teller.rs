//! How the handed-off work checker tells a project's findings (TS `child-check-teller.ts`): one unattended wake of its
//! manager chat; when the manager cannot be woken — none, or its wake budget is spent — one Assistant card says the same
//! instead (its phone copy waits out quiet hours). A busy manager is asked again each tick, and after [`MAX_BUSY_TRIES`]
//! tries the card goes out instead.
use super::classifier::State;
use super::findings::{card_text, finding_key, fold_spaces, task_ref, wake_lines, Finding, FindingState};
use super::normalizer::utf16_prefix;
use super::runner::{manager_session_for, Env, Runner, WakeAnswer};
use rusqlite::params;
use serde_json::json;

/// Ticks a finding waits for a busy manager before it goes out as a card instead.
pub(crate) const MAX_BUSY_TRIES: u32 = 15;

impl<E: Env> Runner<E> {
    /// The findings went out (a wake or a card): a task's count moves for its own states, a chat finding is the chat
    /// alerts' to remember, and none is retried.
    async fn record_alerts(&self, findings: &[Finding], now: i64) -> Result<(), String> {
        let told: Vec<(String, &'static str)> = findings
            .iter()
            .filter_map(|f| match (&f.task, f.state) {
                (Some(t), FindingState::Task(s @ (State::Stalled | State::FinishedNoReport))) => Some((t.id.clone(), s.as_str())),
                _ => None,
            })
            .collect();
        {
            let mut alerts = self.alerts.lock().unwrap();
            let mut retry = self.retry.lock().unwrap();
            for f in findings {
                alerts.told(f);
                retry.remove(&finding_key(f));
            }
        }
        self.env
            .db(move |db| {
                let mut q = db.prepare("UPDATE task_child_checks SET alerts = alerts + 1, last_alert_at = ?1, last_alert_state = ?2 WHERE task_id = ?3")?;
                for (id, state) in &told {
                    q.execute(params![now, state, id])?;
                }
                Ok(())
            })
            .await
    }

    async fn card(&self, key: &str, name: &str, findings: &[Finding], now: i64, why: &str, manager: Option<String>) -> Result<(), String> {
        let (title, body) = card_text(findings, name, now, why);
        let tasks = findings
            .iter()
            .filter_map(|f| {
                let t = f.task.as_ref()?;
                Some(json!({"taskId":t.id,"sessionId":f.session_id,"ref":task_ref(t.number, name),
                    "title":utf16_prefix(&fold_spaces(&t.title), 200)}))
            })
            .collect();
        self.env.post_card(key, name, manager, title, body, tasks).await;
        self.record_alerts(findings, now).await
    }

    pub(super) async fn tell(&self, key: &str, findings: &[Finding], now: i64) -> Result<(), String> {
        let k = key.to_owned();
        let (name, manager) = self.env.db(move |db| Ok((crate::tasks::wake::project_name_of(db, &k)?, manager_session_for(db, &k)))).await?;
        let tries = {
            let retry = self.retry.lock().unwrap();
            findings.iter().map(|f| retry.get(&finding_key(f)).map_or(0, |r| r.tries)).max().unwrap_or(0)
        };
        if tries >= MAX_BUSY_TRIES {
            let why = format!("The manager chat has been busy for {tries} minutes, so PPM did not wake it.");
            return self.card(key, &name, findings, now, &why, manager).await;
        }
        match self.env.wake(key, wake_lines(findings, &name, now)).await {
            WakeAnswer::Sent => self.record_alerts(findings, now).await,
            WakeAnswer::Budget => self.card(key, &name, findings, now, "PPM did not wake the manager: its send budget is used up for now.", manager).await,
            WakeAnswer::NoSession => self.card(key, &name, findings, now, "This project has no manager chat to look into it.", None).await,
            // Busy, or the wake failed: nothing was told; ask again at the next tick.
            WakeAnswer::Again => {
                let mut retry = self.retry.lock().unwrap();
                for f in findings {
                    let r = retry.entry(finding_key(f)).or_default();
                    r.tries += 1;
                    r.quoted = f.quoted.clone();
                }
                Ok(())
            }
        }
    }
}
