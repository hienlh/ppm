//! What kind of heavy job a command starts, and how much memory PPM sets aside for it while it starts up.
//!
//! The figures are estimates of a job's peak commit, taken from what such jobs used on HIEN-PC (Whisper large held
//! 6.9 GB; a type check of the Nxsys frontend, ~1960 files, about 3 GB). Every release of a lease logs the estimate next
//! to the lowest free memory seen while it was held (`heavy_queue`), so the table can follow measured numbers.

use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeavyKind {
    /// tsc, vue-tsc.
    TypeCheck,
    /// jest, vitest, mocha, ava.
    TestRunner,
    BunTest,
    Pytest,
    /// playwright test, cypress run.
    BrowserTests,
    /// vite/next/nuxt/astro build, webpack.
    Bundler,
    /// A package script named test/build/typecheck/lint/e2e…, nx targets.
    ScriptGoal,
    /// cargo build/test.
    Cargo,
    /// dotnet, mvn, gradle builds.
    JvmDotnet,
    /// docker run/build/compose up.
    Docker,
    /// Python running a model: Whisper, torch, transformers…
    PythonMl,
}

/// Minutes a job of most kinds takes to reach its peak; until then its estimate is held for it.
const RAMP_MS: i64 = 3 * 60_000;
/// Builds, containers and model loads take longer to reach theirs.
const SLOW_RAMP_MS: i64 = 5 * 60_000;

impl HeavyKind {
    pub fn label(self) -> &'static str {
        match self {
            HeavyKind::TypeCheck => "type check",
            HeavyKind::TestRunner => "test runner",
            HeavyKind::BunTest => "bun test",
            HeavyKind::Pytest => "pytest",
            HeavyKind::BrowserTests => "browser tests",
            HeavyKind::Bundler => "bundler build",
            HeavyKind::ScriptGoal => "package script",
            HeavyKind::Cargo => "cargo",
            HeavyKind::JvmDotnet => "dotnet/maven/gradle",
            HeavyKind::Docker => "docker",
            HeavyKind::PythonMl => "python model",
        }
    }

    /// The memory (GB) set aside for a job of this kind while it starts.
    pub fn estimate_gb(self) -> f64 {
        match self {
            HeavyKind::TypeCheck => 3.0,
            HeavyKind::TestRunner => 4.0,
            HeavyKind::BunTest => 3.0,
            HeavyKind::Pytest => 2.0,
            HeavyKind::BrowserTests => 3.0,
            HeavyKind::Bundler => 3.0,
            HeavyKind::ScriptGoal => 4.0,
            HeavyKind::Cargo => 8.0,
            HeavyKind::JvmDotnet => 4.0,
            HeavyKind::Docker => 4.0,
            HeavyKind::PythonMl => 8.0,
        }
    }

    /// How long (ms) after it starts a job of this kind is taken to have reached its peak.
    pub fn ramp_ms(self) -> i64 {
        match self {
            HeavyKind::Cargo | HeavyKind::Docker | HeavyKind::PythonMl => SLOW_RAMP_MS,
            _ => RAMP_MS,
        }
    }
}

/// The heavier of two kinds, by estimate (the first on a tie).
pub fn heavier(a: Option<HeavyKind>, b: Option<HeavyKind>) -> Option<HeavyKind> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if y.estimate_gb() > x.estimate_gb() { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

/// A heavy job a command starts: its kind, the memory set aside for it, and what to call it.
#[derive(Debug, Clone, PartialEq)]
pub struct HeavyJob {
    pub kind: HeavyKind,
    pub estimate_gb: f64,
    /// "type check", or "git commit → pre-commit hook (type check)".
    pub label: String,
}

fn heap_flag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"--max[-_]old[-_]space[-_]size[= ]+(\d{2,7})").expect("heap_flag_re"))
}

impl HeavyJob {
    /// The job for `kind` started by `command`: a larger Node heap asked for in it (`--max-old-space-size=N`, also in
    /// `NODE_OPTIONS`) raises the estimate to that heap plus half a GB.
    pub fn of(kind: HeavyKind, command: &str, label: impl Into<String>) -> HeavyJob {
        let heap_gb = heap_flag_re()
            .captures_iter(command)
            .filter_map(|c| c[1].parse::<f64>().ok())
            .map(|mb| mb / 1024.0 + 0.5)
            .fold(0.0_f64, f64::max);
        let estimate_gb = (kind.estimate_gb().max(heap_gb) * 2.0).ceil() / 2.0;
        HeavyJob { kind, estimate_gb, label: label.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_and_its_ramps() {
        assert_eq!(HeavyKind::TypeCheck.estimate_gb(), 3.0);
        assert_eq!(HeavyKind::TestRunner.estimate_gb(), 4.0);
        assert_eq!(HeavyKind::PythonMl.estimate_gb(), 8.0);
        assert_eq!(HeavyKind::Cargo.estimate_gb(), 8.0);
        assert_eq!(HeavyKind::TypeCheck.ramp_ms(), 180_000);
        assert_eq!(HeavyKind::PythonMl.ramp_ms(), 300_000);
        assert_eq!(heavier(Some(HeavyKind::TypeCheck), Some(HeavyKind::TestRunner)), Some(HeavyKind::TestRunner));
        assert_eq!(heavier(Some(HeavyKind::TypeCheck), Some(HeavyKind::Bundler)), Some(HeavyKind::TypeCheck), "a tie keeps the first");
        assert_eq!(heavier(None, Some(HeavyKind::Pytest)), Some(HeavyKind::Pytest));
        assert_eq!(heavier(None, None), None);
    }

    #[test]
    fn a_bigger_node_heap_raises_the_estimate_never_lowers_it() {
        let plain = HeavyJob::of(HeavyKind::TypeCheck, "npx tsc --noEmit", "type check");
        assert_eq!(plain.estimate_gb, 3.0);
        let big = HeavyJob::of(HeavyKind::TypeCheck, "node --max-old-space-size=4096 node_modules/typescript/bin/tsc", "type check");
        assert_eq!(big.estimate_gb, 4.5);
        let env = HeavyJob::of(HeavyKind::TestRunner, "$env:NODE_OPTIONS='--max-old-space-size=8192'; npx jest", "test runner");
        assert_eq!(env.estimate_gb, 8.5);
        let small = HeavyJob::of(HeavyKind::TestRunner, "node --max-old-space-size=1024 node_modules/jest/bin/jest.js", "test runner");
        assert_eq!(small.estimate_gb, 4.0, "a smaller heap keeps the kind's estimate");
    }
}
