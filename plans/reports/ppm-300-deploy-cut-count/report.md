# ppm/300: why the restart of 23/12 was counted wrong

**1. The restart news said 0 chats had background work stopped (6 had).** The news reads the `task_started` /
`task_updated` / `task_notification` rows of the session trace. ppm-rs never wrote them, so the scan found nothing on any
restart. Fixed in `chat/socket.rs`: the rows are written as the reference's provider writes them.

**2. The deploy said "Cut 0" while nesku/c18d9abb was cut.** At 23:43 that chat was in a turn its Claude CLI had opened by itself
at 23:32:42 (a background command ended), standing in a tool call since 23:35:17. Such a turn keeps `phase: "idle"`, and
`rs-deploy.ts` counts a live chat by its phase alone. The snapshot was fresh (23:43:05, the restart followed at once).
Fixed in two halves:

- **Server (in this commit):** `GET /api/chat/sessions/status` adds `ownTurn: true` and `backgroundTasks: <n>` when set.
- **Deploy tools (NOT applied):** `deploy-tools.patch` makes `rs-deploy.ts` and `rs-auto-retrigger.ts` read them. To apply:
  `cd ~/.local/share/ppm-deploy && patch -p1 < <this folder>/deploy-tools.patch`. Checked: it applies cleanly to today's copies and
  both files still bundle with bun. Not run against a live deploy. The fields come from the *running* server, so the count is right
  from the second deploy on; before that the patched tools behave as today.

**3. `/api/system/resources/stream` answered 429 on the desktop (looked at only, not changed).** `metrics.rs` refuses a ninth
subscriber ("Too many metrics subscribers"). Each open PPM window or tab holds one, a dropped one is kept up to 30 s, and the browser
retries every 5 s. More than 8 open at once, or reloads in quick succession, is the likely reason. Which clients held them was not
measured.

**Known limit.** A CLI that dies *between* turns with background work running leaves no row in the trace, so the restart news does
not count that work (the reference is the same: `trace-recorder.ts` `end()`). A CLI that dies inside a turn, and a restart of PPM, do
leave one.
