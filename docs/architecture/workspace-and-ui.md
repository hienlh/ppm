# Workspace & UI

> Part of the [PPM system architecture](../system-architecture.md).

## Web preview navigation

Forwarded web previews report their current URL through a same-origin script injected by
`services/port-forward/preview-navigation.ts`. The tab accepts reports only from its own
iframe and the original forward origin. SPA history changes, hashes and document navigation
update the address, Copy/Open links and persisted `currentUrl`; Reload loads that current
route without resetting to the original address. Reporting alone never changes the iframe's
`src`. The forward streams HTML instrumentation and preserves application CSP. Pages whose
CSP blocks the bridge, direct local URLs that bypass the forward, and navigation to another
origin cannot report their URL and retain the last known address.

## Adaptive guided tour

The optional welcome card and Settings → General → Learn PPM open a two-screen chooser:
experience (beginner/familiar/advanced), then goal (AI/explore/developer). Shared step IDs
and level-specific copy live in `src/web/lib/onboarding/`; `onboarding-store.ts` owns
versioned browser-local progress. Active guidance restores paused after reload. This is
per browser/origin, not an account profile; changing devices or tunnel origins does not
sync progress. Denied or corrupt storage falls back safely.

Quick orientation is available from the welcome/resume card, active guide, chat welcome
and General settings. Its optional Command Palette and navigation reference uses the
canonical sidebar icon/label registry, explains desktop/mobile entry points and utility
buttons, and opens the real palette on request. It never changes tour progress. While
the reference or palette is open, Escape closes that surface without pausing the tour;
the tour card is hidden behind the palette so it cannot cover its controls.

Step changes use the shared `OnboardingStepTransition`: a 200ms fade and 12px horizontal
slide, reversed for Back. It animates the existing DOM node without delaying state or
duplicating controls. Rapid navigation cancels the previous animation; reduced-motion
preferences skip animation and cancel any running transition when changed live.

`OnboardingRoot` mounts only inside the authenticated app. Nonmodal hints preserve real
workspace interactions; mobile navigation reuses the project sheet and drawer, including
the shared SearchPanel. Collapsed guidance moves above content controls to keep Send reachable.
Typed `ppm:onboarding-evidence` events report actual text-editor, search, terminal and Git
readiness. Chat uses an optional transport lifecycle observer and a client-local attempt ID;
partial output after cancellation/error/disconnection never counts as success. Canonical
session migration preserves identity. `ppm:onboarding-refresh` requests existing readiness
only, never replays a user send or search. History uses the chat toolbar's menu.

The tour never sends prompts, executes terminal commands, edits files or changes provider
permissions automatically. Suggestions fill only an empty hydrated focused composer after
a user click. Completed and skipped steps remain separate. The run-instructions step is
orientation, not proof that a program ran. Images and preview-only files offer a text-file
alternative or skip. Settings and chat welcome can resume a paused/dismissed tour.

The file-reading step accepts any successfully loaded text/source file and Markdown
Preview, regardless of filename. Empty visible project roots offer an explicit skip;
the tour never creates sample files. Root-list errors do not masquerade as emptiness,
and stale requests cannot replace the current guidance. On mobile, collapsed guidance
hides while the navigation drawer/project picker is open so the first file remains tappable.

Project content search resolves grep from PATH or Git for Windows without changing the
server environment. It runs asynchronously with timeout/output bounds, uses project-relative
NUL-delimited filenames, and distinguishes errors from successful zero-result searches.
The frontend surfaces the actual retryable error. The sandbox no longer injects grep into PATH.

The run-instructions action opens a readable root README directly, falling back to
package.json. A loaded visible README Markdown preview qualifies for this orientation
step without switching to Edit, and Markdown previews also qualify for general file reading.
Missing documents and list failures show a retry/browse/skip explanation. Only the
user's explicit acknowledgment completes the run-instructions step.

Verification uses `tests/e2e/onboarding-tour.mjs` and its isolated fixtures: fresh database,
scratch project, local ports, allowlisted test provider and real HTTP/WebSocket routes.
Playwright captures desktop/mobile screenshots and videos without live AI credentials.

### "PPM has new features" — introducing a feature inside the tour

When a release adds a feature that should stay off until the user says otherwise, the tour asks
once per install: one step per feature, with **Turn on**, **Turn off**, **Later** and a link to
Settings → Tools. The first entry is the six session tools.

- **Registry:** `FEATURE_INTROS` in `src/shared/feature-intros.ts`. Each entry has a stable `id`
  (the answer is stored under it for the life of the install), a `title`, a short `body`, the
  Settings → Tools switches it controls (`tools`) and `since`.
- **State is install-wide, not per browser:** config key `feature_intros`, read and written only by
  `src/services/feature-intros.service.ts`, behind `/api/feature-intros` (`GET /`, `POST /:id/answer`,
  `/:id/skip`, `/:id/seen-in-settings`; `src/server/routes/feature-intros.ts`). Every change is
  announced as `feature-intros:changed` on `/ws/global`, with a `change` of `answer`, `skip`,
  `seen` or `settings`. Answered on one device, the step closes on every other one.
- **The answer is the switches.** Turn on / Turn off writes every tool of the feature as an explicit
  boolean in `ai.ppm_tools`. The record only says whether, how (`tour`, `skips`, `settings`) and when
  the question ended. A late answer from a device that missed the change (its socket was down) is
  ignored: the first decision, or the per-tool choices made in Settings since, stand.
- **Who sees it when** (`featurePartAllowed`, `useTourOfferHidden` in
  `src/web/components/onboarding/onboarding-feature-intro.tsx`):
  - An install is **in use** once it has a chat session (`session_metadata`). Projects do not
    count: `ppm init` adds every git repository under the home directory, and the tour's first
    step picks one.
  - An install in use gets the step at once and is not offered the basic tour ("Get started with
    PPM" stays hidden while this browser's tour is `unseen`). The tour still opens from its entry
    in the UI (`OnboardingEntry`).
  - A new install sees the basic tour first; the step comes once that is finished or dismissed.
  - A basic tour under way in this browser (`choosing`, `active`, or `paused` — a reload turns
    `active` into `paused`) always goes first, whatever the server says. The new user's own tour
    chat makes the install count as in use, so without this a reload mid-tour put the step on top
    of the running tour.
- **Putting it off:** Later, the X, Escape, or swiping the phone's sheet away is one skip. At most
  one skip counts per feature per 12 hours (`FEATURE_INTRO_SKIP_WINDOW_MS`), and the other tabs and
  devices showing the step close it on the `skip` event without a skip of their own, so a sitting
  with several screens open is one "later". A reload records nothing. After the third skip the
  feature counts as off and Settings → Tools marks its switches **NEW** for one visit.
- **Decided in Settings:** any of the feature's switches set explicitly counts as the answer and the
  step never shows. `PUT /api/settings/ai` settles it and announces it; `GET /api/feature-intros`
  does the same for a switch written by any other route (`ppm config set`).
- **Browser state** is `src/web/stores/feature-intros-store.ts`, not persisted: what this page load
  already answered or put off, and a sequence guard so an older list never replaces a newer one.

**Adding a feature later:** add one entry to `FEATURE_INTROS` with a new `id`. If the feature is a
set of `ai.ppm_tools` switches, nothing else is needed: `ppmToolOn` already keeps an introduced
feature's tools off until the install answers, every server path reads it, and Settings → Tools
shows the NEW marker. Do not reuse or rename an `id`, or every install is asked again. A feature
that is not a tool switch needs its own rule for "off until answered" and its own `answerFromSwitches`
equivalent.

Verification: `tests/e2e/feature-intros-e2e.mjs` (one fresh install per scenario, fixture
`tests/e2e/fixtures/feature-intros-server.ts`), plus the unit tests named after the service, the
routes and the tour.

## New Chat Provider

Settings → AI offers `Always use default provider` and `Follow last focused chat`.
`ai.default_provider` is the fixed choice or the fallback when the current project has
no focused chat. Fresh installations use follow-focus; existing configurations without
`ai.new_chat_provider_mode` retain default mode.

Focus memory is per project and browser session, across panels. Editors, terminals and
panel chrome do not replace it. New tabs snapshot the source at creation and resolve
settings before mounting chat or claiming an account. An unavailable provider prompts
for an available choice. Existing tabs, resumed sessions and explicit fork/clear
providers are preserved; changing the setting only affects new tabs.

## Shared session-list store

`src/web/stores/session-list-store.ts` holds one recent-session list per project — its
first page (50 sessions), tags, `isSyncing` and `lastSyncError` — so every surface that
shows recent chats reads the same state instead of fetching its own copy: the sidebar
history panel (including the mobile drawer), the welcome `SessionListPanel` (in
`chat-welcome` and `editor-panel`), the tab bar / mobile nav's tag map, and
the chat footer's History popover (`chat-history-panel.tsx`). It is hydrated from IndexedDB (see [Browser cache
layer](data-and-storage.md#browser-cache-layer)) and kept fresh by one deduplicated sync
per project (`GET /chat/sessions` + `/tags`, in-flight promises keyed outside the store
so the dedupe check itself never triggers a re-render).

Sync triggers (`session-list-sync-triggers.ts`): a consumer's first `ensure()` call, the
tab going visible while its data is stale (`STALE_MS` = 15s), and a `/ws/global`
reconnect (which re-syncs every project this browser already knows about, not just the
active one — a background tab's tag map still reads the store). There is no polling.

Local mutations (rename, pin, tag, delete, bulk-delete-older-than) patch the store
optimistically before the request is sent, via `commitOptimistic`: on failure the
project is re-synced, which replaces the optimistic rows with whatever the server still
has — the rollback, without each call site keeping its own undo. A create or fork is
upserted only after the server has answered, since only then is there a real session id
to show. Search, load-more pagination, and design/onboarding session scans stay on their
own direct requests — this store only ever holds the first page.

A syncing indicator (`session-list-sync-indicator.tsx`, `role="status"`,
`text-text-dim`) sits in the sidebar's header row and inline after "Recent chats" on the
welcome panel — no tap target, outside the thumb zone.

## Turn links, chips and the history window

The browser half of [session turn references](ai-chat-and-providers.md#session-turn-references).

**Copy turn link** sits in every user bubble's action bar (`copy-turn-link-button.tsx`). The id
comes from `message.turnId` (every history path stamps it), else the `turn_started` binding for
the message's `clientMessageId` (`turn-binding-store.ts`), else `/turns?resolve=<uuid>`; never
from "the newest turn", which for a queued message is someone else's. A message with no id yet
shows "Getting link…" (a second click cancels), then "Link ready", and the clipboard is written
only inside the next click, because a write outside a gesture is refused on plain HTTP. The link
is the chat's URL plus `?turn=<turnId>`; opening it directly jumps to the turn and drops `?turn=`.

**Chips.** A paste into a composer turns every turn link of a project this PPM has into a chip
(`use-composer-turn-refs.ts`, `parseTurnLinks`); the origin is ignored, every segment is checked,
at most 10, duplicates dropped, the rest of the paste inserted as typed. A chip shows a same-size
skeleton while its turn loads, "No longer available" when it is gone (the send waits on both), the
provider icon, the session title, "Turn N", and the project's name when it is another project.
With `read_session_turns` off in Settings → Tools it warns and still sends. A sent bubble draws its
chips from the message block, with no request; they come back as chips on a draft reload, a
rejected send, an edit, a fork and an arrow-key recall. A mouse gets a tooltip (prompt line and
time); a phone gets a 400 ms long press opening a preview sheet, disarmed on `touchcancel`.

**The jump.** A chip calls `openTurnRef`: open or focus the session's tab (another project's
chat opens in a floating window on a desktop, see *Opening another project's chat* below), and
post a request to `chat-jump-store.ts` (which follows Codex renames). `use-chat-turn-jump.ts`
takes it up once the chat is on screen with its history in. A turn already drawn in the live list
is pinned there; one that is not loaded opens the **history window** around it.

**History window** (`chat-history-window.tsx`, `use-history-window.ts`, `history-window-model.ts`):
a container of its own laid over the live list, fed by `/turn-window`, holding at most 30 turns and
loading 3 at a time at either end as the reader nears it. A separate container, rather than pages
spliced into the live list, because the live list is bottom-anchored and streams: loading 300 turns
of history into it to reach one old turn would be the whole transcript, and inserting above a list
that follows the bottom moves what is being read. The live list stays mounted underneath — hidden
with `visibility`, `inert` and `aria-hidden`, never `display: none`, so its height, its follow state
and the TabPool's reshow guard see nothing change — and keeps streaming. A page goes in without
moving the row being read: the first visible row is measured during render, before commit, and put
back in a layout effect (`scroll-row-anchor.ts`). The window merges back into the live list once
the live list holds its last turn whole, and **Back to latest** (`back-to-latest-pill.tsx`, with a
dot when the live chat moved on) leaves it at once. The pill floats over the bottom of the window,
outside its scroller; the window covers the transcript only, so the pill sits just above the topmost
bar under it (running agents, a stop notice, MCP sign-in, the session's file changes) and never over
one, which on a phone is still the bottom third. Sending a message from this tab also leaves the
window, so the sender sees it go out. An approval or a question the agent waits on is drawn over the
window above the composer (`history-window-pending-prompts.tsx`), never only in the hidden list.
"Loading earlier turns" floats over the window rather than sitting above its rows, which would push
the row being read down by its height. Rows in the window offer Copy and Copy turn link only: a
Codex message id is its position in the view that parsed it — the route prefixes the window's ids
with their turn so they stay unique within it — so Reply, Edit and Fork, which send an id back,
stay in the live list.

**The landing pin** (`use-scroll-anchor-pin.ts`): a jump puts the turn 16 px below the top and holds
it there while images decode, code highlights or cards arrive above it — the chat's scrollers set
`overflow-anchor: none`, so nothing else would. A ResizeObserver on the content re-measures after
every layout change, before paint. The pin lets go only on the reader's own input (wheel, touch, a
scroll key, a press on the scrollbar, or a scroll position it did not write); a hidden tab and the
offsets `reparenting-tab.tsx` restores when a tab moves panel are ignored for a frame.

**The reading anchor**: once the reader has let go of a landing, the same pin remembers the place at
the top on every scroll and puts it back in its ResizeObserver callback, so an image in an older
page decoding above the reader no longer pushes that row down. The history window keeps it always
(`{ readingAnchor: true }`). The live list keeps it only while it does not follow its bottom
(`readingAnchor: () => !state.isAtBottom`): there use-stick-to-bottom owns the position while it
follows, and the place is taken 2 ms after each scroll, once the follower has judged it. Three more
things make it hold in the live list:
- The place is the rows around the top plus a key of each user message's text
  (`data-anchor-key`), so it survives rows being *replaced*: a streamed answer is finalised under a
  `final-` id at `done`, and a history read after a disconnect replaces every row the browser made.
- Content below the reader getting shorter puts the view at the bottom, and the follower reads that
  as the reader returning there. With no wheel, touch or key from the reader, the pin hands the
  position back (`onLayoutTookOver` → `stopScroll`) and keeps the place it had, which the browser
  clamped, until the content is long enough to put it back. The bottom button, Back to latest and a
  session switch call `follow()` first, so following on request is never undone.
- A restore under a pixel is not written: the follower reads any write downward as the reader.

Rows are placed by time against items the server dated (the Assistant's cards and folded wake
lines), so every row the browser makes is dated on the **server's** clock (`src/web/lib/server-clock.ts`,
learned from `serverTime` on `session_state` and `message_accepted`). Dated by a browser clock
running ahead, a card made during an answer was drawn above the message just sent.

`tests/e2e/session-turn-refs-e2e.mjs` measures the landing (16 ± 2 px for 3 s while images arrive
late), the offset change per window load (with no image delay, and no scroll step while a page is
in flight), late images above an unpinned reader (4c), a panel split while pinned, and the phone's
long press, `touchcancel` and pill. The live list's reading anchor is measured by
`tests/e2e/chat-scroll-jump-e2e.mjs` (`reading-done`, `reading-reconnect`, `reading-missed-done`)
and, with cards, wake turns and a skewed browser clock, `tests/e2e/assistant-scroll-jump-e2e.mjs`.

## Chat footer

Under the conversation, after the bars that only appear when something needs the person (why the
last turn stopped, MCP sign-in): **one context row, then the composer**, with no horizontal rules
between them. The row's left holds what describes this chat — the activity chip (agents and linked
sessions, below), the changes chip, and the connection chip, which says nothing while connected,
"Reconnecting…" after the grace period and "Connection lost · Retry" once it drags on (the
composer's placeholder then reads "Will send when reconnected..."). Its right is one chip-shaped
group with the left chips' background, border and height, so it stays anchored when the left is
empty: a labelled ring per usage window ("5h 47%", "Wk 52%", each coloured on its own from 70%; a
window with no figure for this chat's account is not drawn), a divider that belongs to the usage
part and goes whenever it does, History, and the ··· menu: the serving account and its meters, Switch account (a drill-in listing this provider's
accounts as two-line cards, current first then most headroom, the unusable ones folded under "Out
of usage" from five accounts on, with search), AI settings, Team activity, Reload messages with
the connection's state, and a folded More (mark unread, debug info, this chat's logs). Every
usage bar says when it resets, at two levels of detail (`account-usage-format.ts`): the quick
views — the menu's meters and the rings' tooltip — give the countdown alone ("in 3h 12m"), and
Switch account's cards add the clock time under each bar ("Resets in 2d 8h · Thu 09:00", "today
18:00" later the same day), in red once the bar is full; a full account's refusal then names
only the window ("5-hour limit reached").

The composer is the textarea over one bar: Attach, the mode in one word, the model chip carrying
the provider's logo (the provider is picked inside it before a session exists), Queue while a
turn runs, then — only once the prompt cache has gone cold — a red clock, the mic and Send/Stop.
The model chip is the one control that shrinks; a long name ends in an ellipsis. Typing `/` or
`@` opens a popover floating 6px above the composer, as wide as it and over the context row:
`/` rows carry a tile tinted by kind, the match marked, a one-line description and a scope tag,
under All / Skills / Commands / Agents filters; `@` rows a bold name with its directory
start-ellipsised. Key hints show only where there is a keyboard. Below a 420px
chat (`@max-[420px]/chat`) or `md` the labels drop and the counts and icons stay, the usage rings
drop but their "5h"/"Wk" labels stay, the usage part gives its room to a connection problem, the
composer bar tightens and the model chip loses its chevron so its name is not cut, and every popover becomes a bottom sheet with 44px
targets. Popovers rise in over 160ms and leave in 100ms, Switch account slides, More unfolds by
grid rows, meters and the ring animate their value, chips press to 0.97 — all of it off under
`prefers-reduced-motion`. Checked end to end by `tests/e2e/chat-footer-e2e.mjs`.

## Session collaboration UI

The browser half of [session collaboration](ai-chat-and-providers.md#session-collaboration).

**Opening another project's chat.** Every button on screen that opens a chat — a tool card's Open
session, the Sessions popover, a linked-chat chip, a turn chip, a task's Open chat and Ask manager,
a schedule's Open chat — goes through `openChatSession`
(`lib/open-chat-session.ts`, rules in the pure `lib/chat-open-plan.ts`). A chat of the project on
screen opens as a tab. On a desktop a chat of another project opens in a floating window
(`lib/open-chat-in-window.ts`: a `projectId: null` tab put straight into a new window panel by
`openTabInNewWindow`, the window raised if one already shows that chat; the Assistant's manager
chips use the same window) and the screen stays where it was; its titlebar's "Open in project" closes the window and switches project. A phone has no
windows and switches project; so does a desktop at the window cap or with no project on screen.
Notification clicks and links still switch project (`openSessionAnywhere`): they are not a button
in the screen the user is working in.

**The incoming bubble** (`from-session-bubble.tsx`). A message another session's AI sent is drawn
apart from the user's own: on the left, in the `info` colours, headed "From: <title> · <provider>".
The header is a button (44 px on touch) that opens the sender at the turn the message was sent from
(`openTurnRef`; the session alone when no turn is known; another project's in a window). The body is markdown with raw HTML off, the turn-ref chips sit under the
header, and the actions are Copy and Copy turn link only — there is nothing of the user's to edit
or fork. `UserBubble` parses once and routes a message with `fromSession` here; no request.

**Tool cards** (`session-collab-tool-card.tsx`, parser `lib/session-collab-tool-call.ts`, for both
providers' tool names). They show which session was created or messaged with an Open session
button; while a wait runs, a line under the header ("Waiting for its reply. A message to this chat
also ends the wait.") with **Stop waiting**, which ends that wait so the chat goes on (the button
needs the chat's identity, so a read-only transcript has none); a hand-off nobody waits on as "sent ·
awaiting reply" with a muted check and no spinner (`sentAwaitingReply`); the reply (two lines,
expandable, with "Open the turn that replied") or why none came — for a wait ended by a message,
who wrote ("Stopped waiting: “Notes” wrote to this chat. Its reply still comes in as a message.");
and `session_status`'s list, each row tappable. Below `md` the header carries no state label (one
ran over the provider badge there): every state says itself in the line under the header, "sent"
included. A result
that is not the server's JSON is shown as raw text. A call whose turn ended with no result is
*stopped*, never a green check: Stop aborts the turn and the CLI never streams the tool's answer
(the server's `cancelled` outcome included), so a wait reads "Wait cancelled" and any other call
"The turn ended before this tool answered" (`sessionCollabCardState`).

**The activity chip** (`activity-chip.tsx`, first in the chat footer's context row). The agents
this chat launched and the sessions linked to it share one chip — "● [bot] 2 agents │ [link] 3
linked", a part that is zero left out, no chip with neither — and one popover with two tabs. One
dot speaks for both: pulsing green while an agent or a linked session runs, red while a linked
session waits on the person (the chip's border turns red too), blue while one has an answer not yet
read, grey once all is idle. The popover
opens on the tab that needs attention: Sessions when one waits on the person, else Agents while
one runs, else Sessions; the Agents tab exists only while an agent runs. Agents
(`use-running-agents.ts`, disk-derived from the transcript hub's `agent-activity` feed plus the
team poll) lists the running agents, then the finished ones launched beside them; a tap opens that
agent's own session. Sessions (`linked-sessions-panel.tsx`) groups the linked sessions by how they
are linked (its creator, the sessions it created, the sessions it messaged), each group ordered
by `byRecentInteraction` (`src/web/lib/linked-sessions.ts`): the sessions waiting on the person
first, then the session this one last interacted with, with how long ago on every row (a running
one is not pinned). An interaction is between the two
sessions only — one created the other, one messaged the other, a reply or a finished turn came
back; what a linked session does with a third one never counts. The time is the latest of the
server's (`lastInteractionAt` on each link, the pair's `lastAt` in `pair-counter.ts`) and what the
loaded messages say (a from-session block's `sentAt`, the message holding a `create_session` /
`send_to_session` call, a reply's `sentAt`), because the messages are windowed and the server's
record is read once when the chat opens. Past eight rows (unlinked ones included) a filter by name appears (any word order,
accents ignored); it reaches the unlinked ones too, and while it is on "Unlink idle & done" acts on the matches only. `use-linked-sessions.ts` seeds
the links from `GET …/sessions/:id/links` when the chat opens (so a link from before a restart, or
older than the loaded messages, is there at once), then merges the session list's `spawnedBy`, the
chat's own messages and `/ws/global`'s `session:created`, `session:link_changed` and
`session:collab_approval` (`session-collab-store.ts`). The list is a popover on a desktop and a
bottom sheet on a phone. "Stop all child sessions" sits at its foot only while a direct child runs,
and asks inline before it stops anything.

**Unlinking** hides a session from one chat's list and does nothing else — it never stops or
deletes it. Every row ends in an unlink button (always visible, 44px on touch); a session still
running or waiting on the person cannot be unlinked, and its button says why. "Unlink idle & done
(n)" hides every finished one at once. After any unlink an Undo bar stays for six seconds, and the
hidden sessions wait folded under "Unlinked (n)" at the bottom, each with Relink. The record is the
synced UI pref `unlinkedSessions` — chat id → linked id → when it was hidden, capped and validated
by `src/shared/linked-session-unlinks.ts` on both sides — because which sessions a chat still
cares about is not a device's choice. A hidden session is shown again (`splitUnlinked`) when it
messages the chat after it was hidden, or while it runs or waits on the person, so a reply or a
request is never missed behind an unlink. "After it was hidden" is measured on the server's clock:
an unlink records the time of the last message that session had sent here (0 when none), never the
device's clock, so a device whose clock is off cannot hide a later reply or undo an unlink.

**The list badge** (`spawned-session-badge.tsx`, in the sidebar's history, the drawer and the chat
history bar). A mouse gets "Created by <parent>" on hover and opens the parent on click; a touch
screen opens a sheet with that line and an Open button in the thumb zone. The hit area reaches
44 px on touch. `session:created` carries the creator's title and provider (`parentTitle`,
`parentProviderId`), so a child created while the list is open names a creator the list never
loaded (an older session, past the first page) without a reload.

**The card** (`collab-approval-card.tsx`), in the approval slot and over the history window: an AI
asking to create a session (title, provider/model, depth and the whole task), two sessions at their
message limit (*Allow N more*), or a message to a session with more rights (both modes named, the
whole message, and a note that *Allow for this session* lasts until PPM restarts). The task or
message is shown whole, line breaks kept, in a scrolling box with its length, because a preview
cut short could hide what is being approved. Answers go over HTTP; the card leaves when
`approval_resolved` reaches every device. On a phone any card in the live list's approval slot
(this one, `db_execute`'s, a plain Allow/Deny) is pinned to the foot of the transcript, below
"thinking…", however short the chat: `message-list.tsx` stretches the scrolled content to the
scroller's height and pushes the trailing block down, only while a card waits. The collab card
stacks its answers bottom-up there, the main answer nearest the thumb and Deny furthest.

**Settings → Tools → Session collaboration** holds the three switches, "Ask before creating
sessions" and the four limits, each number clamped to the server's range before it is saved
(`session-collab-settings-controls.tsx`).

`tests/e2e/session-collab-e2e.mjs` drives all of it in Chromium, desktop and phone.

## PPM Tasks

The browser half of the [task store](data-and-storage.md#ppm-tasks-store); code in
`src/web/components/ppm-tasks/`, `src/web/lib/ppm-tasks/`, `src/web/stores/ppm-tasks-*.ts` and
`src/web/hooks/use-ppm-task*.ts`. One store per page (`ppm-tasks-store.ts`) follows `/ws/global`:
`tasks:changed` re-reads the lists and details it names, `tasks:project_changed` everything of that
project, and a reconnect everything shown, since a change announced while the socket was down never
arrived. Every write goes through `use-task-write.ts`, which keeps the task's tab and offers "Tell
the manager now?".

**The Tasks section of the sidebar** (`tasks-sidebar-panel.tsx`, sidebar tab `tasks`; on a phone the
same section in the navigation drawer). Its rail icon counts open tasks at Now in the scope shown. The
scope is this project or all projects (each project a chip that can be left out), with filter chips
for type, status group (Open by default), person and tag, a declared field from ··· *Filter by
field*, and search; scope and filters are kept per device (`ppm-tasks-view-store.ts`). Rows are
grouped Now / Today / This week / Later; each carries its links' state, who it waits on, child
progress and its working-session chip (`task-list-row.tsx`). On a desktop ↑/↓ move the selection with the task's window following, Enter keeps it,
and dragging a row (mouse or pen) reorders it inside its cell or, dropped in another group, changes
its urgency. The header holds New task, Search and ··· (Task settings…, Filter by field, Clear
filters, Turn off tasks for the project). A project with Tasks off shows *Turn on tasks* instead of a
list. Task settings (`settings/task-project-settings-dialog.tsx`, a bottom sheet below
`md`) holds the switch, the check interval for handed-off work, statuses, members and custom
fields; each change saves on its own and the server applies it all or nothing.

**Snooze until…** (`task-snooze-menu.tsx`, `task-snooze-options.tsx`, choices in
`src/web/lib/ppm-tasks/task-snooze-choices.ts`): Tomorrow, 1 week, Pick a date…, Until a link
changes (off without a Jira or PR link) and Unsnooze while one is set — a popover on a desktop, a
bottom sheet below `md`. It is on the task page (a Snooze button beside Copy link, "Snoozed · Fri 20
Nov" while it holds; on a phone in the chips and under ···), in a desktop row's right-click menu
(Pick a date… opens the popover beside the row) and in the phone row's long-press sheet. A snoozed
task leaves the urgency groups for the last section of the list, **Snoozed (N)**
(`task-snoozed-section.tsx`), folded by default and remembered per device; each of its rows says
until when and has Unsnooze. A snooze from the list ends on a toast with Unsnooze. A task back from
its snooze says **Back today** that day (`kit/task-snooze-badge.tsx`). In every row the snooze label
sits right after the waiting label (on whom, until when) and never over it; a snoozed phone row,
which also holds Unsnooze, shortens both — the wait to on whom ("you"), the snooze to its day — and
leaves the working chat's chip to the task page. The buttons follow the chip
row's sizes (`src/web/lib/control-size.ts`): 28px, 26px on a phone.

**A task's code sits beside its title, everywhere.** The chats name tasks by code, so every place
that shows a title shows the code too (`kit/task-code.tsx`, `taskCode` in
`src/shared/ppm-tasks-refs.ts`): `#12` in a view of the task's own project, `ppm/12` where the view
spans projects (All projects, the Assistant, Telegram) or belongs to another project. That covers the
list rows (the code replaces the all-projects project chip), the task page's breadcrumb and title,
the Working session block, child and parent tasks, the task tab's name ("#12 Fix login"), the
manager chat's Tasks list, the composer's and the sent bubble's task chip, the long-press sheet and
the Assistant's task cards; Telegram sets it as `<code>`. It is small, muted and monospace, never
wraps and never shrinks, so a long title is cut first. A click on it copies the full code (`ppm/12`)
with a "Copied" toast and does nothing else. Typing a code into the list's search (`#12`, `ppm/12`,
`ppm/#12`, any case; bare digits stay a title search) shows that one task whatever the filters say
and, on a desktop, opens it at once; Enter keeps its tab and also finds another project's task. The
command palette puts the task a code names first (`command-palette-task-code.ts`).

**Where a task opens.** Every way to open a task — a list row, the palette, a child or linked task
on a task's page, the quick view's Open in window (below) — goes through `openTask` (`src/web/lib/ppm-tasks/open-task.ts`; the rules are the pure `planTaskOpen` in
`task-open-plan.ts`). On a desktop the task opens in a floating `tab-host` window that is its home
(closing the window closes the task), so the tab the user was working in stays as it was. One
window per task: opening a task that already has a window, or that the user turned into a tab,
brings that window or tab forward. A plain selection (a click, ↑/↓ in the list) swaps the task in
the window that still shows a *preview*, so walking the list never stacks windows; an edit, a
double-click or Enter keeps it, and the next task gets a window of its own (stepping off the front
one). The window's titlebar has **Open as tab** (`task-window-title-extras.tsx`): the task moves
into the grid as a kept tab and the window closes. A chat the window opens (Open chat, Start chat
once it has started one, Ask manager when the project has a manager) shows in the grid, so the window
goes down to the dock first (`minimizeTaskWindow`); the task stays open and its dock chip, or opening
the task again, brings it back. Windows keep their place across a reload like any
other; a new task window with none open comes back where the last one was moved or resized to
(`task-window-rect.ts`, localStorage `ppm-task-window-rect`, per device). At the window cap the task
opens as a tab. Below `md` there are no windows: the task opens in a bottom sheet
(`mobile/task-sheet.tsx`, mounted by `TaskSheetHost` from `useTaskSheetStore`) holding the phone
page, with × and **Full screen**, which closes the sheet and the navigation drawer and opens the
task as a tab. Opened from the drawer's list, the drawer stays open under the sheet, so closing the
sheet goes back to the list. The address (`/project/<p>/task/<id>`, `?openTask=`) still opens a tab.

**The task tab** (tab type `task`, `task-tab.tsx`, address `/project/<project>/task/<id>`).
The same page is the tab and the window. A task opened as a tab follows the *preview* rules, VS
Code style (`task-tab-preview.ts`): italic title, replaced by the next selection, one per panel;
editing the task or double-clicking the row or the tab keeps it, and the next selection opens a new
preview beside it. The list's selection follows the task tab in front. On a desktop (`task-detail-desktop.tsx`) content and history sit on
the left, the working session and every property on the right, stacked below 760px of the page's own
width. A Decision task lists its options; *Choose* calls `decide` and nothing else — the server
records the choice and sends it to the chat ([`ppm_ui`](ai-chat-and-providers.md#ppm-task-tools)),
with *Send again* when it was recorded but not sent. The working-session block shows the chat, its
live state and the last check of handed-off work, with Open chat, and *Start chat* (a new Claude chat
titled after the task, made its working session; with one already set it asks first). The result
card records what came of the task, which also stops the checks. History has tabs History / AI
changes / Status only, marks AI changes and "while you were away", strikes undone rows and offers
Undo where one is still possible. *Ask manager* (the page's header on a desktop, the working-session
block on a phone, and the quick view's footer) opens the project's manager chat with the task as the
same composer chip Open chat puts there, and sends nothing. It is shown only when the project has a
manager chat. Open chat is for a chat the task was handed to: a task the manager itself works on
shows Ask manager alone, never two buttons that open the same chat (`task-chat-buttons.ts`).

**The task travels with Open chat.** A manager chat works on many tasks, so a message typed there
says nothing about which one is meant. Open chat on a task (the working-session block, a row's
session chip, the manager chat's Tasks chip, a handed-off task on an Assistant card) therefore leaves
a removable chip "#N title" (`ppm/N` in a chat of another project) in the opened chat's composer **when
that chat is the project's manager chat**. A chat the task was handed off to works on that task alone
and opens with no chip. Which is which is `chipGoesToChat`: the session id against the project's
manager chat list (`managerChatsNow`), else the task's own `workingSession.kind === "manager"`, never
the chat's title. The chip is kept in the tab's metadata
(`pendingTaskRefs`, `src/web/lib/ppm-tasks/composer-task-chip.ts`) until the next message takes it.
That message carries the task's **id only** (`taskRefs` on the chat socket); the server reads the
task from the store, refuses a deleted one, one whose project has Tasks off, and one of another
project (any project is fine for the PPM Assistant), and writes the `<ppm-taskref-v1>` block itself
(`src/services/ppm-tasks/task-chat-ref.ts`, codec `src/shared/chat-task-ref.ts`): ref, id, title,
status, effective urgency, due date and a link. A refusal sends nothing and gives the chip back. The
sent bubble draws the chip from that block; sending clears it from the tab, so a reload does not
bring it back. Edit and Fork bring a sent message's task back as a chip; switching the tab to
another chat drops it. The link's base (tunnel, else Tailscale Service, else localhost) is never
waited on: the last one found is used and refreshed in the background every five minutes, because
working it out runs the Tailscale CLI.

**"Tell the manager now?"** After the user changes a task of a project with a manager chat, a burst
of edits asks once, 1.5 s after the last (`use-ppm-task-manager-prompt.ts`): a toast at the bottom
right on a desktop (`task-manager-prompt-toast.tsx`), a bottom sheet on a phone. *Tell now* wakes the
manager; *Next turn* or closing it leaves the news for its next turn
([PPM Assistant → Tasks](ppm-assistant.md#tasks)).

**Waiting rows say on whom and until when** (`kit/task-waiting-label.tsx`, rules in
`src/shared/ppm-tasks-waiting.ts`). A task in a Waiting-group status, or with someone in "waiting on",
reads "Waiting on you", "Waiting on Việt" or just "Waiting" (a Waiting-group status with a name of
its own says that name instead: "Blocked on Việt"), then its due date, else how long it has
waited (since the status moved into Waiting, from history; else since someone was named). A wait on
the user is marked with a raised hand in the accent colour. The label never wraps: the words give way
with "…", the date or age does not. The sidebar, the phone list, the task header and the Tasks chip's
list all draw it; the chip's list holds no member list, so the server sends `waitingOnName`. **Waiting
on you** (`kit/task-waiting-on-me-toggle.tsx`) is a chip in the sidebar's filter row and in the Tasks
chip's header that narrows the list to the open tasks waiting on the user, children included.

**On a phone** (`mobile/`): the list's rows are 62px; a tap opens the task full screen, and a
long-press or a tap on the status cell opens the row's sheet — the project's statuses as big
buttons, urgency, Reorder… (Move up / Move down inside the cell, in place of drag), Ask manager and
Copy link. The task page has Details and Activity tabs (Activity with a dot when something changed
while the user was away) and keeps the status button and Done (Reopen once closed) in the bottom bar.

**The manager chat's Tasks chip** (`chip/`, mounted by `chat-tab.tsx`). Only a project's manager
chat, and only while that project has Tasks on, shows "<n> tasks · <k> now" in its context row, with
a red dot while something is at Now; a narrow chat keeps the count and icon. It opens the project's
"what to do first" list as a popover above the row, or a bottom sheet on a phone. Only "Show in
sidebar" at its foot touches the sidebar (`reveal-task-in-sidebar.ts`). In a manager chat
the activity chip gives up its place to this one when the chat is narrow, except while a linked
session needs the user.

**The task strip of a working chat** (`chat-strip/`, mounted by `chat-tab.tsx` above the messages).
A chat that some open task names as its working session shows one line at its top: the status glyph,
`#N` and the title, then the status — or, for a waiting task, on whom it waits and until when
(`TaskWaitingLabel`) — the due date and the snooze (`TaskSnoozeBadge`). It reads
`/api/tasks?project=all&session=<id>&snoozed=1` (`chatTasksQuery`), which the server answers under
the id the chat answers to now, and follows `tasks:changed` like any list. With several tasks the
first in "what to do first" order leads (snoozed ones last; `chat-task-strip-logic.ts`) and "+N" lists
them all (a popover under the strip on a desktop, a bottom sheet on a phone); a press on the strip or
on a row opens that task's quick view (`TaskChipPeek`, below). The status words give way below 420px
of the chat's own width and the due date and snooze below 340px; the title truncates first. Its
buttons are the standard text-control height (`TEXT_CONTROL_HEIGHT`). The Assistant's chat never
shows it. Checked by `tests/e2e/task-chat-strip-e2e.mjs` at 1440, 800, 390 and 320.

**The task quick view** (`peek/`). A row of that list, the task strip above, and a task chip in the composer or on a sent
message (`chat/task-ref-chip.tsx`), show the task without leaving the chat: its code and title, the
fields a glance ends in changing — status, urgency, importance, assignee, waiting on and due as one
wrapping row of chips, then the next step folded to two lines — the task's links with their live
state, and **Open chat** (the working chat, with the task as a chip) plus the task's full page. A chip
edits its field where it is: the five pickers open a small non-modal menu of the task page's own
choices (`statusChoices`… in `task-property-fields.tsx`), Due's menu offers Today, Tomorrow, In a week, the browser's date picker and No due date, and an
empty field keeps a faint dashed chip to set it; a press on the folded next step unfolds it into its
field (`peek/task-peek-fields.tsx`). Links are drawn by the Links card's own `TaskLinkPill` and open
as on the task page (a chat inside PPM); past four the rest fold into "+N" (`peek/task-peek-links.tsx`,
`peekLinks` in `src/web/lib/ppm-tasks/task-peek-compact.ts`). Every write goes through
`useTaskWrite`; a pick (a due date too) saves at once, the next step when left (its draft survives folding and a failed save), and also when the
view closes or moves to another task with something unsaved in it (browsers send no blur to a
removed field). On a phone a chip is drawn 32px with a 44px press area (its `::after` reaches 7px
past the padding box, inside the 1px border) and the chip rows are 14px apart. On a desktop it is a popover portalled to the opener's document
(`task-peek-popover.tsx`), placed by the pure `placeTaskPeek` (`src/web/lib/ppm-tasks/task-peek-placement.ts`):
beside the list (right, else left, else below or above; a chip tries above first), smaller on a side
with some room before it would cover the list, and never off screen. The list stays open: another row
moves the view to that task, a click on the row already shown hides it, Escape closes the view and
only the next Escape the list (`task-peek-state.ts`; the list's popover leaves a press and the first
Escape alone while a `role=dialog` with `data-state=open` is on the page), and a press outside both
closes both. Open in window calls `openTask` and nothing else. Below `md` no second sheet is stacked:
the list's own sheet turns into the task's page, with a back button to the list and **Full screen**
(`openTaskFullScreen`); a chip there opens the same page in a bottom sheet. The buttons follow the
chip row's sizes (28 / 26 px with text, 24 / 22 px icon). Checked by `tests/e2e/task-peek-e2e.mjs`
and, for the chips and links at 1440, 800 and 390, `tests/e2e/task-peek-compact-e2e.mjs`.

**`?openTask=<id>`** on a project address (Telegram's *Open in PPM* on a task card) opens that
task's tab once the project is open, then removes the parameter so a reload does not open it again
(`parseUrlState` in `use-url-sync.ts`, `app.tsx`). *Copy link* gives the task-tab address instead.

Checked end to end by `tests/e2e/ppm-tasks-e2e.mjs`
([PPM Assistant → Verify](ppm-assistant.md#verify)).

## Agent org chart

The team chart shows which chats hold a lasting role (agents) in each project, who reports to
whom, and the departments. It is off until the user turns it on, and nothing is shown while it is
off except the Turn on button. Data and rules: [data-and-storage.md](data-and-storage.md) → Agent
org chart store and Layered rules store.

**Opening.** The rail's footer button (shown only while the chart is on; its red count is the
chats waiting on the user in the team), the phone drawer's Team tile, and the palette's Open Org
Chart. On a desktop it is the `org-chart` window, one instance; on a phone it is the `org-chart`
tab. `open-org-chart.ts` opens it and carries a request made while it was closed ("Show on chart"
and "Turn into agent" from a chat's menu).

**Desktop.** The tree draws the Assistant at the top, then each project's manager, then the
agents under whoever they report to, grouped into department zones. A report in its superior's
own department sits inside the zone its superior is in, so a department whose people report to one
another is one zone with its name once. People of one department in two different branches get a
zone in each (`groupReports`). Child chats are always folded: the chart shows agents, and each node
that started chats carries one "N chats" pill (with a red dot when one waits on the user). Tapping
the pill lists that node's chats, and "Hide chats" folds them again. **Archived** shows archived
agents. Project
chips filter the tree, and the choice is kept on this device. The canvas fits the whole tree when it
opens and when the project changes, never on a plain re-render. Zoom buttons, ctrl/cmd + wheel
around the pointer, and drag to pan. Each node shows its state: working, waiting on the user, or
idle.

**Phone.** One level at a time: a breadcrumb with an up button, and rows that descend into the
level below or open the detail sheet. A row that started chats descends too. There its chats are
one "N chats" button, listed only once tapped. The levels never scroll sideways. A floating **Add
agent** button sits at the bottom right, in the thumb zone, beside the toolbar's own.

**Detail.** A side panel on desktop, a bottom sheet on a phone. It shows the agent's state, who it
reports to, its department, its current task (opens the task), its schedules, who created it and
the chats it started. Actions: Open chat, Add subordinate, Turn into agent (for a chat node), edit
title and icon, change superior or department, archive or restore, remove the role (with
confirmation), and **View merged rules**, which opens the Rules screen on that chat.

**Forms.** Add agent makes a new chat (provider chips and an optional first message) or takes an
existing chat; it sets the title, icon, superior (only valid choices are offered) and department.
Opened for a project's manager chat, the same form asks only for a title and an icon: the manager
keeps its role and its place under the Assistant.
Departments: create, rename, set the head, delete (with confirmation). Forms are dialogs on a
desktop and bottom sheets below `md`.

**Drag to change a superior.** On a desktop, drag an active agent onto another node. Valid targets
glow and an invalid drop does nothing. The chart changes only when the server confirms; a refusal
shows its reason in a toast.

**Agent mark.** An agent carries an Agent badge and its own icon in the three session lists, its
icon in the chat tab in place of the provider logo, and an Agent row in the chat's ··· menu. The
session context menu and the chat's menu offer **Turn into agent**, hidden for design chats, the
Assistant and a chat already on the chart. On a manager chat it gives the manager a title and an
icon.

**Live.** The chart re-reads on `org:changed` and on `assistant:managers_changed`, and again (at
most every two seconds) when a chat's run or an approval changes, so state dots and waiting counts
stay current. A reconnect of `/ws/global` re-reads everything.

**Rules screen.** One `org-rules` tab, which moves into a floating window on a desktop and stays a
tab below `md`. It shows the merged rules a chat receives, one running line number and a colour bar
per layer, with the AI-added lines badged. A held change from an agent shows an Approve / Keep
rules card. Each layer has an editor (diff, size counter, who receives it) and a History page.
On a desktop the layers sit in a rail beside the text; on a phone a row of filter chips does that
job, and the editor and held change are bottom sheets. The screen is opened by `openOrgRules`
(`src/web/components/org-rules/open-org-rules.ts`) from the chart, the Settings manager rules
dialog ("View all layers") and the turn-on card. It re-reads on focus and after its own saves.

Source: `src/web/components/org-chart/`, `src/web/lib/org/`, `src/web/stores/org-store.ts`,
`src/web/components/org-rules/`, `src/web/components/chat/org-agent-badge.tsx`. E2e:
`PPM_PLAYWRIGHT_MODULE=<playwright>/index.mjs node tests/e2e/org-chart-e2e.mjs` and
`node tests/e2e/org-rules-e2e.mjs` (desktop 1440 and phone 390).

## File Service & Filtering (Lazy-Load Tree, Palette Index)

**Component:** FileFilterService + API endpoints `/files/list`, `/files/index`, settings endpoints

**Overview:** Provides efficient file discovery with VS Code-style glob filtering and gitignore support. Three-layer filter precedence enforces consistent exclude patterns across tree navigation and search indexing.

**Filter Precedence (evaluated low-to-high):**
1. **Hardcoded defaults** — `node_modules/**`, `.git`, `.env*` (always excluded, cannot override)
2. **Global config** — `files.exclude`, `files.searchExclude`, `files.useIgnoreFiles` (applies to all projects)
3. **Per-project override** — Project-scoped settings (DB: `projects.settings` JSON, schema v21) override global

**API Endpoints:**
```
GET  /api/project/:name/files/list?path=<rel>
     → 1-level directory children with gitignore decoration (isIgnored field)
     → { items: [{ name, type, isDir, isIgnored }], ... }

GET  /api/project/:name/files/index
     → Flat full-project file list (cached in memory, watcher-invalidated)
     → { files: [{ path, isIgnored }], ... }

GET  /api/settings/files
     → Global file filter config (all projects)
     → { filesExclude: [], searchExclude: [], useIgnoreFiles: bool }

PATCH /api/settings/files
     → Update global config (partial: only specified fields)
     → Validates arrays ≤200 items, filters non-string patterns

GET  /api/project/:name/settings
     → Per-project settings (includes file filter overrides)
     → { filesExclude?: [], searchExclude?: [], useIgnoreFiles?: bool, ... }

PATCH /api/project/:name/settings
     → Per-project override (stored in projects.settings JSON, schema v21)
     → Same validation as global, caches invalidation on write
```

**Filtering Model:**

| Config | Applies To | Validation | Notes |
|--------|-----------|------------|-------|
| `filesExclude` | Tree navigation | Glob patterns (max 200) | Hides from tree explorer |
| `searchExclude` | Index + palette search | Glob patterns (max 200) | Hides from search results |
| `useIgnoreFiles` | Both (when true) | Boolean | Include `.gitignore` + `.git/info/exclude` in filtering |

**Frontend Integration:**
- `useFileStore()` hook manages lazy-loading: `loadRoot()`, `loadChildren()`, `loadIndex()`
- AbortController pool cancels pending requests on project switch
- File tree auto-expands root (1 level), children load on-demand with spinner
- Command palette + chat file-picker switched from tree-flattening to `fileIndex` from store
- "Indexing project…" hint shown when `loadIndex()` is pending

**Server-Side Implementation:**
- `FileFilterService.mergeFilters()` — Combine hardcoded + global + project overrides with precedence
- `FileFilterService.isPathIgnored()` — Check if path matches any exclude pattern (gitignore if enabled)
- `FileService.list()` — 1-level enumeration with `isIgnored` field computed per item
- In-memory `indexCache` (Map: projectName → FileIndex) invalidated by `fs.watch` (file changes) + manual `invalidateIndexCache()` calls
- WS `file:changed` events routed to `invalidateFolder()` or `invalidateIndex()` depending on scope

**Database Schema (v21+):**
```typescript
// projects table gains:
settings: TEXT  // JSON: { filesExclude?, searchExclude?, useIgnoreFiles? }

// Example:
projects.settings = JSON.stringify({
  filesExclude: ["**/.venv", "**/*.pyc"],
  searchExclude: ["**/node_modules"],
  useIgnoreFiles: false
})
```

**Deprecated:** `/api/project/:name/files/tree` (marked @deprecated, still functional for backward compat)

---

## Search panel (find and replace in files)

The sidebar Search panel follows VS Code's Search view. Search and replace run in a process of their own, the **search host** (`ppm __search__`), so nothing about them runs on the server's main thread beyond handing a request over and sending the reply back.

```
Browser                         Server main thread                 Search host (ppm __search__)
search-store (per project)
  GET /files/search ──────────▶ small JSON request ──── frame ───▶ rg --json (or grep), parse,
                                                                    limit, sort, preview, gzip
                    ◀────────── reply chunks → Blob ◀── frame ───
  POST /files/replace ────────▶ raw body bytes, unparsed ─ frame ─▶ verify each match, rewrite, write
  abort (new query, Clear) ───▶ request.signal ──── cancel ──────▶ kill that rg
```

**Server** (`src/services/content-search/`, gotchas in its `CLAUDE.md`):
- `search-host-client.ts` (main thread) spawns the host lazily — `<bin> __search__` from a compiled binary, `bun run src/index.ts __search__` from a checkout, so `src/index.ts` installs the Windows spawn handle guard first — and talks to it over stdin/stdout in `[u8 kind][u32 id][u32 length][payload]` frames (`frame-codec.ts`). The main thread only collects reply chunks into a `Blob`: no `JSON.parse`, no decoding, no file access. Opening the panel sends an empty search to warm the host.
- No fallback: a host that cannot start or send `ready` within 5 s answers 503 with one `WARN`; a host that dies fails its pending requests with 500 and the next request spawns a fresh one. The host stops its tool at 30 s and answers what it found; the client SIGKILLs a host that has not answered 5 s later.
- `search-run.ts` runs ripgrep with `--json --hidden --no-config --engine auto` (PCRE2 for look-around and back-references), every match of every line with its column range, up to 20,000 matches (`limitHit`) or 30 s (`incomplete: "timeout"`), at most 4 at once. Regex errors come back as a 400 in the engine's own words. Without ripgrep, GNU grep runs over a file list (`git ls-files` or a pruned walk) and `grep-matches.ts` computes columns and replacements in JS; the panel says so.
- "Use Exclude Settings and Ignore Files" (on by default) honours `.gitignore`/`.ignore`/`.rgignore` and skips `DEFAULT_EXCLUDED_DIRS`/`_FILES` (`search-args.ts`). Globs follow VS Code: no `/` matches at any depth, a folder matches everything under it. While ignore files are on, "Files to include" is not passed to rg as `-g` (which would bring ignored files back): each include's folder prefix becomes a search path and `runSearch` filters the rest.
- Replacements are ripgrep's own (`-r`, so `$1`/`$&`/`$0` expand exactly as matched), with Preserve Case applied in the host (`preserve-case.ts`). `replace-run.ts` is stateless: the browser sends the matches on screen (file, line, column, text, replacement); the host checks the real path stays in the project and is not a credential path, verifies every match is still where it was, rewrites from the end and writes. A file whose matches moved is skipped as `changed`, a write error is `failed`, other files are still replaced.
- Routes in `src/server/routes/files.ts`: `GET /files/search?q&caseSensitive&wholeWord&regex&include&exclude&useIgnore&replace&preserveCase` (gzipped in the host when the browser accepts it, `server.timeout(req, 40)` against Bun's 10 s idle cut) and `POST /files/replace`.

**Browser:**
- `src/web/stores/search-store.ts` holds each project's query, options, filters, replace text, results, dismissed matches and collapsed files outside the component, so switching panels or closing the mobile drawer loses nothing; View as Tree/List and 20 queries of history per project live in `localStorage`. `src/web/lib/search/search-client.ts` debounces (300 ms), aborts the previous search and calls both routes.
- `src/web/lib/search/search-rows.ts` is the pure model: list/tree rows, counts without dismissed matches, F4/Shift+F4 with wrap, arrow-key focus, and the replace request for one match, one file or everything left. `search-results.tsx` virtualises the rows (`@tanstack/react-virtual`, 22 px, 44 px on a phone where row actions are always shown) and highlights exactly the server's column ranges; `search-result-row.tsx` shows the line cut around the match, and the old text struck through beside the new one.
- `search-panel.tsx`: toolbar (Refresh, Clear, Collapse/Expand All, View as Tree/List), Alt+C/W/R/P for Match Case, Whole Word, Regex and Preserve Case, Alt+↑/↓ (↑/↓ on an empty field) for history, ↓ into the results, banners for the limit, the timeout, grep and errors with Retry. `replace-all-dialog.tsx` asks with the match and file counts, then reports replaced, skipped (unsaved in an editor, changed on disk) and failed files. Files with unsaved editor changes (`src/web/lib/open-editors-registry.ts`) are never sent.
- Opening a match passes `metadata.selection` to `code-editor.tsx`, which selects the matched text. `open-search` (Mod+Shift+F) seeds the query with a one-line editor selection; `search-next-match`/`search-prev-match` (F4/Shift+F4) are in `keybindings-store.ts`.

---

## Project Workspace Management

### Keep-Alive Pattern (v2.0+)
When switching projects, workspaces are preserved instead of destroyed:
1. **Workspace Mount State**: Each project's UI (tabs, terminal xterm DOM, file selections) remains mounted in the DOM
2. **Visibility Toggle**: CSS `display: none/block` hides/shows workspaces instead of React unmounting
3. **Terminal DOM Persistence**: xterm.js terminal instances retain their DOM structure across switches (prevents re-render flicker)
4. **Cache Efficiency**: Zustand stores persist open tabs, selections, and scroll positions per project

**Benefits:**
- Instant project switching (no DOM reconstruction)
- Terminal history preserved across switches
- Smooth UX without flashing/re-rendering
- Reduced network requests (cached UI state)

### Project Color, Avatar & Ordering (v2.0+)
**Storage**: 
- Colors stored as optional `color` field in `Project` interface (hex string or undefined)
- Custom avatar images stored content-addressed at `~/.ppm/avatars/<sha256>.webp` via AvatarStorageService

**Endpoints:**
- `PATCH /api/projects/:name/color` — Update project color
- `POST /api/projects/:name/image` — Upload avatar (multipart, 2MB cap, client resizes to 128×128 webp 0.85)
- `GET /api/projects/:name/image` — Stream avatar (immutable cache headers, path-traversal safe)
- `DELETE /api/projects/:name/image` — Remove avatar (reverts to color+initials)
- `PATCH /api/projects/reorder` — Reorder projects array in config

**UI Components:**
- `ProjectBar` (52px sidebar) — Shows project avatars (custom image or color+initials), context menu for reorder/rename/delete/color-picker/change-image
- `ProjectBottomSheet` (mobile) — Bottom sheet switcher with long-press menu ("Change Image"/"Remove Image")
- `ProjectAvatar` component — Renders `<img>` with token auth + cache-bust query param, fallback to color+initials on missing/error
- `PROJECT_PALETTE` — 12-color palette for default colors when not customized

**Avatar Upload & Caching:**
- Client: canvas center-crop to 128×128, export as webp 0.85 quality (via `resize-image.ts`)
- Validation: MIME type (image/png, image/jpeg, image/webp, image/avif), file size ≤10MB
- Server: SHA256 hash for deduplication (same image across projects = same file)
- Cleanup: Deleted on project remove, preserved across rename (updated in project metadata)
- Auth: Token in URL query param allows `<img>` to load when auth enabled
- Cache: Immutable headers (max-age=31536000) + `?v=hash` cache-bust for updates

---

## Code Editor Migration (v2.0+)

**Migration**: CodeMirror 6 → Monaco Editor (@monaco-editor/react)

**Reasons:**
- Better syntax highlighting for complex languages
- Superior IntelliSense and code completion
- Performance improvements on large files
- More polished diff viewer experience

**Components Updated:**
- `src/web/components/editor/code-editor.tsx` — Monaco Editor with language detection
- `src/web/components/editor/diff-viewer.tsx` — Monaco diff viewer for git diffs

**Features:**
- Alt+Z toggle for word wrap
- Automatic language detection from file extension
- Theme sync with app dark/light mode
- Responsive layout with proper scrolling

---

### HTML file preview

Saved `.html` and `.htm` files open with a single toolbar row: breadcrumb, Refresh preview, Code / Preview and an overflow menu. The single refresh button reloads the entry document, also restoring it after following an image or link inside the sandbox. Download, wrap, blame, language and language-server settings live in the menu; Code mode also offers Reload code from disk (disabled while unsaved). Controls support desktop, mobile and external files from OS Explorer. Preview renders the saved file; refreshing it does not replace the editor buffer. Once opened, the code editor stays mounted across mode changes to retain undo and cursor state. Existing tab pop-out/redock also hosts the preview.

`POST /api/html-preview` requires normal API authentication and returns a one-hour capability URL under `/api/html-preview/content/:token/`. The capability serves static assets from the HTML file's directory and descendants with byte-range support for video. Realpath containment, filesystem credential guards, hidden asset restrictions and a static extension allowlist apply to each request. No PPM login token is embedded in the document. Both the iframe and response CSP sandbox scripts without same-origin privileges; resource/fetch access is limited to that preview directory. External CDNs, parent-directory assets, forms, nested frames and browser storage are intentionally unsupported. Refresh renews an expired capability; at most 128 capabilities are retained per server.

### Excel workbook preview

`.xlsx` and `.xlsm` open read-only in `xlsx-preview.tsx` (lazy, its own chunk): a grid with column letters and row numbers, columns sized to their first 200 rows (64–320px), a cell bar above it that shows the tapped cell's address and whole value (no hover-only reading), and the sheet tabs along the bottom (32px, 44px on a coarse pointer such as a phone or tablet, `pointer-coarse:min-h-11`). `GET /files/xlsx-sheet` (project) and `GET /api/fs/xlsx-sheet` (absolute path, `assertReadPermitted` on the path and its realpath) answer one sheet at a time; the project route holds the path to `projectPath + sep`, not the bare prefix the raw/docx routes still use. `services/xlsx/xlsx-reader.ts` opens the zip with `unzipit` (≤ 5,000 entries, ≤ 200 MB declared, and unzipit refuses an entry that inflates past its declared size) and scans the XML itself in 1 MB pieces, yielding between them. Sheets, shared strings and styles are found through the relationships. A cell shows its cached value, a date by its number format in UTC (`date1904` honoured), elapsed time (`[h]:mm`, built-in 46) as a total that does not wrap at 24 hours, a number to 15 significant digits. A reload after a change that fails keeps the sheet on screen with an error banner; only a 404 (the sheet is gone) goes back to the first sheet (`web/lib/xlsx-preview-model.ts`). One load returns at most 200 columns and 500,000 cells, with a "Showing the first N rows" notice past that. Files over 50 MB answer 413. An OLE file (`.xls` renamed, or a password-protected workbook) is named as such. No editing, formula evaluation, merged cells or formats beyond dates.

### Markdown file and folder links

Markdown local links are parsed independently of extensions, then resolved by `use-markdown-file-navigation` through the guarded host `/api/fs/stat` API: files open editor/viewer tabs; directories open desktop/mobile Explorer. Supports Windows/Unix paths, project-relative paths, `~/`, local `file://` URLs, percent-encoded names and line references. Relative links resolve against the message's project root. Missing or ambiguous targets open search; explicit paths never fall back to a different same-named file. Remote file authorities/UNC remain unsupported by the host filesystem policy.

### Maths in messages

KaTeX renders through `remark-math`, which reads `$$ … $$` only — single-dollar text maths stays off, because a sentence pricing two things in dollars would be swallowed whole between them. Models write maths as `\[ … \]` and `\( … \)` instead, and Markdown reads `\[` as an escaped bracket, so an unhandled formula rendered as a lone `[`, its body as prose and a lone `]`. `src/web/lib/markdown-math-delimiters.ts` rewrites both forms to `$$` before parsing, which has to happen on the raw text: the backslash is gone by the time there is a tree to walk. It skips fenced blocks and code spans, requires a closing delimiter (so a half-streamed formula is left alone), and bounds the inline form to one line — a Windows path such as `app\(tabs)\_layout.tsx` opens with the same two characters and would otherwise pair with a `\)` further down the message.

### Markdown file links at a line

A link may name one place in the file — `app.ts:120`, `app.ts:120-140`, `app.ts#L120` — which `src/web/lib/source-location.ts` splits off the path for both readers of it. The editor reveals that line (selecting the range when one is given) and a tab already open on the file is updated rather than left where it was. A suffix naming an impossible line rejects the link instead of quietly opening line 1. The same suffix travels into the command palette on the search fallback, so it strips it before matching filenames and still jumps once a candidate is picked — including in filesystem (`/`, `~/`, `C:\`) mode, where the directory is listed without it.

### Command palette path mode

A query that is an absolute path (`/`, `~/`, `C:\` or `C:/`) lists what the host finds in that directory (`GET /api/fs/list?withDirs=1`, which answers the directory as resolved, its direct subfolders and the files under it). A path pasted the way it was copied — in Windows' "Copy as path" quotes, in backticks, or as a `file:///` URL — is read as the path it names (`normalizePathQuery` in `src/web/lib/path-query-matches.ts`). The directory is shown once above the list; each row carries only its own subfolder and its whole name (wrapped, never cut, because entries of one folder tend to share a long prefix), with its file-type icon, and the full path as a tooltip. Ending the query at a separator lists the folder's own entries by name, folders first; a folder row steps into it. The name after the last separator ranks exact name first, then the contents of a folder named exactly (a folder path pasted without its trailing separator), then names starting with it, then names containing it. The palette widens to `max-w-2xl` in this mode on desktop.

## Design mode

A **Design tab** puts a design chat beside a live, sandboxed canvas of what the agent builds: a page or a slide deck (`kind` `page` or `slides`), made of plain HTML/CSS files the user can export or build in real code from a new chat. It opens from the sidebar's Designs section, the palette's "New Design…" (the dialog is hosted by `command-palette-design-commands.tsx`, since the palette is mounted on every layout) or the deep link `/project/<p>/design/<slug>`. The layout follows the tab's own width, not the viewport (`lib/design/design-layout-mode.ts`): a draggable chat/canvas split at 940px and up, one pane below 860px (the previous layout holds in between, so dragging a panel divider does not flicker), switched by a Canvas | Chat toggle in the toolbar. The toolbar's Layout menu pins Auto / Split / Canvas only / Chat only per device (`design-view-prefs.ts`), and Expand canvas lifts the canvas over the whole window (Esc or Exit full view to leave). Below `md` it is always one pane with a Canvas / Chat / More bar in the thumb zone. Every one of these is the same tree (`design-split-layout.tsx`) restyled by CSS, because moving the iframe reloads the design and unmounting the chat drops its socket; the one reload left is PPM's shell moving the whole tab into its mobile slot when the viewport crosses `md`. UI in `src/web/components/design/`, one tab per design. On a desktop a design opens in a floating window of its own (Settings → Design → *Open designs in a window*, on by default; `openDesignTab` pops the new tab out with `closeTabsOnClose`, so closing the window closes the design instead of docking it back). Inside a window the layout is fixed rather than width-driven: canvas first and the chat a column on the right, shown or hidden by the toolbar's Chat button (`windowed` in `resolveDesignLayout`). The column's left edge drags (or takes the arrow keys) between 280 and 440px, 380 by default and never more than half the window, remembered per device as `windowChatWidth` in `design-view-prefs.ts`. A chat that narrow compacts by its own width rather than the viewport: `chat-tab.tsx` is `@container/chat`, and below 420px the changes bar, the history bar and the composer chips drop their words to icons (tooltips keep the names) and the chip row stays on one line, the model chip giving way first. A model id the provider's list has not labelled is shown by `modelDisplayName` (`claude-opus-5-5` → `Opus 5.5`). It never goes into picture-in-picture (`NON_PIP_TAB_TYPES`: the bridge accepts messages only from an iframe whose parent is the main window, and PiP would make the PiP window its parent). A design already in the grid stays there; a phone always opens it as a tab.

**Storage** (`src/services/design/`, REST under `/api/project/:name/designs`, `src/server/routes/designs.ts` plus one sub-router per feature):
- `designs/<slug>/` is the design: `index.html` (the entry), `design.json` (`title`, `kind`, `entry`, timestamps and the agent's `tweaks[]`; unknown fields are carried through) and whatever else the agent writes.
- `designs/DESIGN.md` and `designs/tokens.css` are the *default app's* design system (every project has one, implicitly, at the project root) shared by every design that belongs to it — a page links `../tokens.css` and `../systems/default/kit/app.css`. `DESIGN.md`'s `## Screens and components` section maps each screen to the source files that build it, so a design session can read them and reproduce a screen faithfully.
- **Declared apps** (`design-systems.service.ts`, `design-systems-paths.ts`, REST `/api/project/:name/designs/systems`, mounted before `/:slug` since `systems` is a reserved slug): a monorepo or a container folder (Nxsys's `payroll-fe`, `umbrella-fe`…) can have more than one UI app, each with its own design system. An app is `designs/systems/<id>/system.json` (`label`, `root` relative to the project, `platform: "web" | "mobile"`, server-recorded `builtFrom`); its `DESIGN.md`/`tokens.css`/`kit/` live in that same folder — except `default`, whose files stay at the legacy `designs/` root and are never moved. Settings → Design's "Apps in this project" (`design-apps-settings-section.tsx`) declares, edits and removes them (no auto-detection); a design's `design.json` carries `system: "<id>"` (absent = `default`).
- **Showcase and automatic setup.** Each app has a showcase design at the fixed slug `system-<id>` (manifest `showcaseFor`), listed in the sidebar's own "Design systems" group (`design-systems-sidebar-group.tsx`) instead of the ordinary Designs list. Most users do not know what a design system is, so nothing asks them: the first design turn of any kind for an app whose `DESIGN.md` does not exist yet carries an extra instructions block (`design-instructions-auto-setup-block.ts`, embedding `buildDesignSystemInitPrompt`'s own text so the two cannot drift) that tells the agent to notify the user in one line, set the system up itself — `designs/systems/<id>/` and the showcase's `designs/system-<id>/index.html` are explicitly writable for that one turn, the only exception to "Where to work" — then build what was actually asked for. `chatService.resolveDesignOptions` gets the showcase design's own folder and manifest ready first (`ensureShowcaseDesign`), so the agent only ever has to write its `index.html`. The canvas More menu's "Set up design system" still gets or creates that showcase and auto-sends the brief as an ordinary chat message, for a manual re-run (the stale "Refresh" flow); a tab that has not mounted its composer yet is retried for up to 2 s before falling back to a plain prefill. `builtFrom` (`git rev-parse HEAD` of the app's root) is recorded server-side, via the same debounced hook as the turn snapshot (`design-turn-snapshot.ts` → `recordBuiltFromAfterDesignTurn`): unconditionally after a showcase session's turn (what the manual re-run relies on to clear "may be outdated"), or, for an ordinary design, only the one turn that leaves `DESIGN.md` in place while `builtFrom` was still absent — never on a later, unrelated edit.
- **Stale reminder** (`design-systems-stale.ts`, cached per (root, HEAD)): comparing `builtFrom.commit..HEAD` restricted to the app root, a theme/style-config file changed (`tailwind.config.*`, `postcss.config.*`, anything named or pathed like theme/tokens/variables, a `styles/`/`theme/` `.scss`/`.less` partial) or at least 20 changed UI files makes it stale ("may be outdated (N UI files changed)"); no repo, no `builtFrom`, or a timed-out `git diff` is "unknown", shown as "built <date>", never as stale.
- `designs/<slug>/.design/` is the canvas's own data and is never part of the design: its `.gitignore` is `*`, the file watcher skips it (`file-watcher/ignore-rules.ts`), the preview route never serves it. `history/<id>/{meta.json,files/}` holds snapshots (`turn`, `pre-restore`, `before-edit`, `manual`; 100 protected + 30 `before-edit` kept, plus every snapshot a share link pins, which no prune removes; tree-hash dedupe, a design over 50 MB or 5000 files is skipped), `comments.json` the pinned comments and their reply threads, each entry carrying its author (the owner, or a reviewer of one share link). Because nothing there is watched, History and Comments refresh on `design:history_changed` / `design:comments_changed` from `/ws/global` (`design-events.ts`).
- Restore snapshots the current state first and swaps through a journal (`design-restore-journal.ts`), so a crash mid-restore is finished from the staged copy on the next access rather than leaving half a design.
- Every tree operation goes through `design-safe-walk.ts` (no symlinks, no FIFOs, no credential paths, depth and size caps).

**The design session** is an ordinary chat session whose `session_metadata.design_slug` is fixed at creation (`POST /chat/sessions` with `designSlug`, accepted only on a provider with `supportsDesignInstructions` — Claude and Codex). `chatService.prepareSendOptions` rebuilds the instruction block from the stored slug on every turn, whoever sends it (WebSocket, `ppm chat send`, scheduler, bots): Claude gets it appended to the `claude_code` preset, Codex as `developerInstructions` (`design-instructions.ts`). The permission mode defaults exactly as for a new chat (the provider's configured default, normally `bypassPermissions`), because a design agent reads and searches the project constantly and a stricter default asked on every file. A user who picks `acceptEdits` for a design session gets the tighter design policy: project file reads and writes are approved, shell and every other tool ask (`design-tool-policy.ts` for Claude, `workspace-write` + `untrusted` for Codex). Every `done`, and every terminal background task, schedules a `turn` snapshot 2 s later (`design-turn-snapshot.ts`). The tab keeps the session in design mode: a fork is swapped in place, `/clear` starts the next session in the same tab, the embedded history lists only this design's sessions, and opening a design session from anywhere focuses its design tab (`openSessionInItsTab`, `tabSessionId()` in `src/web/lib/tab-session-id.ts`).

**The user's design instructions** (Settings → Design, `design-settings-section.tsx`; `GET/PUT /api/settings/design`, `src/server/routes/design-settings.ts`) are one global text (config row `design.instructions`, 8 KB UTF-8 cap, `design-settings.service.ts`). `design-user-section.ts` appends them after PPM's block, quoted in a `<user_design_instructions>` block under a statement that PPM's rules win. `/name` and `$name` mentions (`src/shared/design-skill-mentions.ts`) are resolved per session against the skills that provider can load (`design-skill-sources.ts`: Claude's slash discovery for the project narrowed to `.claude`, `CLAUDE_CONFIG_DIR` and plugins, since the Skill tool cannot run a `.codex`/`.ppm` skill the composer also lists; Codex's `skills/list` for the session's cwd and account): Claude is told to invoke the canonical name with the Skill tool, Codex to use `$name` (Codex's own mention syntax, the same rewrite `provider-skill-sigil.ts` does in chat). A name found nowhere is "not a skill, read it as text", any mention adds the ask-before-installing rule, and an unreadable list (an empty codex answer counts) marks the names unchecked; listing has a 5 s timeout and a 60 s back-off after a failure so a broken codex cannot spawn an app-server per turn. The editor reuses the composer's `SlashCommandPicker` and `slash-trigger.ts`. When nothing named resolves and no `ui-ux-pro-max` is installed, the pane offers to install it (a hint in New Design points there): `POST /api/settings/design/skill` runs `design-skill-install.service.ts`, which downloads the `ui-ux-pro-max-cli` tarball pinned by version (`design-skill-suggestion.ts`) and SHA-256 (`DESIGN_SKILL_PACKAGE`) and writes exactly what upstream's `uipro init --ai <claude|codex> --global` writes, for each configured design provider — Claude's skills folder (`$CLAUDE_CONFIG_DIR/skills`, else `~/.claude/skills`), Codex's `~/.agents/skills` — never replacing a folder that is already there. The pane then names `/ui-ux-pro-max` in the instructions, saved at once unless the draft has unsaved edits. The upstream commands stay behind "Install it yourself instead"; the skill's scripts need Python 3, which PPM reports and does not install. `tests/e2e/design-skill-install-e2e.ts` compares the result with upstream's file for file. Claude snapshots its system prompt at a session's first request and Codex reads developer instructions on connect, so a change reaches new design chats; the section is cached per session and text. e2e `tests/e2e/design-settings-e2e.mjs`.

**The canvas** (`src/server/routes/design-preview.ts`):
- `POST /api/design-preview` (authenticated) mints a token for one design and one purpose. A canvas token lives 30 min idle and 8 h at most, and is extended only by authenticated refreshes; within the last hour a refresh rotates it. Print and standalone tokens last 10 min and cannot be refreshed. Unauthenticated content reads never extend a token (`design-preview-tokens.ts`).
- `/api/design-preview/content/<token>/<slug>/…` is mounted before auth and serves `designs/<slug>/**` plus two read-only aliases, `../tokens.css` and `../systems/<id>/**` (an app's folder; `default` remaps to the legacy `designs/` root), nothing else (`preview/design-preview-scope.ts`). ACAO is `null`, which answers the sandboxed document's `Origin: null` and nobody else.
- `buildDesignCsp` (`preview/design-csp.ts`): `sandbox allow-scripts` (with `allow-modals` for the print view only), inline scripts and `'unsafe-eval'`, the CDN hosts in `src/shared/design-cdn-hosts.ts` for scripts, styles, fonts and images, and `connect-src` limited to the design's own files. Accepted residuals: jsdelivr and unpkg execute any npm/GitHub code, and a design script can still navigate its own frame; there is no shell `frame-src`, so the bridge's link guard and the 3 s liveness check are what catch it.
- The HTML is instrumented with parse5 (`preview/html-instrument.ts`): every source element gets `data-ppm-id`, its start-tag offset in the BOM-less text, valid only for that file's `gen` (16 hex chars of SHA-256; linked stylesheets report theirs in `cssGens`). The bridge script is the first thing in `<head>`.
- A dead token serves the expired page (`preview/expired-page.ts`), which posts `expired`; the canvas re-mints and reloads.

**Bridge and trust model** (`src/shared/design-bridge-protocol.ts`, frame side `src/services/design/bridge/`):
- Messages are `{ppm: "design-bridge", v: 1, nonce, type}` envelopes. The parent accepts one only from the iframe's current `contentWindow` *and* with the nonce minted for the current load (`?n=`), and validates every field. A frame that navigated itself is still the same `contentWindow`; only the nonce tells a foreign page apart.
- *Pages of one design.* The bridge cancels every link out of its document and reports it as `navigate-blocked`. When the link names another `.html` page of the same design under the same canvas token (`designPageFor` in `use-design-canvas.ts`), the parent loads that page itself, with a new nonce, so a design made of several pages can be clicked through; a token reload keeps the page and picking another variant goes back to it. Anything else (another design, the `systems/` aliases, another origin, a dot-folder, a non-HTML file) stays blocked and shows as *Link blocked*.
- Everything the frame sends is untrusted, because the page's own scripts can post the same shapes. Nothing is ever written on a frame message alone.
- Bridge features ship as `fn.toString()` (`bridge-script.ts`), so they may use only what they are handed; shared helpers travel as `ppm.lib`.
- Every `ready` is a new document: a live reload, a token rotation, or the tab pool reparenting the iframe (which reloads it with the same URL). Features register `onReplay` to put their state back (scroll, picker, pins, Move target).

**Write-backs:**
- *Comments.* An anchor is `ppmId` + tag + text quote with prefix/suffix + a CSS path. It is re-resolved on every `ready` (same tag only, 0.55 similarity threshold, orphaned rather than guessed) and re-checked against the source by the server. The element context in a prompt is a snippet the server slices from the source (`design-comment-element-context.ts`), fenced as untrusted (`design-comments-prompt.ts`). "Send to AI" shows the whole message first and only fills the design chat's composer. A comment is a thread: anyone who can see it replies, the panel opens a thread in its own place (side panel, or the phone's sheet), and reviewer threads read "<name> · via <link label>" (see Share links).
- *Tweaks.* `design.json` declares controls bound to CSS custom properties. Moving one restyles the frame live; Apply patches the last winning declaration in the design's own `:root` or appends a `:root` block (`source/tweak-patch-plan.ts`). A value set last in `../tokens.css` or `../systems/<id>/**` (both read-only), inside an at-rule or behind `!important` is refused, and values pass an allowlist, not a denylist.
- *Move and resize.* The frame's `transform-commit` is a proposal. The parent writes it only with Move on, the chat idle, its own target, the current `ready` gen and `navigator.userActivation.isActive` (`src/web/lib/design/design-transform-proposal.ts`). The server re-checks the gen (409 `stale`) and the tag at the offset (409 `element-moved`), rate-limits (1 per 500 ms, 30 per minute), snapshots `before-edit` and writes only `translate`/`width`/`height` px into that element's `style` attribute.
- *Undo* reverses the exact spans a canvas write replaced, with 32 characters of context on each side, so later AI edits elsewhere survive. The journal is in memory (50 writes per design, lost on restart); `cannot-undo` points to History (`design-edit-undo-journal.ts`).

**Asking first, and variants.** The instructions tell the agent to ask at most 3 short questions, in one go, before the first build when the request leaves purpose, audience, content, style, page vs deck or the number of variants open (Claude with `AskUserQuestion`, Codex in a plain message), and never for edits or when told to just build. A design holds up to 5 variants: `index.html` is variant 1, `variant-2.html`… sit beside it, and `design.json` lists them as `variants: [{ file, label }]`.
- `src/shared/design-variants.ts` parses that list tolerantly (flat `*.html` names only, deduped case-insensitively, entry forced first, capped at 5, labels 40 chars); `design-variants-resolve.ts` also drops files that do not exist yet. The summary carries `variants` and `variantWarnings` (shown in the canvas issues badge). A top-level page other than the entry appearing refetches the summary (`mayChangeVariants`), since an agent writes the manifest before the pages.
- The switcher (`variants/`) is a toolbar menu on desktop and a More-sheet section on phones, shown from 2 variants; the choice is per design per device (`design-view-prefs.ts`) and falls back to the entry when the file leaves the list. Switching re-points the canvas through the token *refresh* (`retarget` in `use-design-preview-url.ts`), which keeps the token; `POST /api/design-preview` takes `entry`, which must be a listed variant. Comments, tweaks, move/resize and checks already key on the `ready` file; the print/standalone views, the single-HTML export and the "Build in new chat" brief use the variant on screen (the ZIP is the whole folder), and the automatic check says how many variants went unchecked.
- Keeping or dropping a variant is done by the agent in the design chat, not from the canvas (there is no "Use this variant" button): the instructions tell it to make the kept file `index.html`, delete the dropped ones and update `variants` in `design.json` (or leave the field out for a single variant). The turn snapshot already covers what it deletes, so it is recoverable from Version history.

**Exports** (`src/server/routes/design-export.ts`, `src/services/design/export/`, client `src/web/components/design/export/`):
- ZIP: the design folder plus `DESIGN.md`/`tokens.css`, and each app the design's own files reference via `../systems/<id>/` (re-rooted to `systems/<id>/**` in the zip; for `default` that means copying its legacy root files under `systems/default/`, since a static zip has no server-side alias to remap them), no dotfiles, `.design/` or `system.json`, capped at 5000 files / 512 MB.
- Standalone HTML: local CSS, images, fonts and scripts inlined as data URLs within per-asset and total budgets, `../systems/<id>/**` assets included the same way as `../tokens.css`. Whatever stays linked is listed (`X-PPM-Export-Warning-List`).
- PDF: the print view is a print-purpose token with `@page` rules and one page per `section.slide`, opened by a real `rel="noopener noreferrer"` link. Fidelity is the browser's own print engine.
- PPTX: the bridge measures the laid-out slides (`bridge-extract-slides.ts`), `pptx-slide-mapper.ts` turns them into native text boxes, shapes and images, and `pptxgenjs` runs in a lazy chunk (`pptx-export.ts`). Gradients and shadows are approximated and images the canvas cannot read are skipped; each one is listed after the save, with the fonts PowerPoint needs.
- Every download Blob is `application/octet-stream` (`design-export-client.ts`).
- *Build in new chat* (a toolbar bar button, replacing "Hand off to code") opens a new, ordinary chat with an editable brief (`design-handoff-prompt.ts`, treats everything under `designs/` as untrusted reference material) and a screenshot of the variant on screen attached as an image — the same self-check screenshot `design_check` uses (`runCanvasCheck`), fed into the new tab's composer through its own drop path (`pendingAttachmentDataUrl` tab metadata → `externalFiles`). A capture failure still opens the chat, just without the image, and says so in a toast. Export stays for building on another machine.

**Canvas self-check.** The agent runs on the server and never sees the canvas, so the frame measures itself (`bridge-layout-grid.ts`, `bridge-layout-boxes.ts`): grid items auto-placed into implicit tracks (found with an absolutely positioned `1 / -1` probe, whose box is the explicit grid), sideways page overflow, elements running off the viewport, text cut off by an `overflow: hidden` ancestor, content squeezed under 4 px, and overlapping in-flow siblings; the parent adds the runtime issues it collected and the device frame. At most 30 findings of 300 characters, validated again by the parent and the server (`src/shared/design-canvas-check.ts`) and fenced as untrusted when an agent reads them.
- *`design_check` tool.* `/api/design-mcp` is a minimal MCP Streamable HTTP endpoint (JSON responses only) mounted before auth and authorized by a per-session capability token (`design/mcp/`, in memory, stored by SHA-256, bound to session + project + slug, revoked with the session). `chatService` adds it to a design session's options with a URL on the port the server actually bound (`server-listen-address.ts`). Claude gets it as an `http` MCP server with the token in `Authorization` and the tool pre-approved; Codex gets a `mcp_servers.ppm_design` config override on `thread/start`/`thread/resume` with `bearer_token_env_var`, so the token lives only in that app-server's environment. A call emits `design:check_request` on `/ws/global`; the first open canvas POSTs `/designs/:slug/check/:requestId` (authenticated, 768 KB cap) and the tool returns the text plus a JPEG screenshot (≤ 1280 px, ≤ 400 KB) drawn in the frame by `modern-screenshot`, whose source the parent sends in the lazy chunk it lives in. No canvas open means an error after 20 s.
- *After each turn* (`use-design-auto-check.ts`): when the canvas reloaded during the turn or within 8 s of its end, it is measured once quiet for 700 ms; findings go into the issues badge and, at most twice per user message, back to the agent as a `[Canvas check]` message — sent only into an empty, idle composer, otherwise added as a chip.
- Real-browser check of the grid rule and the screenshot: `node tests/e2e/design-canvas-check-e2e.mjs` (no PPM server; needs Playwright and Chrome).

**Share links** let someone outside PPM look at a fixed version of a design and comment on it, without a PPM account (`src/services/design/share/`; owner REST `/api/project/:name/designs/:slug/shares` in `design-shares.ts` and `GET /api/design-shares/address`; the reviewer surface `/s/<code>` in `src/server/routes/design-share-guest*.ts`; owner UI `src/web/components/design/share/`; reviewer page `src/web/design-share-page/`).
- *What the owner does.* The toolbar's Share (the More sheet on a phone) opens a dialog: up to 20 labelled links per design, each pinning a version (a snapshot taken now, or one from History) with an expiry of 1, 7 (the default) or 30 days, never, or the end of a chosen day up to a year ahead. A link can be copied again at any time, opened as a reviewer, renamed, given a new expiry, moved to the latest version ("Update to latest" lists the files that changed before Confirm, `design-share-changed-files.ts`), given a new code, revoked (final) or deleted, each of the last two optionally with that link's comments. A change writes only the fields it names, against the row as it is after any snapshot (`applyShareLinkChange`), so a revoke or new code from another tab survives an Update to latest still running, and that re-pin is then refused. Deleting a design deletes its links, so a later design reusing the slug inherits none.
- *Codes are derived, not stored* (`design-share-code.ts`): base64url HMAC-SHA256 of the link id and a code version, keyed by `design-share.key` in the PPM dir. The `design_share_links` table keeps only the code's SHA-256, so a copied `ppm.db` or backup opens nothing while the owner can still copy the link. Deleting the key retires every code at once (links read "Needs new code"); New code bumps the version.
- *What a reviewer can load.* `/s/<code>/f/<slug>/…` is read from the pinned snapshot only (`resolveSnapshotScopedPath`), never the live design and never another design. The one exception is an allow-list served live (`preview/design-guest-alias.ts`): `tokens.css`, and for the app the snapshot's `design.json` names, `systems/<id>/tokens.css` and `systems/<id>/kit/**`. It is deliberately not the canvas's `systems/<id>/**` alias, which for the `default` app is `designs/` itself. HTML gets the guest bridge (`bridge/guest-bridge.ts`: picker, pins and navigation guard, nothing that proposes a write) under the design CSP rooted at the link's own file root.
- *Mount.* `/s` is a Hono sub-app mounted after the access log and ahead of `cors()`, `/api` authentication and the static fallback, so no `/s` response carries `Access-Control-Allow-Origin: *` and range bodies survive. A catch-all answers every other `/s` path with the one invalid page (404, the same body whatever the reason), so none reaches the app shell or its service worker. Every response is `no-store`, `no-referrer` and `noindex`, and the access log cuts the code out of the path.
- *The reviewer page* is a second Vite build (`vite.share.config.ts`, chained in `build:web`; no PWA plugin, assets under `assets/share-*`), served only from `/s/<code>` under its own CSP (own origin only, no workers, no manifest, no framing); the static route refuses its folder. It shares PPM's origin, so it never reads or sends the PPM token and renders reviewer names and text as text only. Phone: variants in a select, threads and the composer in a bottom sheet; desktop: device frames and a side panel.
- *Threads are per link.* Reviewers on one link see and reply to each other's threads; links never see each other's, and the owner's own canvas comments are never shown. A reviewer is a name plus a random browser key (`X-PPM-Guest-Key`, kept per link in that origin's storage; the server stores its SHA-256). A reviewer edits and deletes only their own entries, and a root with replies can be edited but no longer deleted; resolving, sending to the AI and re-anchoring are the owner's, who can delete any reviewer entry but not rewrite it. Reviewer quotas are separate from the owner's comment cap, so reviewers cannot fill it. Writes also need `X-PPM-Request: 1` and a JSON body (`crossOriginRefusal`).
- *Refresh is polling, not SSE*: the Cloudflare tunnel does not pass a client's disconnect through to PPM, so a held connection would leak. The page polls every 10 s while visible, at once after its own write and on becoming visible, backing off to 60 s on failure. An unchanged poll is a 304 from an ETag built from a per-design revision counter, the comment file's `stat` and the pinned snapshot, without reading `comments.json`.
- *Re-pins and revokes reach an open page.* `/info` and every thread list carry `versionId`, the pinned snapshot. A list naming another one shows "This design was updated" with Reload; a new comment names the version it was made on and is refused (409 `version-changed`) when the link now shows another. Every reviewer write checks the link again once it holds the design lock (`assertGuestLinkOpen`), so one queued behind a snapshot is refused, and notifies nobody, if the link was revoked, expired, re-coded or paused meanwhile.
- *Sign-in off pauses sharing.* With PPM sign-in off no code opens anything and no link can be created; the dialog says "Turn on PPM sign-in first" with a link to Settings → General and lists the links as "Paused: sign-in is off". They open again once sign-in is back on.
- *The address* (`design-share-address.ts`; cached 5 s for reviewer requests, read fresh for the owner's dialog) is the review address below whenever that is switched on, connected or not: falling back to PPM's own tunnel would hand reviewers an address that reaches all of PPM, so while it reconnects a stable hostname is kept with a warning and a quick one has none, and when no supervisor will ever act on the switch (none, or one from before `reshare`) the warning says to restart instead. Otherwise it is the named tunnel's stable host when on, else the quick tunnel's, with a warning that it changes; under a supervisor it is read from `status.json` directly, because `tunnelService.getTunnelUrl()` keeps a URL that is gone. The dialog says when the address opens PPM itself. With no public address, Copy gives `location.origin`, which opens only where this PPM is reachable.
- *The dialog's Review-only address card* (`review-address-card.tsx`) switches the review address on and off and sets a domain up in place, so the option is found where links are made — including when PPM's own public link already gives them an address. It is Settings → Remote Access → Review links in small: the same status polling (`use-share-host-status.ts`) and the same Cloudflare sign-in and hostname steps (`review-address-setup.tsx`), with "which tunnel" asked only when PPM's own link is on a domain. Turning it on goes through the address block's start, so the block shows it coming up.
- *The review address* (`src/services/share-host/`) lets links open while PPM itself stays private. A separate process the supervisor runs (`ppm __share_host__`, `share-host-worker.ts`) listens on loopback and forwards only `/s`, `/s/*` and `/assets/share-*` to the server, answering everything else itself with a 404 (`share-host-gateway.ts`), so no editor, `/api`, sign-in or WebSocket answers there whatever token is sent. It drops `Authorization` and `Cookie`, keeps `Host` and `CF-Connecting-IP`, caps bodies at 64 KB, and exits once its supervisor is gone. A connector of its own publishes it (`share-host-connector.ts`, `cloudflared-share.log`): a temporary trycloudflare address, the user's domain on a tunnel of its own (`ppm-share-<host>`), or the user's domain as a second hostname on PPM's named tunnel. In that last mode exactly one connector uses the tunnel, because Cloudflare spreads a hostname's requests over every connector of a tunnel: PPM's own while its public link is on (share hostname → worker, PPM's hostname → PPM, then 404), the share host's while it is off (share hostname → worker, then 404). Once a review hostname has been set up, PPM's named connector routes by hostname even when it carries no review route (switched off, worker down, moved to another tunnel): that DNS record still points at PPM's tunnel, and `--url` would answer it with PPM. The choice is the `share_host` config row (its run token a secret key), set up in Settings → Remote Access → Review links through `/api/share-host/*` (`share-host-setup.service.ts`, sign-in required); the server tells the supervisor with `reshare`, and a supervisor that predates it is reported as needing `ppm restart`. Run state is in `status.json` (`shareHostPid`, `shareHostPort`, `shareHostUrl`, `shareHostTunnelPid`, `shareHostWarning`).
- *Rate limits* (`design-share-rate-limit.ts`) are separate budgets, so polls cannot starve asset loads: files 1200 a minute and page/info/comment reads 120 a minute per client; writes 500 ms apart and 20 a minute per reviewer; 30 writes a minute per link, whoever sends them. The client is the peer address, and `CF-Connecting-IP` is believed only from a loopback peer whose `Host` is a hostname a connector on this machine forwards — PPM's tunnel's or the review address's (`design-share-client-key.ts`). Behind the supervisor every LAN and Tailscale reviewer arrives from loopback and shares one bucket; the budgets are sized for about ten such reviewers. A LAN client can forge both headers and choose its key, which buys nothing against the per-link cap.
- *Reviewer text and the AI.* A reviewer thread reaches the design chat only through the owner's Send to AI, with tags neutralised, fences neutralised, inside a `text` fence under a reviewer-specific untrusted header (`design-comments-prompt.ts`, `src/shared/untrusted-text.ts`); names and link labels are reduced to one quoted line. Nothing else a reviewer chose is printed: no selector for a reviewer's root, and its tag only when the server matched it in the source; any selector at all must have the exact shape the bridge's `cssPathOf` builds (`CSS_PATH_RE`). Residual risk, accepted: the model still reads the text, and in a design session file reads and writes are approved across the project, so a persuasive comment could talk the agent into copying project files into the design, which a later Update to latest would publish. What limits it is the header, the `.design/` ban in the instructions, the owner reading the whole message and sending it themselves, and the changed-files list before a re-pin. Also accepted: a design's own HTML can override the referrer policy toward the CDNs the design CSP allows and so leak the code; that HTML is the owner's.
- *Notifications.* A reviewer's new comment or reply (not an edit or delete) raises the `design_review` event, "Reviewer comments" in Settings → Notifications, coalesced per link and sent at most once a minute (`design-share-notifier.ts`); its click opens the design, never a `/s/` tab.
- e2e: `PPM_PLAYWRIGHT_MODULE=<playwright>/index.mjs node tests/e2e/design-share-e2e.mjs` (owner on a desktop, one reviewer on a phone and one on a desktop, sign-in off, revoke, a server restart); owner-side threads and the fenced prompt: `tests/e2e/design-comment-threads-e2e.mjs`.

End to end: `tests/e2e/design-mode-e2e.mjs` (1366 px and 390 px, isolated server, scripted providers; `PPM_DESIGN_E2E_ONLY=variants` runs the named steps only), including declaring an app, the New Design dialog's app picker (no setup step in it any more), a design's own first turn auto-setting its app's system up and building on it in the same turn, its showcase and stale reminder (`fixtures/design-mode-steps-systems.mjs`); Settings → Design itself is `tests/e2e/design-settings-e2e.mjs`.

## Terminal Flow

```
User clicks Terminal tab
    ↓
TerminalTab.tsx mounts
    ↓
useTerminal hook opens WebSocket: WS /ws/project/:name/terminal/:id
    ↓
TerminalService.spawn() creates PTY (Bun.spawn)
    ↓
xterm.js renders terminal emulator
    ↓
User types: "npm test"
    ↓
xterm.js captures key event
    ↓
Sends via WebSocket: { type: "input", data: "npm test\n" }
    ↓
TerminalService.write(pty, "npm test\n")
    ↓
npm process spawned inside PTY
    ↓
Output captured: "PASS: all tests\n"
    ↓
TerminalService sends: { type: "output", data: "PASS: all tests\n" }
    ↓
xterm.js renders output
    ↓
User resizes window → xterm.js resizes terminal
    ↓
Sends: { type: "resize", cols: 120, rows: 40 }
    ↓
TerminalService calls pty.resize()
    ↓
Shell (bash/zsh) receives SIGWINCH signal
    ↓
Terminal state updated
```

A terminal with no layout is never fitted. That covers the dock's active tab while the dock is hidden, which on a phone is every restore because the dock comes back collapsed, and any tab parked off-screen. FitAddon would propose its 2x1 floor for such a terminal, and zsh with a themed prompt aborts on the next keystroke after being redrawn that narrow. The server also drops any size below 20x2 (`src/shared/terminal-size.ts`). Until the terminal is shown, the shell keeps its last real size, or 80x24.

### Terminal selection to chat

A selection in the terminal offers the editor's two actions, Add to current chat and Add to new
chat, in a small bar under the selection's last row (over its first row when there is no room
under it), as Cursor shows its Add to Chat. `terminal-selection-chat.tsx` draws it; `useTerminal`
hands it the xterm instance. Either action adds the selection as a context chip
(`sendToChat({ asContext })`, label "Terminal selection") and clears it, which takes the bar away.
On a phone the selection is made in select mode and the buttons are 44px tall.

Four details are load-bearing:

- xterm reports a selection on mouseup, never during the drag, so the bar does not chase the
  pointer. But it says nothing about a selection identical to the last one it reported, and its
  `clearSelection()` — which it also runs when the user types with something selected — does
  not forget that one, so selecting the same text again showed no bar. The component therefore
  also reads the selection on the mouseup that ends a press in the terminal, in the document the
  terminal is in at that moment (a tab can move into a picture-in-picture window).
- `getSelectionPosition()` is documented as 1-based and returns 0-based columns and buffer rows,
  the end column exclusive; the e2e measures the bar against the rows it selected.
- The bar is a sibling of xterm's container, not a child: in select mode that container turns
  every touch into a selection gesture, which would swallow a tap on the buttons.
- It is positioned by hand on xterm's `onRender`, which a scroll, a resize and new output all end
  in, and hidden while none of the selection is in view.

---

## Git Integration Flow

```
User right-clicks file in FileTree
    ↓
Context menu shows "Stage" option
    ↓
User clicks "Stage"
    ↓
FileActions.tsx calls POST /api/project/:name/git/stage
    ↓
Sends: { path: "src/index.ts" }
    ↓
GitService.stage(projectPath, "src/index.ts")
    ↓
Executes: git add src/index.ts (via simple-git)
    ↓
Returns: { ok: true }
    ↓
GitStatusPanel.tsx refreshes: GET /api/project/:name/git/status
    ↓
GitService.status() returns:
    {
      current: "main",
      staged: ["src/index.ts"],
      unstaged: ["README.md"],
      untracked: ["temp.log"]
    }
    ↓
UI updates: "src/index.ts" moves from "Unstaged" to "Staged"
```

### Source Control, Review changes and Git Graph — one flow

The three are views of one thing, the working tree and the commit about to be made, and they read
and write it through the same routes, so they cannot disagree about a rename, a conflict or the
message being written.

- **What is changed**: `GET /git/changes` (`src/services/git-changes/git-changes.service.ts`)
  answers the branch (upstream, ahead/behind), the operation stopped part way (`git-operation.ts`
  reads the rebase/merge/cherry-pick/revert markers in `--absolute-git-dir`, which in a linked
  worktree is `.git/worktrees/<name>`), and one row per file with its blocks on both sides —
  staged (HEAD → index) and open (index → working tree) — without their lines. One
  `git status --porcelain=v2` names the files (`porcelain-v2.ts`), then at most one `git diff` per
  side covers all of them, cut back into files while it streams (`diff-sections.ts`); untracked
  files go through a throwaway index, at most 400 of them and 4 MB each, beyond which a file is one
  whole-file block. Every diff uses `PATCH_DIFF_ARGS`, so a block's id is the fingerprint the hunk
  routes (`src/services/git-hunks/`) resolve a request by. It runs with `GIT_OPTIONAL_LOCKS=0`: it
  runs on a poll, and a refreshed index would take the lock from under the user's own
  `git commit`. `GET /git/changes/file?path=` adds the lines of one file. Shapes in
  `src/shared/git-changes.ts`.
- **Writes**: blocks and lines are staged, unstaged and discarded through the hunk routes. Undo
  last commit, publish, pull and the stash are `src/services/git-workflow/git-workflow.service.ts`
  (pull adds `--no-rebase` only when the repository configures no strategy; stash apply/pop use
  `--index` and first check the hash of `stash@{n}`). After every POST on the git router a
  middleware emits `git:changed` (`git-events.ts`), relayed on `/ws/global`, failed commands
  included; Source Control, the Review tab, the Git Graph and the status bar's poller
  (`useGitChangesPoller`) read again about 300 ms later.
- **Discard Undo**: `src/services/git-discard-journal/` keeps what a discard threw away in
  `<ppm dir>/git-discards/<repo key>/` — the reversed patch for a block (Undo only while the file
  is still exactly what the discard left), the bytes for a whole file, written before the discard
  runs (Undo only while every file is still what the discard left) — for a day, 100 per
  repository, nothing over 20 MB.
- **One commit message per repository**: `src/services/git-commit-draft.service.ts` keeps it in
  `chat_drafts` (session id `git-commit`, keyed by the repository's real path, left alone by
  `deleteOrphaned`), behind `GET/PUT /git/commit-draft`; a change goes out as `git:commit-draft`
  with the sender's client id, so the sender ignores its own echo. Browser side
  `src/web/stores/commit-draft-store.ts` (saved 300 ms after the last keystroke) and
  `src/web/hooks/use-commit-draft.ts`.
- **Source Control**: `src/web/components/git/git-status-panel.tsx` with `git-branch-row.tsx`,
  `git-commit-composer.tsx`, `git-change-row.tsx` / `git-change-tree.tsx`,
  `git-operation-banner.tsx`, `git-stash-section.tsx` and `git-confirm.tsx`; data from
  `src/web/hooks/use-git-changes.ts`, and the decisions (checkbox state, sync button, hints) as
  pure functions in `src/web/lib/git-changes-view.ts`.
- **Review changes**: the `git-review` tab type, one per project and repository
  (`src/web/components/git-review/`, `src/web/hooks/use-git-review.ts`, opened through
  `src/web/lib/open-git-review.ts`). `src/web/lib/git-review-model.ts` puts staged blocks, open
  blocks and the tab's own discards in one list by the one coordinate they share, the line in the
  index version of the file. Code lines reuse the session review's `review-tokens.tsx`.
  **Inline or side by side** is one synced UI pref, `diffSideBySide` (default on), shared with
  the diff tab (`diff-viewer.tsx`, where it is Monaco's `renderSideBySide`); a phone is always
  inline. In this tab inline is the block list above, and side by side is
  `git-review-side-by-side.tsx`: the focused file whole in Monaco's diff editor
  (`/git/file-full-diff?ref=HEAD`, HEAD left so staged blocks stay visible, working tree right,
  `hideUnchangedRegions` on), each block's bar (`ReviewBlockBar`, the list's own) rendered by
  portal into a view zone above its first changed line on the right. Staged and discarded blocks
  are numbered by the index, so `src/web/lib/git-review-side-by-side.ts` moves them into
  working-tree lines through the open hunks. A line pick and a file with a whole-file block other
  than a deletion (binary, rename, …) show the block list. The keys reach the tab from Monaco's
  own input because the desktop exempts `[data-review-diff]` from its "somewhere to type" check.
- **Git Graph** (`packages/ext-git-graph/`): the working tree, the blocks and the draft come from
  PPM's routes (`ppm-git.ts`), and so do the writes of the inspector and the toolbar: stage,
  unstage, discard and its Undo, commit and Undo last commit, Fetch, Pull, Push, Sync and Publish,
  stash save, apply, pop and drop, and Abort/Continue. The rest still runs git itself (`spawnGit` in
  `extension.ts`, `reflog-view.ts`, `rebase-view.ts`) and sends no `git:changed`: the commit,
  branch, tag and stash menus (checkout, merge, rebase and its Skip, cherry-pick, revert, reset,
  creating, renaming and deleting branches and tags, a branch from a stash, deleting a remote
  branch), the Reflog and Rebase views, worktrees, submodule updates, remotes and the user name.
  Source Control and the Review tab see those when the file watcher reports a change to the working
  tree, or at their next 5 s poll; the status bar at its next 10 s one. A write that bypasses the
  routes is heard by nobody until then — the toolbar's Fetch once ran `git fetch` itself and left
  the status bar on "synced" for up to 10 s. The webview's script is built from the
  `webview-script-*.ts` modules into one `<script>`. Its file icons are the app's: the panel posts
  `__ppm.fileIcons` with file names and `src/web/components/extensions/webview-file-icons.ts`
  answers with each name's class and only the drawings those classes need, the light-theme ones
  rewritten to `:root[data-ppm-theme="light"]`. Its 5 s poll also reads `for-each-ref` and
  `stash list`, so a ref moved outside PPM triggers a full re-read.

---

## Frontend Performance Optimization (v0.9.86+)

### Memory & Re-Render Reduction

**1. useShallow Pattern (Zustand)**
- All destructured store selectors wrapped in `useShallow()` (36 sites)
- Prevents unnecessary re-renders when object properties mutate
- Example: `const { messages, addMessage } = chatStore(useShallow(...))`

**2. Component Memoization (React.memo)**
- 10 heavy components wrapped (CodeEditor, MessageBubble, ProjectBar, ProjectAvatar, TerminalTab, PanelLayout, Sidebar, StatusBar, StatusBarEntry, TabBar, TreeNode)
- Memoization skips re-renders if props unchanged
- Paired with `useCallback` to maintain stable references

**3. Lazy Loading**
- MarkdownRenderer lazy-loaded from 3 sites (reduces initial bundle)
- Mermaid diagram support loaded dynamically only when diagram syntax detected

**4. Code Splitting (vite.config.ts)**
- 5 vendor chunks: `vendor-monaco`, `vendor-mermaid`, `vendor-xterm`, `vendor-markdown`, `vendor-ui`
- Heavy libraries (>500KB) in separate chunks for better browser caching
- Each chunk independently cacheable and updated

**5. Chat Pagination & Message Caps**
- Chat history loads 50 messages per page with load-more button (prevents DOM bloat)
- Team activity capped at 500 messages (prevents unbounded growth)

### Benefits
- Faster page load (lazy chunks load on-demand)
- Reduced re-render cycles (useShallow + memo)
- Lower memory footprint (capped message buffers)
- Better caching (vendor chunk stability across versions)

---

## Web browser

PPM runs a Chrome of its own on the host and shows it in a floating window (desktop) or a full-screen
tab (below `md`). Any site works, logins included, because it is a real browser; the viewer only ever
holds pictures. Off until the user answers the "PPM has new features" question (`web-browser-2026-11`,
setting `web_browser.enabled`); Settings → Web Browser holds every switch.

- **Host** (`src/services/web-browser/`): `browser-host.ts` starts the egress guard first, then Chrome
  pointed at it, and counts Chrome as running only once a canary request reached the guard (a machine
  policy that overrides `--proxy-server` would otherwise send pages straight out). One Chrome per
  database (`<ppm dir>/web-browser` or `web-browser.<profile>`), never the user's own profile and never
  the CocCoc profile Playwright MCP drives. CDP goes over `--remote-debugging-pipe` where the runtime can
  pass fd 3/4, and over a DevTools port on 127.0.0.1 on Windows (Bun 1.3.12 cannot); that port is in the
  guard's blocked list. Chrome stops after `idleStopMinutes` with no visible viewer and no AI call
  (`browser-idle.ts`); `chrome.pid.json` lets the next start kill a Chrome a crashed PPM left behind.
- **Egress guard** (`egress/`): a SOCKS5 proxy in its own process (`ppm __web_egress__`). It resolves
  names itself and connects to the address it checked, so DNS rebinding cannot reach what it refused.
  `allowLocalhost` and `allowLan` (both on by default, the user's choice) open this machine and the
  private ranges; PPM's own ports on every address of the machine, the DevTools port, cloud metadata
  addresses, multicast and broadcast are always refused, and so are PPM's own public host names (its
  tunnel, the share host). Inward addresses open only to IP literals and local names (`localhost`, a
  single label, `.local`, `.lan`, `.home.arpa`, `.internal`, `*.ts.net`): a public name answering with
  one is DNS rebinding and is refused as `public-name-inward`, checked on every connection (the user's
  choice, card 4ff0bb9c, over an allow-list). `file:` and other non-http schemes are refused at the
  address bar (`address-bar.ts`).
- **Stream** (`viewer-hub.ts`, `screencast-pacer.ts`): `/ws/web-browser` behind PPM auth (required),
  a one-use nonce, and `allowPublicTunnel` (`tunnel-request-guard.ts`: Cloudflare, Funnel and generic
  proxy headers are public, Tailscale Serve is the tailnet). Pictures are JPEG in binary frames
  (`shared/web-browser-binary-frames.ts`); the viewer acks each one after drawing it and Chrome's next
  frame waits for that (at most two in flight), so a slow link slows the stream instead of
  queueing. Acks to Chrome go out one per interval, timed from the previous ack. The ceiling is the
  picture setting: Auto (the default, `autoFps`) is 30 frames a second; Saver/Balanced/Smooth fix
  `fpsCap`. Chrome drops repaints while it waits for an ack and never resends them, so 120 ms after
  the person's last input the pacer restarts the screencast if Chrome was held since that input,
  which makes Chrome send the page as it is (over 5 Mbit/s with a 93 ms round trip, half the
  keystrokes on a still page used to show only at the caret's next blink, ~660 ms). Acking Chrome at
  once fixed that too but made it encode every repaint (CPU 30 % → 80 % of a core while scrolling).
  While the person scrolls (wheel or finger) over a link that holds the stream back — the pacer
  waiting on the viewer's acks (`screencast-link.ts`) — the pictures are made 0.75 or 0.5 of full
  size (`screencast-scale.ts`), and the settle refresh brings them back to full size; a link that
  keeps up never gets smaller pictures. The last viewer to connect controls; others see "Use here".
- **Input** (`input-bridge.ts`, `use-web-browser-input.ts`): pointer and touch as fractions of the
  picture; typing goes through a hidden textarea so an IME can compose, and arrives as
  `Input.imeSetComposition` / `Input.insertText` — key codes only for keys with no character.
  Ctrl/Cmd+V is never forwarded (it would cancel the `paste` event); copy reads the selection in an
  isolated world.
- **Pages' requests** (`page-features.ts`): dialogs drawn inside the browser frame with the page's
  origin (never PPM's own dialog styling), file choosers fed from `POST /api/web-browser/uploads`,
  popups as tabs, downloads kept in the browser's folder and handed out by one-use ticket as
  `octet-stream` + `CSP: sandbox` so a downloaded page never renders on PPM's origin.
- **Sound** (`audio/`): Chrome runs `--mute-audio`; a script injected before every page taps `<audio>`
  / `<video>` with `captureStream()` and Web Audio by connecting into a `MediaStreamDestination`, and
  sends 24 kHz mono PCM out through a per-run CDP binding. The viewer schedules `AudioBufferSourceNode`s,
  which works on plain-HTTP origins where `AudioDecoder` does not.
- **AI control** (`ai-control/`, `tab-tools-mcp/browser-tools.ts`): nine `browser_*` tools on
  `/api/tab-tools-mcp`, not a CDP endpoint: no cookie or storage reads, no arbitrary script, the guard
  still applies. A chat's first call shows a session-tools card of kind `browser` (once / this chat /
  deny); the window shows which chat acts and "Take back", and the person's own input takes it back too.
  The tools are listed only while the browser and AI control are both on
  (`web-browser/browser-tools-availability.ts`), and a chat lists its tools once, so switching them on
  reaches the next chat; a chat that listed them before they went off is refused with the reason.

## OS File Explorer Window

A floating, OS-skinned window (Windows 11 / macOS Finder chrome, Linux → macOS skin) that browses
the **whole host filesystem** — not just registered project directories — through the widened
`/api/fs` family. This is a deliberate scope change from every other file-facing route in PPM
(project-scoped, path-validated against one repo root): the explorer's authorization boundary is
"the whole disk, behind PPM's existing session auth", not "one project".

### FS scope = auth boundary

Every `/api/fs` route — including `docx-html`, `read`, `raw` — and the database file door
(`/api/db/connections/file/*`) pass through one shared guard chain (`src/services/fs-path-guard.service.ts`) before touching disk:

| Protection | Mechanism |
|---|---|
| PPM-dir shield | `assertNotPpmDir` refuses `getPpmDir()` (config, auth token, credentials) as a source **or** destination of any read or mutation, checked at both the given path and its resolved realpath (defeats a symlink pointed at the PPM dir) |
| Protected roots | `/`, drive roots (`C:\`), `$HOME` and the PPM dir itself refuse delete/rename/move as a source |
| Download tokens | `/api/fs/download/token` issues a single-use, path-bound token; `/api/fs/raw` spends it on first use, rejects replay and any path mismatch |
| Symlink safety | every op `lstat`s the entry itself (never follows to the target) so a link *to* a protected path can itself still be deleted, but nothing can read/write *through* one into the PPM dir |
| SQL injection surface | the database file door (`/api/db/connections/file/*`, a `.db` opened by its path) refuses `ATTACH`/`DETACH` by keyword scan (after stripping comments/string literals) before executing any query, for a file inside a project and one reached by absolute path alike |
| No event-loop blocking | every op is `fs.promises`-based with bounded concurrency and a per-entry timeout — a dead network mount or sleeping USB drive cannot stall unrelated requests, which matters once scope is the whole disk instead of one project |

### API surface

| Method | Path | Purpose |
|---|---|---|
| GET | `/api/system/host` | `HostInfo`: platform, path separator, homedir, drives, known folders, OS-pinned folders (Quick Access / Finder Favorites / GTK+KDE bookmarks), warnings |
| GET | `/api/fs/browse` | Directory listing (existing route, whitelist widened to `/`) |
| GET | `/api/fs/stat` | Single-entry metadata |
| POST | `/api/fs/copy` \| `/move` \| `/rename` \| `/touch` \| `/mkdir` | Mutations, collision (`EEXIST`)/self-nesting (`EINVAL`) reported for the client to resolve |
| DELETE | `/api/fs/delete` \| `/rmdir` | `{permanent?}` — OS trash (Recycle Bin / Trash / gio) by default, permanent on request |
| POST/GET | `/api/fs/download/token` / `/api/fs/raw` | Single-use, path-bound download |
| POST | `/api/fs/locate` | `{ paths, project? }` → where the file browser opens for each path (`dir`, `select`), under `resolveFileBrowserTarget`'s stricter rules (private stores and autofs roots refused, each disk call on a deadline). Used by `/files?path=` links and by the paths in a rendered AI answer, which become links only once checked |

**Reaching a folder by path.** On desktop the toolbar's pencil turns the breadcrumb into a path
field; on a phone tapping the sheet's title does the same, with the path as a row of chips under
it. Both go through `use-typed-path.ts` (`/api/fs/stat`, the user's own rules): a file opens its
folder with the file selected, a link is followed, a relative path is read from the folder on
screen, and a bad path is answered in plain words. Two pinned places sharing a name say where each
sits (`place-labels.ts`). From outside the window: `/files?path=…`, the Assistant's
`ui_open_file_browser`, `open_file` on a folder, and a folder or file path in an AI answer.
| GET/POST | `/api/db/connections/file/*?path=&project=` | A `.db` opened from a file tree or the editor — the saved-connection routes under the id `file`, the file named and checked on every request. A path relative to `project` must stay inside it; an absolute one returns at most 1,000 rows of typed SQL; the PPM dir is refused, symlinks followed (`src/services/database/file-database.ts`) |

`host-info.service.ts` orchestrates three OS-specific provider sets (`src/services/host-info/`)
behind a 60s cache with in-flight de-duplication (concurrent `?refresh=true` calls share one
rebuild rather than spawning N PowerShell/plutil/findmnt processes).

### Floating window layer

`src/web/components/floating-window/` — a content-agnostic window manager (zustand store):
drag/8-handle-resize gestures write geometry straight to the DOM element (no React re-render per
pointermove), committing to the store only on gesture end; rect + open windows persist to
`localStorage["ppm-windows"]`, restored once per app load and re-clamped to the current viewport.

Windows render in a portal at **z-30..38** (`30 + rank`, capped at an 8-window dense-rank limit) —
below the app's existing `z-40` click-away backdrops and `z-50` Radix layers, so command palette,
dropdowns and dialogs always stay reachable above any number of open explorer windows. Below the
`md` breakpoint the layer never mounts at all; `src/web/components/os-explorer/mobile/` renders the
same `ExplorerBody` component inside a full-screen bottom sheet instead (`variant="sheet"`).
Drag and resize share a `gestureAbandoned()` guard (`use-window-gesture-context.ts`) for the
pointer-up that still arrives after a mid-gesture window close (e.g. dragging by a titlebar button
that closes the frame).

**One chrome, every kind.** `WindowSkinChrome` (`window-skin-chrome.tsx`) is the titlebar every
window kind — explorer, agent-session, system monitor, detached tab — renders: it resolves
the active OS skin via `useExplorerSkin()` (Settings override, else host platform; Linux → macOS)
and delegates to that skin's `WindowsWindowChrome` / `MacosWindowChrome`
(`src/web/components/os-explorer/skins/`), scoped entirely through `[data-skin="windows"|"macos"]`
CSS variables layered over PPM's existing semantic theme tokens — no second color table. The
Windows skin's folder glyph draws only for `kind === "explorer"`; every other kind gets the bare
titlebar. The macOS skin boxes the title between the traffic lights and the PiP button as a flex
child (so a long title truncates instead of overlapping either), and puts the PiP button at the
titlebar's right end; the Windows skin puts it left of minimize.

**States and the status-bar dock.** A window is `normal`, `maximized`, `snapped` (full height,
the right 55% of the layer: the titlebar's snap button, or dragging the window's right edge 40px past
the layer's, which shows a dashed preview first) or `minimized`. Only a `normal` window is dragged
or resized by hand; double-clicking the titlebar toggles maximize. Minimizing takes the window off
screen entirely (`hidden`, never unmounted, so a canvas or terminal keeps its state) and remembers
what to come back as (`restoreTo`); `focus()` brings a minimized window back, so every opener that
"focuses the existing window" also restores it. The layer stops above the 26px status bar, which
holds the window dock (`window-dock.tsx`): one chip per window in open order (`opened`), tinted with
a long accent bar in front, a short bar behind, dimmed when minimized, with a pulsing dot while an AI
turn runs in it (`use-window-meta.ts`, which also feeds the titlebar's tile, subtitle and "Working"
marker). Clicking the chip in front minimizes it, any other comes forward. Squeezed, chips drop
their titles (the front one last), then fold into `+N` (`planDock`, `window-dock-layout.ts`); `+N`
or a right-click on the dock opens the list of every window (`window-dock-list.tsx`: search, close,
Minimize all). Closing goes through `closeWindow` (`close-window.ts`) everywhere; Escape on the
titlebar skips a window whose closing would close its content (a design), since Escape is also a
canvas's "deselect". A press anywhere in a window raises it through a native capture listener,
because a tab-host window's content is the tab pool's React tree, not the frame's.

**PiP is a capability of the frame, not of one kind.** `useWindowBodyElement`
(`use-window-body-element.ts`) creates the single DOM element `FloatingWindow` portals a window's
content into and publishes it as that window's PiP slot (`window-pip-registry.ts`, keyed by window
id). `PipCaptionButton` (`pip/pip-caption-button.tsx`), rendered by both skins, moves that slot into
a `documentPictureInPicture` window and back; it is absent (not disabled) where the API is
unsupported. `WindowPipPlaceholder` (`window-pip-placeholder.tsx`) takes the body's place in the
frame while it plays in PiP, with a ≥44px "Bring back" control. The mechanics below (attach/detach,
style mirroring, key forwarding, resize signalling) apply to whichever window kind currently owns
the slot — a tab-host window is only the one kind whose body is itself a portal target for another
component (`TabPool`).

**Agent session windows.** `agent-session` (renamed from `team-member` — it now also covers a
card with no teammate handle at all) streams one agent's or teammate's transcript live; see
[Agent session transcripts](ai-chat-and-providers.md#agent-session-transcripts) for the hub behind
it. It spawns a portrait 9:16 rect pinned to the top-right (`portraitSpawnRect`,
`window-geometry.ts`) instead of the landscape cascade every other kind uses — a step list reads
top-to-bottom, so portrait wastes less of the window on line wrapping — and cascades the same way
once more than one is open. Opening a session already showing in a window focuses that window
instead of spawning a duplicate; at the window cap, the oldest `agent-session` window is closed to
make room instead of leaving the request refused or evicting some unrelated window still in use,
and the open is refused only when no `agent-session` window exists to close. Its body is never
restored on reload (see Persistence below).

#### Tab-host windows (detaching a tab into its own window)

- **Off-grid panel.** Detaching creates `` `__win__:${windowId}` `` (`windowPanelId()`,
  `stores/panel-utils.ts`) — same treatment as `__dock__`: lives in `panels`, never in `grid`, so no
  grid math (rows/columns/split) sees it. `stores/window-panel-actions.ts` is the only writer of
  these panels and enforces the paired invariant: `focusedPanelId` never points at one (it would
  send the next `openTab()` with no explicit panel into a window). `popOutTab`/`redockFromWindow`
  create and destroy the panel and its window together; every close path (titlebar ×, keyboard,
  reconcile) routes through `redockFromWindow`, which re-docks to the origin panel if it is still in
  the grid, else the focused grid panel, else the first grid panel. The exception is a window
  opened with `closeTabsOnClose` (a design opened from the sidebar): there `closeWindow` closes its
  tabs, and the last one closing takes the window with it (`syncWindowPanel`). Every tab type pops
  out except those that own a window kind of their own (`NON_POPPABLE_TAB_TYPES`), and a design
  never goes into PiP (`NON_PIP_TAB_TYPES`).
- **Straight to PiP.** The tab context menu offers a second route (`open-tab-in-pip.ts`): pop out,
  then adopt the new window's body into a PiP window in the same gesture. The window is real — PiP
  can only adopt an element already in the page, and it needs a home to restore into — but it is
  marked pip-only (`markPipOnlyWindow`, `window-pip-registry.ts`), which makes the frame render it
  `hidden` (never unmounted: the body must stay connected for the restore) and makes closing PiP
  close the window, so the tab lands back in its strip. The one await between the two steps is a
  React commit — the frame's layout effect publishes the body element (`whenWindowSlot`) — which
  leaves the click's transient activation intact for `requestWindow()`.
- **No-remount move.** `TabPool` (`components/layout/tab-pool.tsx`) mounts every tab once into a
  wrapper `div[data-tab-pool-id]` created imperatively in `ReparentingTab`
  (`components/layout/reparenting-tab.tsx`) and rendered into it via `createPortal` — React attaches
  its listeners to the wrapper itself, so they keep firing after the node moves, including into
  another document. A `useLayoutEffect` with no deps calls `appendChild` to move the wrapper into
  whichever element last registered for the tab's panel id (`slotRegistry`,
  `components/layout/tab-pool-registry.ts`); `TabHostWindowContent`'s slot `div` is always mounted
  (never swapped for a placeholder), because it may currently be living inside the PiP document.
- **Persistence.** Window panels persist to their own global `localStorage["ppm-window-panels"]`
  key (`stores/window-panel-persistence.ts`), separate from the per-project `ppm-panels-*` blob and
  not synced to the server — the same limitation window geometry (`ppm-windows`) already has.
  `WINDOW_KINDS` (`window-store-types.ts`) is the single list both the window store and
  `window-persistence.ts` filter against; `agent-session` is excluded from restore because its
  body streams a live subagent session that cannot survive a reload.
- **Reconcile.** The two halves persist separately, so a reload can restore one without the other.
  `reconcileTabHostWindows` (`stores/window-panel-reconcile.ts`), run once per project via
  `useWindowPanelReconcile()` after the window layer restores, and unconditionally below `md` (the
  window layer never mounts there): a panel whose window is gone comes back to the grid; a window
  with no panel behind it closes.
- **PiP host.** `attachPipHost`/`isDocumentPipSupported` (`floating-window/pip/pip-host.ts`,
  `pip-support.ts`) move a window's *slot* element — never a tab's own wrapper — into a
  `documentPictureInPicture` window, one at a time per page. `pagehide` triggers a synchronous
  restore (no `await` between it and the DOM move) so a closing PiP document never strips listeners
  off a still-live terminal. `pip-style-copy.ts` mirrors stylesheets + `adoptedStyleSheets` once and
  `<html>` class/inline theme CSS vars + `<body>` class **and inline style** on every theme change
  (the page background is an inline `background: var(--bg)` on `<body>` in `index.html`, not a
  class), plus a MutationObserver for Vite HMR-injected `<style>` tags. `pip-key-forward.ts`
  re-dispatches keydown/keyup from the PiP window onto the main window for app-level shortcuts,
  skipping targets that own their own input (`input`, `.monaco-editor`, `.xterm-helper-textarea`,
  etc.). `pip-resize-signal.ts` dispatches a non-bubbling `ppm:host-resize` CustomEvent on each
  `[data-tab-pool-id]` wrapper inside the slot (on attach, every PiP `resize`, and on detach); the
  terminal and editors subscribe via `onHostResize` and re-fit, because main-window
  `ResizeObserver`s are late or silent for a PiP-driven size.
- **Radix portals in PiP.** `PortalContainerProvider` (`components/ui/portal-container-context.tsx`)
  is mounted inside `ReparentingTab` around each tab's content, fed the PiP document's `body` while
  that tab's window is in PiP (`usePipPortalContainer`, `window-pip-registry.ts`) — so a tab's own
  dropdowns/tooltips/dialogs render inside the PiP document instead of opening unreachably in the
  main window. `undefined` (document default) while docked.
- **Known limitations** (see the comment block atop `pip/pip-caption-button.tsx`): sonner toasts
  always render in the main window (one app-root toaster); `useIsMobile()`/Tailwind `md:` read the
  main window's viewport, not the PiP window's; `onSelect`/`selectionchange` degrades for PiP
  content; the terminal's reconnect check reads the main document's visibility; Monaco keybindings
  (Ctrl+Z, Ctrl+F, …) don't fire while the editor sits in PiP (typing still reaches the buffer); a
  tab-host window's titlebar keeps the tab title captured at pop-out time.
- **Mobile.** Pop-out and PiP are hidden entirely below `md` (`useIsMobile()`) — never a scaled-down
  window.

### Selected editor code as chat context

`editor-selection-context.tsx` draws nothing. It registers a code-action provider for every
language (`"*"`) that answers only for its own editor's model and, when the selection holds
non-whitespace text, offers Add to current chat and Add to new chat. Monaco draws the lightbulb and
the menu, so the two actions sit beside whatever a language server offers — under "More Actions…",
Monaco's group for an action with no kind — and Ctrl+. reaches them too. Where the bulb goes is
Monaco's decision: on the line at column 1 when its indentation has room, else on an empty or
indented neighbouring line, else in the glyph margin left of the line numbers. Standalone Monaco
turns the glyph margin off (`editor.api2.js`), and the gutter bulb is then drawn nowhere, which is
why `code-editor.tsx` sets `glyphMargin: true`.

That margin is one line height per glyph lane in use, so with the bulb as the only glyph it is a
single 19px lane and the bulb fills it flush against the editor's edge. `monaco-lightbulb-gutter.ts`
holds a second lane open with two empty glyph-margin widgets on line 1 (the width follows the line
using the most lanes), and `globals.css` moves the bulb to the middle of the two. Moving it with CSS
alone does not work: Monaco hit-tests the gutter by x, so a bulb drawn over the line-number column
opens its menu and the same click selects that whole line, replacing the selection. Three details
are load-bearing. The widgets sit at zIndex -1, because Monaco draws one glyph per lane and line,
highest first, widgets winning ties — at 0 the left one hides the bulb on line 1. They are widgets,
not `persistLane` decorations: a glyph decoration on the bulb's line makes Monaco give up the gutter
and draw the bulb over the text. And `lineNumbersMinChars: 3` gives back the width of the extra lane,
so the code starts where it did.

The action's arguments are a snapshot taken when the bulb is shown: file path, line range and the
model's text in that range, unsaved edits included. Markdown fences are sized past the longest
backtick run. Every mounted editor registers the same command id (`ppm.selection.addToChat`);
Monaco's registry stacks registrations, so closing one editor leaves the command to the others.
`sendToChat` adds the snapshot to the last selected chat of the file's project as an attachment
without replacing its draft (never to another project's chat: with none of its own open, it opens
one), or opens a new chat with a context chip. Lazy-mounted chats receive `pendingContexts` in tab
metadata; their composer consumes those once without replacing the existing draft. Neither action
sends a turn.

Monaco's own rules apply: the bulb waits for every code-action provider, so a slow language server
delays it; any provider registering resets it until the cursor moves; and code actions are off in a
read-only editor, so a database-cell preview has no bulb.

### Fix with AI and Explain with AI on editor problems

`editor-fix-with-ai.tsx` is built the same way: a code-action provider for `"*"` that answers only
for its own editor's model and draws nothing. Monaco hands every provider the markers touching the
range it asks about (`context.markers`); when one of them is an error or a warning, the provider
offers two quick fixes, Fix with AI and Explain with AI, both flagged `isAI`. That flag is all
Monaco needs for the rest:

- a sparkle beside each in its menu, under Quick Fix after the language server's own fixes
  (Monaco sorts AI actions last, and keeps the provider's order among them);
- the first AI action as a one-click link in the problem's hover. Monaco shows one there, which is
  why Fix is listed before Explain, and asks providers for quick fixes only — hence
  `kind: "quickfix"` rather than no kind;
- a sparkle for the bulb: `lightbulbSparkle` beside other fixes, `sparkleFilled` when every fix on
  offer is AI. Monaco runs a *lone* AI action straight from the bulb instead of opening its menu;
  with Explain beside Fix there is never a lone one, so the bulb always opens the menu, as VS Code's
  does with Copilot's pair. Dropping either action brings that auto-run back.

The requests are a snapshot taken when the actions are offered: each problem as
`line:column severity: message source(code)` in file order, then the model's text from three lines
above the first to three below the last, under "Fix this problem in …:" or "Explain this problem in
…, without changing any files:" — said outright because the chat it lands in may edit files. Both
go through one command (`ppm.problems.askAi`) carrying the text, to a new chat, sent from there
(`sendToChat({ newTab, autoSend })`). The new tab has not rendered when the command runs, so
`sendOnceMounted` keeps addressing it until its composer acks — idle and empty, the composer sends
the text itself — and leaves the text as the draft after 10 s, so a slow first load costs a
keypress rather than the request.

Markers come from the language server (`ppm-lsp`) and from Monaco's own JSON and CSS validators.
Monaco's TypeScript diagnostics are always off (`monaco-builtin-typescript.ts`), so a TypeScript
file has problems to fix only with LSP on. The LSP code-action request carries the server's own
diagnostics for the range (`LspDocument.diagnostics`, as published, `data` included): servers find
their fixes from that list, and typescript-language-server answers an empty one with none.
