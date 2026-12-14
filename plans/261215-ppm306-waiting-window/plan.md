# ppm/306 — approved Waiting window

Base: c85a7769c (ppm/305). Mockup v2 approved on f5a58df7.

- [x] Window/tab, palette, shortcut, deep links and project chips.
- [x] Shared waiting source, compact filters/list, existing card actions and inline reply.
- [x] Scoped report dismissal and Undo; next-card navigation; loading/error/empty.
- [x] Telegram reports and direct Assistant UI tool.
- [x] Count/view invariants and web unit tests.
- [ ] Mac cargo full suite/provider_lint, full TypeScript check.
- [ ] Own Windows cross build, scratch server browser e2e + screenshots.
- [ ] Review, docs, commit, task result and manager handoff.

All databases isolated; no live PPM reads/restarts. Native Rust runs only on Mac. No push/merge.
