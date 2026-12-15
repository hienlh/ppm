//! What one account may spend tonight, and whether a run may start or go on (ppm/162 design §6).
//!
//! The 5-hour window resets every five hours, so at night it is nearly free; the weekly window is the real cost.
//! The night therefore spends only the weekly headroom that would expire unused before the weekly reset, capped,
//! and never below a reserve kept for the morning. Pure functions: the caller reads usage and history and acts on
//! the answer, so every rule here is table-tested without a server.

/// One usage window of one account, as PPM polls it: share used in 0..=1 and when it resets (ms since the epoch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Window {
    pub used: f64,
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AccountUse {
    pub id: String,
    pub provider: String,
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
    /// An API-key or pay-as-you-go account: billed per token, so never used at night.
    pub pay_as_you_go: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BudgetSettings {
    /// Most of a week the night may spend on one account (0..=1).
    pub weekly_cap: f64,
    /// Weekly share kept free for the morning (0..=1).
    pub morning_reserve: f64,
    /// The 5-hour share at which a run stops and waits for that window's reset (0..=1).
    pub five_hour_stop: f64,
}

impl Default for BudgetSettings {
    fn default() -> Self {
        Self { weekly_cap: 0.25, morning_reserve: 0.20, five_hour_stop: 0.90 }
    }
}

pub(crate) const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AllowReason {
    /// Headroom that would expire unused, capped.
    WouldExpire,
    /// No daytime history: half the cap, as a guess that cannot empty the week.
    NoHistory,
    /// Daytime use until the reset needs all of it.
    NeededByDay,
    /// Already at or above the morning reserve.
    KeptForMorning,
    PayAsYouGo,
    /// The provider reports no weekly window: the 5-hour stop alone limits it.
    NoWeeklyWindow,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Allowance {
    pub account_id: String,
    /// Weekly share this account may spend tonight, counted from `start_weekly`.
    pub allow: f64,
    pub start_weekly: f64,
    pub reason: AllowReason,
}

/// The weekly share this account may spend tonight.
///
/// `daytime_need_per_day` is the median weekly share the user spends per day by day (see [`daytime_need`]); `None`
/// when there is too little history.
pub(crate) fn allowance(acc: &AccountUse, daytime_need_per_day: Option<f64>, now: i64, s: &BudgetSettings) -> Allowance {
    let base = |allow: f64, start: f64, reason| Allowance { account_id: acc.id.clone(), allow, start_weekly: start, reason };
    if acc.pay_as_you_go {
        return base(0.0, 0.0, AllowReason::PayAsYouGo);
    }
    let Some(weekly) = acc.weekly else {
        return base(s.weekly_cap.clamp(0.0, 1.0), 0.0, AllowReason::NoWeeklyWindow);
    };
    let used = weekly.used.clamp(0.0, 1.0);
    let floor_room = (1.0 - s.morning_reserve.clamp(0.0, 1.0) - used).max(0.0);
    if floor_room <= 0.0 {
        return base(0.0, used, AllowReason::KeptForMorning);
    }
    let cap = s.weekly_cap.clamp(0.0, 1.0);
    let Some(need) = daytime_need_per_day else {
        return base((cap / 2.0).min(floor_room), used, AllowReason::NoHistory);
    };
    // Whole days left for the user before the reset (tonight itself is not one of them).
    let days = weekly.resets_at.map_or(7.0, |r| ((r - now) as f64 / DAY_MS as f64).max(0.0).floor());
    let lost_if_unused = ((1.0 - used) - need.max(0.0) * days).max(0.0);
    let allow = lost_if_unused.min(cap).min(floor_room);
    let reason = if allow > 0.0 { AllowReason::WouldExpire } else { AllowReason::NeededByDay };
    base(allow, used, reason)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RunCheck {
    Go,
    /// Wait for a window to reset (ms since the epoch); always before the wake time.
    WaitUntil(i64),
    /// Done for the night, with the reason shown in the report.
    Done(String),
}

/// Whether a run on this account may start or go on now. Called before each run and every minute during one.
pub(crate) fn check(acc: &AccountUse, a: &Allowance, wake: i64, s: &BudgetSettings) -> RunCheck {
    if acc.pay_as_you_go {
        return RunCheck::Done("pay-as-you-go accounts are never used at night".into());
    }
    if let Some(w) = acc.weekly {
        // A weekly window that reset since the allowance was made is a new week: the caller makes a new allowance.
        if w.used + 1e-9 < a.start_weekly {
            return RunCheck::Done("the weekly window reset; a new allowance is needed".into());
        }
        if w.used >= a.start_weekly + a.allow - 1e-9 {
            return RunCheck::Done(format!(
                "spent tonight's weekly allowance ({:.0}% of the week)",
                a.allow * 100.0
            ));
        }
        if w.used >= 1.0 - 1e-9 {
            return wait_or_done(w.resets_at, wake, "the weekly window is full");
        }
    }
    if let Some(f) = acc.five_hour {
        if f.used >= s.five_hour_stop {
            return wait_or_done(f.resets_at, wake, "the 5-hour window is nearly full");
        }
    }
    RunCheck::Go
}

fn wait_or_done(resets_at: Option<i64>, wake: i64, why: &str) -> RunCheck {
    match resets_at {
        Some(r) if r < wake => RunCheck::WaitUntil(r),
        _ => RunCheck::Done(format!("{why} and resets after the wake time")),
    }
}

/// One sample of an account's weekly share used, at `at` (ms), with the local hour it was taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample {
    pub at: i64,
    pub local_day: i64,
    pub local_hour: u8,
    pub weekly_used: f64,
}

/// Median weekly share spent per day between 07:00 and 23:00 local time, over the days present in `samples`
/// (oldest first). A drop (the weekly reset) is not counted as spending. `None` with fewer than three days of data.
pub(crate) fn daytime_need(samples: &[Sample]) -> Option<f64> {
    use std::collections::BTreeMap;
    let mut per_day: BTreeMap<i64, f64> = BTreeMap::new();
    let mut prev: Option<&Sample> = None;
    for s in samples {
        if let Some(p) = prev {
            let rise = s.weekly_used - p.weekly_used;
            if rise > 0.0 && (7..23).contains(&s.local_hour) && p.local_day == s.local_day {
                *per_day.entry(s.local_day).or_default() += rise;
            } else {
                per_day.entry(s.local_day).or_default();
            }
        } else {
            per_day.entry(s.local_day).or_default();
        }
        prev = Some(s);
    }
    if per_day.len() < 3 {
        return None;
    }
    let mut v: Vec<f64> = per_day.into_values().collect();
    v.sort_by(|a, b| a.total_cmp(b));
    let mid = v.len() / 2;
    Some(if v.len() % 2 == 1 { v[mid] } else { (v[mid - 1] + v[mid]) / 2.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_765_000_000_000;

    fn acc(weekly: f64, resets_in_days: f64) -> AccountUse {
        AccountUse {
            id: "a".into(),
            provider: "claude".into(),
            five_hour: Some(Window { used: 0.1, resets_at: Some(NOW + 3 * 3_600_000) }),
            weekly: Some(Window { used: weekly, resets_at: Some(NOW + (resets_in_days * DAY_MS as f64) as i64) }),
            pay_as_you_go: false,
        }
    }

    #[test]
    fn spends_only_what_would_expire() {
        let s = BudgetSettings::default();
        // 41% used, 2 days left, 10%/day by day: 59 - 20 = 39% would expire, capped at 25%.
        let a = allowance(&acc(0.41, 2.5), Some(0.10), NOW, &s);
        assert_eq!(a.reason, AllowReason::WouldExpire);
        assert!((a.allow - 0.25).abs() < 1e-9);
        // 4 days left at 12%/day: 59 - 48 = 11%.
        let a = allowance(&acc(0.41, 4.2), Some(0.12), NOW, &s);
        assert!((a.allow - 0.11).abs() < 1e-9, "{a:?}");
        // 6 days left at 15%/day: nothing would expire.
        let a = allowance(&acc(0.41, 6.0), Some(0.15), NOW, &s);
        assert_eq!((a.allow, a.reason), (0.0, AllowReason::NeededByDay));
    }

    #[test]
    fn never_eats_the_morning_reserve() {
        let s = BudgetSettings::default();
        // Resets tonight: everything would expire, but only up to 80% used.
        let a = allowance(&acc(0.70, 0.2), Some(0.10), NOW, &s);
        assert!((a.allow - 0.10).abs() < 1e-9, "{a:?}");
        let a = allowance(&acc(0.85, 0.2), Some(0.10), NOW, &s);
        assert_eq!((a.allow, a.reason), (0.0, AllowReason::KeptForMorning));
    }

    #[test]
    fn no_history_is_half_the_cap_and_pay_as_you_go_is_nothing() {
        let s = BudgetSettings::default();
        let a = allowance(&acc(0.30, 3.0), None, NOW, &s);
        assert_eq!(a.reason, AllowReason::NoHistory);
        assert!((a.allow - 0.125).abs() < 1e-9);
        let mut p = acc(0.0, 3.0);
        p.pay_as_you_go = true;
        assert_eq!(allowance(&p, Some(0.0), NOW, &s).allow, 0.0);
        assert!(matches!(check(&p, &allowance(&p, None, NOW, &s), NOW + DAY_MS, &s), RunCheck::Done(_)));
    }

    #[test]
    fn check_stops_waits_and_goes() {
        let s = BudgetSettings::default();
        let wake = NOW + 8 * 3_600_000;
        let start = acc(0.40, 2.0);
        let a = Allowance { account_id: "a".into(), allow: 0.20, start_weekly: 0.40, reason: AllowReason::WouldExpire };
        assert_eq!(check(&start, &a, wake, &s), RunCheck::Go);
        // Allowance spent.
        assert!(matches!(check(&acc(0.60, 2.0), &a, wake, &s), RunCheck::Done(_)));
        // 5-hour window full, resets before wake: wait.
        let mut busy = acc(0.45, 2.0);
        busy.five_hour = Some(Window { used: 0.95, resets_at: Some(NOW + 3_600_000) });
        assert_eq!(check(&busy, &a, wake, &s), RunCheck::WaitUntil(NOW + 3_600_000));
        // Resets after wake: done.
        busy.five_hour = Some(Window { used: 0.95, resets_at: Some(wake + 1) });
        assert!(matches!(check(&busy, &a, wake, &s), RunCheck::Done(_)));
        // Weekly reset since the allowance: a new one is needed.
        assert!(matches!(check(&acc(0.02, 7.0), &a, wake, &s), RunCheck::Done(m) if m.contains("reset")));
    }

    #[test]
    fn daytime_need_is_the_median_of_daytime_rises() {
        let mut v = Vec::new();
        let mut used = 0.0;
        for (day, rise) in [(1, 0.10), (2, 0.20), (3, 0.05), (4, 0.12)] {
            for (h, r) in [(6u8, 0.0), (9, rise / 2.0), (18, rise / 2.0), (23, 0.03)] {
                used += r;
                v.push(Sample { at: day * DAY_MS + h as i64 * 3_600_000, local_day: day, local_hour: h, weekly_used: used });
            }
        }
        // Night rises (23:00) are not counted; median of 0.05, 0.10, 0.12, 0.20 = 0.11.
        assert!((daytime_need(&v).unwrap() - 0.11).abs() < 1e-9);
        assert_eq!(daytime_need(&v[..8]), None);
        // A reset (drop) is not spending.
        let reset = vec![
            Sample { at: 0, local_day: 1, local_hour: 9, weekly_used: 0.9 },
            Sample { at: 1, local_day: 1, local_hour: 10, weekly_used: 0.0 },
            Sample { at: 2, local_day: 2, local_hour: 10, weekly_used: 0.0 },
            Sample { at: 3, local_day: 3, local_hour: 10, weekly_used: 0.0 },
        ];
        assert_eq!(daytime_need(&reset), Some(0.0));
    }
}
