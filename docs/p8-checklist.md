# P8 project work and collaboration

At commit `468d994`, the spec fixture covers creation, slug collisions, listing and reading, binding a session, and resetting a task. The following items still need implementation or verification against the pinned TypeScript reference.

- [ ] **Specs REST**. Complete checks, phase submission, approval and reversal, change requests, task execution and test results, suite baselines, run controls, and chat handoff. Compare returned views, persisted state, and WebSocket events after retries and restart.
- [ ] **Specs MCP**. Compare discovery, tool results, errors, and ownership checks with the REST operations they invoke.
- [ ] **Org**. Compare project hierarchy reads and mutations, including membership changes and persistence.
- [ ] **Sessions collaboration and sessions MCP**. Verify session lookup, handoff, message delivery, and cross-project ownership using fixture sessions.
- [ ] **Assistant and assistant MCP**. Verify the assistant chat lifecycle, tool permissions, approvals, and recovery with fixture providers.
- [ ] **Notifications**. Connect enabled extension delivery to push, Telegram, and ntfy. Exercise the dispatcher with disposable receivers.
- [ ] **Schedules**. Prompt schedules are built and paired with the reference (create, edit, disable, run-now, a real-minute tick, owners, restart recovery); see [p8-schedules.md](p8-schedules.md). Open: session and script kinds, owner backfill, import/export/logs/state, Codex schedules, notification delivery through the dispatcher.
- [ ] **Phase gate**. Re-run the existing task, journal, memory, team, group chat, AI resource, card file, and spec contracts. Demonstrate task handoff, a journal update observed by a second client, a timed run, and a group reply. Run journal E2E and selected assistant/task E2E. Record the tested commit and results.
