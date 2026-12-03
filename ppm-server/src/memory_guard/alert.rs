//! Low-memory alert state machine and notification formatting
//! (`src/services/memory-guard/low-memory-alert.ts`).

use super::{
    config::{below_free_gb, fmt_gb_number},
    pulse::Growth,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertLevel {
    Ok = 0,
    Warn = 1,
    Block = 2,
}

pub const RECOVER_MARGIN_GB: f64 = 3.0;

/// Transitions alert level on each reading.
/// Fires whenever the level rises; drops back to `Ok` only once free commit clears
/// `warn_gb + RECOVER_MARGIN_GB`.
pub fn next_alert_level(
    prev: AlertLevel,
    free_mb: i64,
    warn_gb: f64,
    block_gb: f64,
) -> (AlertLevel, bool) {
    let now = if below_free_gb(free_mb, block_gb) {
        AlertLevel::Block
    } else if below_free_gb(free_mb, warn_gb) {
        AlertLevel::Warn
    } else {
        AlertLevel::Ok
    };
    if now > prev {
        return (now, true);
    }
    if now < prev && !below_free_gb(free_mb, warn_gb + RECOVER_MARGIN_GB) {
        return (AlertLevel::Ok, false);
    }
    (prev, false)
}

#[derive(Debug, Clone)]
pub struct GrowthChatInfo {
    pub title: Option<String>,
    pub project: Option<String>,
}

pub struct LowMemoryFacts<'a> {
    pub free_mb: i64,
    pub limit_mb: i64,
    pub level: AlertLevel,
    pub block_gb: f64,
    pub growth: Option<&'a Growth>,
    pub growth_chat: Option<&'a GrowthChatInfo>,
    pub mcp_servers: Option<usize>,
    pub released: usize,
}

fn fmt_gb1(mb: i64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

/// Title and body of the low-memory notification (exact parity with `lowMemoryMessage`).
pub fn low_memory_message(f: &LowMemoryFacts<'_>) -> (String, String) {
    let title = format!(
        "Low memory: {} of {} GB free",
        fmt_gb1(f.free_mb),
        fmt_gb1(f.limit_mb)
    );
    let mut lines: Vec<String> = Vec::new();
    if let Some(g) = f.growth {
        let delta = g.to_mb - g.from_mb;
        let who = if let Some(session) = g.session.as_deref() {
            let name = match f.growth_chat.and_then(|c| c.title.as_deref()).filter(|t| !t.is_empty()) {
                Some(t) => format!("\"{t}\""),
                None => session.chars().take(8).collect(),
            };
            let proj = match f.growth_chat.and_then(|c| c.project.as_deref()).filter(|p| !p.is_empty()) {
                Some(p) => format!(" ({p})"),
                None => String::new(),
            };
            format!("chat {name}{proj}")
        } else {
            let label = g.label.as_deref().unwrap_or(&g.name);
            format!("{label} (pid {})", g.pid)
        };
        if delta > 0 && g.seconds > 0 {
            lines.push(format!(
                "Growing fastest: {who}, +{delta} MB in {} s (now {} MB).",
                g.seconds, g.to_mb
            ));
        } else {
            lines.push(format!("Biggest: {who}, {} MB.", g.to_mb));
        }
    }
    if let Some(n) = f.mcp_servers.filter(|&n| n > 0) {
        lines.push(format!("{n} MCP server processes are running under the chats."));
    }
    if f.released > 0 {
        let plural = if f.released > 1 { "es" } else { "" };
        lines.push(format!(
            "PPM released {} quiet chat subprocess{plural}.",
            f.released
        ));
    }
    if f.level == AlertLevel::Block {
        lines.push(format!(
            "Under {} GB: new test runs, type checks and builds from chats are held until memory comes back.",
            fmt_gb_number(f.block_gb)
        ));
    }
    (title, lines.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_level_hysteresis_and_escalation() {
        // Cross warn (15 GB) -> notify
        assert_eq!(next_alert_level(AlertLevel::Ok, 14 * 1024, 15.0, 10.0), (AlertLevel::Warn, true));
        // Stay at warn -> no duplicate
        assert_eq!(next_alert_level(AlertLevel::Warn, 13 * 1024, 15.0, 10.0), (AlertLevel::Warn, false));
        // Escalate to block -> notify
        assert_eq!(next_alert_level(AlertLevel::Warn, 9 * 1024, 15.0, 10.0), (AlertLevel::Block, true));
        // Stay at block -> no duplicate
        assert_eq!(next_alert_level(AlertLevel::Block, 8 * 1024, 15.0, 10.0), (AlertLevel::Block, false));
        // Hover at 16 GB (below 15 + 3 = 18 GB) -> stays at Block, no re-alert
        assert_eq!(next_alert_level(AlertLevel::Block, 16 * 1024, 15.0, 10.0), (AlertLevel::Block, false));
        // Clear 18 GB -> resets all the way to Ok
        assert_eq!(next_alert_level(AlertLevel::Block, 18 * 1024, 15.0, 10.0), (AlertLevel::Ok, false));
        // Cross warn again -> notifies again
        assert_eq!(next_alert_level(AlertLevel::Ok, 14 * 1024, 15.0, 10.0), (AlertLevel::Warn, true));
    }

    #[test]
    fn low_memory_message_formatting_matches_ts() {
        let g = Growth {
            pid: 42,
            name: "claude".into(),
            session: Some("abcdef1234567890".into()),
            label: Some("claude".into()),
            from_mb: 1000,
            to_mb: 2500,
            seconds: 30,
        };
        let chat = GrowthChatInfo {
            title: Some("Release build".into()),
            project: Some("ppm".into()),
        };
        let (title, body) = low_memory_message(&LowMemoryFacts {
            free_mb: 8 * 1024,
            limit_mb: 32 * 1024,
            level: AlertLevel::Block,
            block_gb: 10.0,
            growth: Some(&g),
            growth_chat: Some(&chat),
            mcp_servers: Some(5),
            released: 2,
        });
        assert_eq!(title, "Low memory: 8.0 of 32.0 GB free");
        assert_eq!(
            body,
            "Growing fastest: chat \"Release build\" (ppm), +1500 MB in 30 s (now 2500 MB). \
             5 MCP server processes are running under the chats. \
             PPM released 2 quiet chat subprocesses. \
             Under 10 GB: new test runs, type checks and builds from chats are held until memory comes back."
        );
    }
}
