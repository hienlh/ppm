# P8 project work and collaboration

- [x] **Specs REST**. Through `e0d6671`, paired `p8-specs` passed on 8303/8305. Cases include review, task handoff, Thorough red/green checks, suite baselines, Run all, stopping a run, and parent/child links.
- [x] **Org**. At `e532e63`, paired `p8-org` passed 28 steps on each server, including department and member lifecycle, reporting lines, and spawned chats.
- [x] **Notifications dispatcher and delivery**. Merged at `a780671`. At helper commit `2b12c47`, 46 unit tests passed and the 258-step paired delivery fixture matched on 8343/8345.
- [ ] **Specs MCP**. Finish checking discovery, remaining tool calls, errors and ownership for Claude and Codex against the pinned reference.
- [ ] `spec_open_design`: wire to P9 design store after p9 merge, paired fixture.
- [ ] **Sessions collaboration and sessions MCP**. Verify session lookup, handoff, message delivery, waits, approvals and cross-project ownership.
- [ ] **Assistant and assistant MCP**. Verify chat lifecycle, permissions, approvals and recovery. Check Assistant reporting lines in Org.
- [ ] **Schedules**. On branch `h1` at `511fa42`, the prompt scheduler passed 14 unit tests, 134 paired steps and restart recovery. Session and script schedules, parity gaps and notification integration remain open.
- [ ] **Phase gate**. Verify notification producers at integration. Rerun task, journal, memory, team, group chat, AI resource, card file and spec contracts. Demonstrate task handoff, a journal update observed by a second client, a timed run and a group reply. Run journal and selected assistant/task E2E. Record the tested commit and results.
