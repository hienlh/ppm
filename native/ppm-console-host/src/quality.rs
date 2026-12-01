//! Image quality: what bitrate and frame rate the encoder runs at. The numbers live in
//! `protocol/quality.json`, read here at build time; the viewer checks itself against `protocol/vectors/quality.json`,
//! so a tier or a table row cannot differ between the two.
//!
//! A tier (or a custom percentage) sets a bitrate **ratio**, never a resolution: the stream stays at
//! the display's own size, and the real bitrate is the ratio times a base bitrate for that size.

use serde::Deserialize;
use std::sync::OnceLock;

const TABLE_JSON: &str = include_str!("../protocol/quality.json");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tier {
    ratio: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Custom {
    min_percent: u32,
    max_more_percent: u32,
    min_fps: u32,
    max_fps: u32,
    ratio_min: f64,
    ratio_max: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    default_fps: u32,
    tiers: std::collections::BTreeMap<String, Tier>,
    custom: Custom,
    resolution_bitrate_presets: Vec<[u32; 3]>,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| serde_json::from_str(TABLE_JSON).expect("the shared quality table is valid JSON (checked by a test)"))
}

/// What the viewer asked for, already validated by `viewer_messages`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Choice {
    Tier(&'static str),
    Custom { percent: u32, fps: u32 },
}

/// The encoder's settings for one choice at one capture size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub kbps: u32,
    pub fps: u32,
}

/// Nearest-pixel-count row of the table, scaled by the pixel ratio; never below 1 kbps (a 0x0
/// capture before the first frame would otherwise round to 0, which an encoder refuses).
pub fn base_bitrate_kbps(width: u32, height: u32) -> u32 {
    let pixels = (width as u64 * height as u64).max(1);
    let rows = &table().resolution_bitrate_presets;
    let best = rows.iter().min_by_key(|r| (r[0] as u64 * r[1] as u64).abs_diff(pixels)).copied().unwrap_or([1920, 1080, 2073]);
    let row_pixels = best[0] as f64 * best[1] as f64;
    ((best[2] as f64 * pixels as f64 / row_pixels).round() as u32).max(1)
}

/// Percent to ratio: `percent x 2 / 100`, clamped (RustDesk reads 50% as ratio 1.0).
pub fn custom_ratio(percent: u32) -> f64 {
    let c = &table().custom;
    (percent as f64 * 2.0 / 100.0).clamp(c.ratio_min, c.ratio_max)
}

pub fn tier_ratio(tier: &str) -> Option<f64> {
    table().tiers.get(tier).map(|t| t.ratio)
}

/// The tier the service starts every session on.
pub const DEFAULT_TIER: &str = "balanced";

/// The bitrate ratio and frame rate of a choice: what the session hands the worker, which knows
/// the capture size the ratio applies to.
pub fn ratio_and_fps(choice: Choice) -> (f64, u32) {
    let c = &table().custom;
    match choice {
        Choice::Tier(t) => (tier_ratio(t).unwrap_or(0.67), table().default_fps),
        Choice::Custom { percent, fps } => (custom_ratio(percent.clamp(c.min_percent, c.max_more_percent)), fps.clamp(c.min_fps, c.max_fps)),
    }
}

/// `ratio` times the base bitrate of the size; never below 1 kbps.
pub fn kbps_for(ratio: f64, width: u32, height: u32) -> u32 {
    ((base_bitrate_kbps(width, height) as f64 * ratio).round() as u32).max(1)
}

pub fn target(choice: Choice, width: u32, height: u32) -> Target {
    let (ratio, fps) = ratio_and_fps(choice);
    Target { kbps: kbps_for(ratio, width, height), fps }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_matches_the_numbers_the_viewer_already_uses() {
        assert_eq!(base_bitrate_kbps(1920, 1080), 2073);
        assert_eq!(base_bitrate_kbps(3440, 1440), 4000);
        assert_eq!(base_bitrate_kbps(0, 0), 1, "never zero");
        assert_eq!(tier_ratio("best"), Some(1.5));
        assert_eq!(tier_ratio("balanced"), Some(0.67));
        assert_eq!(tier_ratio("low"), Some(0.5));
        assert_eq!(tier_ratio("ultra"), None);
        assert_eq!(custom_ratio(50), 1.0, "50% is ratio 1.0, not 0.5");
        assert_eq!(custom_ratio(2000), 40.0);
        assert_eq!(custom_ratio(1), 0.2);
    }

    #[test]
    fn targets_scale_the_base_and_keep_the_frame_rate() {
        assert_eq!(target(Choice::Tier("best"), 3440, 1440), Target { kbps: 6000, fps: 30 });
        assert_eq!(target(Choice::Tier("balanced"), 1920, 1080), Target { kbps: 1389, fps: 30 });
        assert_eq!(target(Choice::Custom { percent: 50, fps: 60 }, 1920, 1080), Target { kbps: 2073, fps: 60 });
        assert_eq!(target(Choice::Custom { percent: 100, fps: 500 }, 1920, 1080).fps, 120, "fps clamped");
    }
}
