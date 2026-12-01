# P8 project work and collaboration

At commit `468d994`, the spec fixture covers creation, slug collisions, listing and reading, binding a session, and resetting a task. Commit `34902db` also covers clearing an interrupted run and repeating the stop request. Stopping live child sessions still needs verification. Changes to check mode during review and retention of the last 20 change requests passed the paired fixture at `cb564aa`. At `f65284a`, an approved task handed to an idle chat returned success, and the transcript contained the exact task once and the fixture provider’s reply. The following items still need implementation or verification against the pinned TypeScript reference.

- [ ] **Specs REST**. Complete checks, phase submission, approval and reversal, change requests, task execution and test results, suite baselines, run controls, and chat handoff. Compare returned views, persisted state, and WebSocket events after retries and restart.
- [ ] **Specs MCP**. Compare discovery, tool results, errors, and ownership checks with the REST operations they invoke.
- [ ] `spec_open_design`: wire to P9 design store after p9 merge, paired fixture.
- [ ] **Org**. Compare project hierarchy reads and mutations, including membership changes and persistence.
- [ ] **Sessions collaboration and sessions MCP**. Verify session lookup, handoff, message delivery, and cross-project ownership using fixture sessions.
- [ ] **Assistant and assistant MCP**. Verify the assistant chat lifecycle, tool permissions, approvals, and recovery with fixture providers.
- [ ] **Notifications** (Sonnet, branch `h2`, fixture ports 8343/8345). Connect enabled extension delivery to push, Telegram, and ntfy. Exercise the dispatcher with disposable receivers.
- [ ] **Schedules** (Sonnet, branch `h1`, fixture ports 8333/8335). Verify create, edit, disable, timed execution, idempotency, and restart recovery against fixture sessions.
- [ ] **Phase gate**. Re-run the existing task, journal, memory, team, group chat, AI resource, card file, and spec contracts. Demonstrate task handoff, a journal update observed by a second client, a timed run, and a group reply. Run journal E2E and selected assistant/task E2E. Record the tested commit and results.
