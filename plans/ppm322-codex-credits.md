# ppm322 implementation

Base fe0377392, branch rust-beta4/codex-credits-turnstop. Diagnosis: codex-261215-ppm322-codex-out-of-credits.md in main reports.

Scope: clear stale Codex stop; retain/render quota status; persistent depletion holds and incident cards; explicit fallback allowlists preserving normal bindings; protected Assistant controls. No live data, schedule changes, install, push or merge.

Order: diagnosed -> implementation -> sanitized fixture tests -> Mac full test/provider lint/plain build/Windows cross-build -> tsc/web build -> Windows scratch browser evidence -> independent review -> commit/report.

Fallback policy: reuse session account pin and usage-cap selection. Empty project fallback allowlist never changes a healthy normal account. It forbids only replacement of a refused account. Nxsys list accepts Business accounts only; no ambient replacement.
