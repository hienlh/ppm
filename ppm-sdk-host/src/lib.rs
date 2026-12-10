//! The Rust side of the SDK host (docs/design/sdk-host.md): ppm-rs runs one Bun process per server
//! (`scripts/sdk-host/main.ts`) holding `@anthropic-ai/claude-agent-sdk`, and talks to it over JSON Lines.
//!
//! Its own crate, as `ppm-walk` is, so its tests build and run without compiling `ppm-server`. Step 1 of the plan:
//! nothing in `ppm-server` uses it yet, and nothing changes while `ai.claude_sdk_host` is off.
//!
//! - [`frames`]: lines, fragments, the per-key interleaving writer.
//! - [`host`]: spawn, `hello`, health pings, restart with backoff, the crash loop, host death.
//! - [`clis`]: the CLIs the host reported, the no-overlap rule, the sweep after a host death.
//! - [`proc`]: process start times, group (Unix) and lineage (Windows) kills, the Windows Job object.

pub mod clis;
pub mod frames;
pub mod host;
pub mod proc;

pub use host::{host_ended_on_purpose, Config, HostError, HostState, QueryEvent, SdkHost, PROTOCOL, SDK_VERSION};
