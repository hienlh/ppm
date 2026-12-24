# Review: ppm/468 card snooze (range 888c71c3d..a4b9e4349)

TL;DR: the core works. The database layer is sound: compare-and-set snooze/unsnooze/resurface, `cas_in` clears the
snooze, the migration is idempotent, and lists and counts leave snoozed cards out. I found no certain compile error. The
real bugs sit around the edges: a snoozed card still gets the Telegram "Still waiting" reminder, Show now/Undo rings
the phone as "Card updated", stale announce snapshots can make an answered card ring again, and a past-deadline snooze
can happen without the user confirming it (both Telegram and the Assistant tool). Line numbers are at a4b9e4349. Note
that the branch had already moved to 36929519d while I reviewed; I only noted that commit where it touches a finding.

## Important

1. **Snoozed card still gets the Telegram "Still waiting for you" reminder.**
   `telegram/bridge.rs:618-623`: `is_open` only checks `status=='open'`. That closure is the `still_waiting` of every
   silent-send reminder (`card_relay.rs:817`, `:916`, `:1080`, `:1129`).
   - Scenario: a card goes to Telegram silently because the user is at PPM. The user snoozes it in PPM within 5 minutes.
     Five minutes after the send, the reminder still says "nobody has answered the card above yet".
   - `Relay::snoozed` takes the card off the desk but never cancels the reminder.
   - The relay's own approval and question copies (`approval_cards.rs:514`) also keep their reminders and Allow/Deny
     buttons while snoozed.
   - Fix: `is_open` = `status=='open' && snoozedUntil.is_null()`. Decide on purpose what happens to approval/question
     copies, and write it down.

2. **Show now / Undo rings the phone and labels the card a "Reminder".**
   - `card_outbound.rs:245-250`: `on_unsnoozed` calls `sink.updated()`.
   - `card_relay.rs:1392-1423`: `updated()` sends a new "🔄 Card xxxx updated" message under every copy. It rings unless
     `silent()`, and a press on Telegram means the user is on the phone, so it rings.
   - `card_snooze.rs:144`: unsnooze also sets `resurfaced_at`, so `card_relay.rs:743` puts "⏰ Reminder you set" at the
     top of the copies.
   - This contradicts the tool's note ("Nothing rang on Telegram") and the comments.
   - Fix: add a dedicated `Sink::unsnoozed` that edits the copies in place, silently, with fresh buttons and no updated
     line. Undo should not set `resurfaced_at` (see 7).

3. **Stale announce snapshots can bring back or ring an answered card.**
   - `card_snooze_service.rs:140-147` (`sweep`) and `:117` (`snooze_card`) announce the card as it was read inside the
     database closure, after the commit. An answer that lands in between is announced first, then overwritten by the
     stale event.
   - Telegram: `on_resurfaced` (`card_outbound.rs:235-241`) trusts the event's card, calls `on_created`, and sends a new,
     ringing copy with answer buttons for a card that is already answered. It also sets outbound to `sent`.
   - Web: `applyOpenCard` and `applySnoozedCard` take the last write with no `updatedAt` check. The answered card comes
     back into Waiting on you, or sits in Snoozed. In Snoozed, Show now answers 409 and the wake loop never clears it,
     so it stays until a reload or resync.
   - The window is short but grows with several cards due at once (one `announce().await` after another).
   - Fix: in `on_snoozed`, `on_resurfaced` and `on_unsnoozed`, re-read the row (`deps.row(id)`) and act only if it is
     still open with the expected snooze state. In both web stores, drop events whose `updatedAt` is older than the
     stored copy.

4. **Telegram time buttons always confirm past the deadline.**
   - `telegram/backend.rs:162` sends `confirm_past_deadline: true` on every press.
   - The choice id is resolved again at press time (`card_snooze_choices::resolve` with a fresh `now`).
   - Scenario: deadline in 4 h. The menu draws "3 h · 18:30" with no "after expiry" mark. The user presses it 90 minutes
     later. It now means now+3 h, which is past the deadline, and it is accepted silently. The approval expires without
     the user seeing it.
   - The same drift makes "Tomorrow 09:00" pressed after midnight mean the day after.
   - Fix: carry the drawn `at` (or `afterDeadline`) in the `CardPress` and snooze to that. Confirm only when the button
     said "after expiry".

5. **The Assistant decides `pastDeadline` on its own.**
   - `card_snooze_tool.rs:90` reads the flag straight from the model's arguments. The only gate is `user_spoke_in_turn`
     (`:67`), which ignores untrusted text read earlier in the same turn (only `Unknown` is excluded).
   - Snoozing an approval or question past its deadline makes it expire unseen. That is an answer by timeout, which is
     stronger than `card_dismiss_reports` (reports only, and restorable).
   - Fix: refuse `pastDeadline` unless the turn is clean (`is_clean_user_turn`), or ask through a card. At least refuse
     it for approval/question kinds.

6. **A manager filing the same card again is merged into the hidden one.**
   - `report_tools.rs:2098-2117` (same urgent card within the hour) and `:2276-2300` (identical report) look for a match
     among open cards, snoozed ones included.
   - The manager is told "already on the user's card", but the card stays hidden until its time. A re-raised urgent
     card is exactly the signal a snooze should not swallow.
   - 36929519d only handles `report_update` rewrites, not filing again.
   - Fix: when the match is snoozed, bring it back (urgent), or tell the manager "the user snoozed it until X".

7. **"Back from a snooze" never ends.**
   - `resurfaced_at` is cleared only by a status change (`card_store.rs:129`) or a new snooze.
   - So a card that came back stays forever in "Reminders", above Urgent:
     - `waiting-inbox-model.ts:27`
     - `assistant-open-cards-store.ts:77`
     - `report_cleanup.rs:83`
   - Every later Telegram redraw (manager update, `restore_desk`) adds "⏰ Reminder you set" again (`card_relay.rs:743`).
   - Undo/Show now (`card_snooze.rs:144`) also files a card the user just mis-snoozed under "Reminders".
   - Fix: limit the boost (e.g. `resurfaced_at > now-24h`, or until first seen/opened). Undo should restore
     `resurfaced_at=NULL`.

## Nits

- `held_file.rs:199` and `accounts/codex_credit_hold.rs:98` change the status with a raw `UPDATE` and leave
  `snoozed_until`/`resurfaced_at` set. Lists are safe (they filter on status), but a resolved card's JSON shows
  `snoozedUntil`. Clear the columns there, or have `render_snooze` render only open cards.
- The wake loop runs `BEGIN IMMEDIATE` every ≤60 s even when nothing is snoozed (`card_snooze.rs:176-180`). Check
  `next_due` first, or select outside the write transaction.
- No upper bound on `until` (route and tool). Past year 9999, `Timestamp::from_millisecond` fails and `detail_of`
  falls back to `now`, so the text is wrong and the card is hidden forever. Cap it (e.g. 1 year).
- `card_snooze_choices.rs:49`: the comment "None for a time a clock change skips" is wrong. jiff's `to_zoned` resolves
  a gap by moving the time forward and never errors there. The behaviour is fine; fix the comment.
- `assistant-card-snooze-text.ts:21`: "tomorrow" is computed as `now + 86_400_000`, which is wrong near midnight on
  23 h/25 h DST days. Compare calendar dates in the zone instead.
- The date picker snoozes past the deadline with only an inline note, no confirm step (`card-snooze-menu.tsx:93`).
  The plan says it asks once.
- From 00:00 to 08:30, "Tomorrow morning" means the day after, and there is no "this morning" choice. UX only.
- A card held for quiet hours, then snoozed, then brought back with Show now: outbound is `skipped`, and
  `on_unsnoozed` only acts on `sent`. Nothing goes out until the next `catch_up` (bridge start). Show now also does not
  put the card back on the desk.
- `Relay::resurfaced` edits the old copies to say "Reminded again below" even when the new message is held for quiet
  hours or skipped, so until morning there is nothing below.
- `user_zone` passes an invalid `assistant.timezone` through unchanged. The server falls back to the system zone and
  the browser's Intl falls back to the browser's zone, so the screens and Telegram can disagree.
- "‹ Back" restores whatever keyboard was saved when the menu opened. If the card was rewritten after that, the saved
  codes may be dead. The impact is small, but rebuilding the keyboard from the card would be sturdier.

## Compile risk (not built)

I checked these against the real APIs and found no definite errors:
- **jiff 0.2.46:** `Date::at(i8,i8,i8,i32)`, `DateTime::to_zoned -> Result`, `nth_weekday(i32, Weekday)`,
  `TimeZone::get`/`system`/`iana_name`, `Zoned::strftime`.
- **rusqlite 0.43:** `Row::get(&str)`, `.optional().map(Option::flatten)`, `transaction_with_behavior`.
- **Crate internals:**
  - `api::db` hands the closure a `&mut Connection` and fails with `Failure(StatusCode, String)`, which matches the
    `e.1` uses.
  - `cards::render` and `key_join` (Cow) are used correctly, and `log_*!` take literal tags.
  - These exist with the signatures used: `CardPress.rev`/`option_id`/`Default`, `Codes::mint`/`drop_group`,
    `edit_message_reply_markup(&str, i64, Option<&Value>)`, `Backend::assistant_zone`.
  - The `Task` fields match `remove_buttons`, and every handle in `Started.mirror` is a `JoinHandle<()>`.

Worth watching on the first build:
- In `card_snooze_buttons::menu_rows`, `key(c, &mut mint)` relies on a closure call coercing `&&Value` to `&Value` and
  `&mut impl FnMut` to `&mut dyn FnMut`. It should compile.
- `chats_attention` golden outputs gain `snoozed` and `waitingCounts.snoozed`.

## Checked and fine

- **Migration** (`storage.rs:634-641`):
  - It runs after `assistant/schema.sql`, checks each column through `pragma_table_info`, and is safe to re-run.
  - `snooze_count NOT NULL DEFAULT 0` is a valid `ADD COLUMN`.
  - The partial index is created after the columns.
  - `schema.sql` has no index on the new columns, so an old database never fails there.
  - Fresh tables from `schema.sql` (memory_db, ai_messages tests) get the columns. The hand-written tables
    (`report_wake`, `remembered_approvals`, the storage outbound_error test) never touch snooze SQL, or are upgraded
    through `open_known`.
  - `import_ext` copies only the columns it names, so imported cards arrive unsnoozed.
- **Database races:** `snooze` re-checks status, rev, deadline and too-soon inside an IMMEDIATE transaction.
  `unsnooze` and `resurface_due` are compare-and-set on `status='open' AND snoozed_until IS NOT NULL`, so an answered
  card stays answered, and of resurface and Show now exactly one wins. `cas_in` clears the snooze on every
  `card_store` status change, including withdraw and supersede.
- **Counts and lists:** `list_waiting` (counts, chats_attention, `/reports`, desk restore) and `managers.rs` leave
  snoozed cards out, and so do `isWaitingCard` and `unsent_waiting`/`held()`. `on_overdue`, `mark_overdue`, `on_shown`
  and `on_changed` skip snoozed cards. The held-for-quiet-hours case is handled (`on_snoozed` sets `held` to
  `skipped`). A restart catches up through `outbound='pending'`, then `skipped`, then `catch_up`. The wake loop starts
  unconditionally in `startup::start` and does a first pass at boot.
- **Choices:** the 30-minute rule, Monday skipped when it is tomorrow (`nth_weekday` excludes today), the
  before-deadline choice only when something lands past the deadline, and `after_deadline` agreeing with the
  `snooze()` refusal (`at > expires`).
- **Web helpers:** `zonedWallTimeToMs` (two-pass offset) and `wallTimeFields` are correct outside DST gaps.
- **Tool protection:** it matches `card_dismiss_reports` (`user_spoke_in_turn` for snoozing, any turn for bringing
  back). It is listed in `OWN_MCP_TOOLS`, `hub-tools.json` and `ASSISTANT_TOOLS`, and its calls mark the turn
  untrusted.
- **UI sizes:**
  - Text buttons use `TEXT_BUTTON` (28/26 px), and the detail-bar Snooze uses the existing `GHOST` (22 px icon-only
    when narrow).
  - Menu rows (h-8/h-10) and the date/time inputs are list rows and inputs, which design-guidelines rule 3 leaves out.
  - No `min-h-11` and no new `::after` press area.
- **Keyboard:** `z` is ignored inside fields and with modifier keys.

## Unresolved questions

- Should the relay's own approval/question copies get "Snoozed" treatment and lose their reminder, or keep Allow/Deny
  on purpose?
- On the medium layout with an empty list, the Snoozed section only shows once the rail is opened (the empty-state copy
  is drawn on narrow only). Is that intended?

**Status:** DONE_WITH_CONCERNS
**Summary:** The database and lifecycle core is correct and I see no definite compile errors. Seven important issues
remain: a snoozed card still reminded on Telegram, Show now ringing, stale announce snapshots, unconfirmed past-deadline
snoozes from Telegram and from the tool, re-filed cards merged into hidden ones, and "Reminders" never ending.
