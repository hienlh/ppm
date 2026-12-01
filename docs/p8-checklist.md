# P8 project work and collaboration

- [x] **Specs REST**. Through `e0d6671`, paired `p8-specs` passed on 8303/8305. Cases include review, task handoff, Thorough red/green checks, suite baselines, Run all, stopping a run, and parent/child links.
- [x] **Org**. At `e532e63`, paired `p8-org` passed 28 steps on each server, including department and member lifecycle, reporting lines, and spawned chats.
- [x] **Notifications dispatcher and delivery**. Merged at `a780671`. At helper commit `2b12c47`, 46 unit tests passed and the 258-step paired delivery fixture matched on 8343/8345.
- [ ] **Specs MCP**. Finish checking discovery, remaining tool calls, errors and ownership for Claude and Codex against the pinned reference.
- [ ] `spec_open_design`: wire to P9 design store after p9 merge, paired fixture.
- [ ] **Sessions collaboration and sessions MCP**. At `2517c8d`, paired `p6-controls` verified scoped credentials, migration and live status. The fixture also rejects reads into another project. Handoff, delivery, waits and end-to-end approval cards remain open.
- [ ] **Assistant and assistant MCP**. Verify chat lifecycle, permissions, approvals and recovery. Check Assistant reporting lines in Org.
- [ ] **Schedules**. Prompt schedules merged at `9c653d0` after 134 paired steps and restart recovery on both checkouts. On the separate `p8-schedules-rest` branch, the helper reports 282 paired steps plus restart recovery for script definitions at `0befac7`. Script execution, session schedules, parity gaps and notification integration remain open.
- [ ] **Phase gate**. Verify notification producers at integration. Ten paired suites passed at `65c2d00` (tasks, journal, memory, teams, group chat, AI resources, card files, Specs REST, Org and Specs MCP). Repeat after integration. Demonstrate task handoff, a journal update observed by a second client, a timed run and a group reply. Run journal and selected assistant/task E2E. Record the tested commit and results.
