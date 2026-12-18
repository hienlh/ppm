# Changelog

## [0.27.4] - 2026-12-19

### Fixed

- **PPM offers a new version only when this machine can install it** (npm, bun and binary installs). Windows and Linux arm64 are not told about 0.28 until it has a build for them, and `ppm upgrade --check` says why nothing is offered instead of looping on a failed upgrade.
- **An upgrade that installs nothing is reported as failed** ("Install skipped") instead of restarting into the same version and offering it again. On 0.27.2 or older, upgrade to 0.27.4 before 0.28.

## [0.27.3] - 2026-12-11

### Fixed

- **Upgrade works on a machine where npm installed PPM**: it used to install with bun beside the running copy, so PPM restarted on the old version. Install 0.27.3 itself by hand once: `npm i -g @hienlh/ppm@0.27.3`.
- **PPM no longer hangs while restarting for an upgrade** when the new version leaves out a file the old one still loads (seen when moving to 0.28).
- **A failed upgrade says why**: the end of npm's or bun's output, and what to run by hand when PPM may not write to the install folder.

## [0.27.2] - 2026-12-10

### Fixed

- **PPM starts on Windows when the user folder has a space or a non-English character** (such as "Games Room", "Hiền" or "O’Brien") instead of failing with `Module not found "C:\Users\Games"` or never starting at logon. If autostart was turned on before this fix, run `ppm autostart enable` once after upgrading.
- **`ppm autostart enable` works over SSH on a Windows PC that is not on a domain**, instead of schtasks refusing it with "No mapping between account names and security IDs".
- **The install scripts check the download against the release's SHA256SUMS** (`install.ps1` and `install.sh`), and install nothing when it does not match.
- **`ppm start` no longer downloads cloudflared when the public tunnel is switched off.**

## [0.27.1] - 2026-12-10

### Fixed

- **A chat answers its own background command when it finishes**, even through an expired sign-in: PPM no longer re-sends your earlier, already-answered message, and no longer frees the chat as idle in the middle of that answer.
- **After a crash a chat resumes the turn it was in**, a brand-new chat's first turn included, instead of failing with "Session ID already in use".

## [0.27.0] - 2026-12-09

### Added

- **Update channels**: choose Stable or Beta per machine in Settings → General; beta machines get a one-line note for each beta.
- **A chat left quiet for 10 minutes frees its memory**, and a chat can wait for memory (`memory_wait`) without holding its CLI.
- **The PPM Assistant opens as a side panel on the right** (Ctrl+J), and can be moved into an editor group.
- **Rewind code to a message**, with a preview, Undo, and rewind-and-fork.
- **Suggested next message** (off by default; asked on the new-features screen): grey text that Tab or → takes, a chip on a phone, a button on Telegram; one Claude Haiku call per answer, capped at $0.50 a day.
- **Pin tabs and close tabs in bulk**, as in VS Code.
- **Remote Desktop reaches the sign-in screen, the lock screen, administrator prompts and Ctrl+Alt+Del (Windows, beta)** through an optional Console Host service an administrator installs; it acts only with your own account's rights, and each device is approved once with a passkey.
- **A Console Host session brings H.264 video, sound, display switching, a privacy mode, a text clipboard, Send file / Get copied files, Restart and a Lock button**; Settings → Remote Desktop and `ppm console-host status|off` show and stop the service.
- **Over the relay a Console Host session has full rights**; the viewer's menu shows a relay code and this device's passkey id, and a refused action explains why with **Open over Tailscale**.
- **Add a device to the Console Host from one already enrolled**, with a QR link that fills in the code; the service lists and removes single passkeys, and `update.ps1 -Relay|-Ui` changes it without reinstalling.
- **Remote Desktop offers to bring your session back when an RDP connection took it**, and locks it again when you leave.
- **Remote Desktop can open in a separate browser window**, and Use desktop / touch controls switches the viewer by hand, remembered per device.
- **Voice replies**: Listen on every answer, Auto-listen (off by default), with the engine installed from Settings → Voice.
- **Voice messages are transcribed in the language you speak** (new Language setting; existing installs keep Vietnamese).
- **Card files open in PPM**: Markdown rendered, code coloured, in a tab or a floating window, with Download kept.
- **The PPM Assistant knows which cards you answered** (`card_lookup`), and cards show your reply above the manager's answer.
- **Telegram**: the Assistant's bot takes documents up to 20 MB, a card press is confirmed with "You chose: …", a card's files arrive grouped, and "Bring the card down here" moves a card to the bottom.
- **The Schedules window opens each run where it happened in its chat.**
- **The page offers a reload when the server runs a newer PPM.**
- **`ppm upgrade --from-local <checkout>`** installs a build of a local checkout, with a rollback to the release.
- **Logs name lines from the native apps** ("PPM app·Android", "PPM app·Mac").

### Changed

- **A new install is asked nothing about new features**; an upgrade answers all open ones on one screen, and the guided tour only asks what you want to do.
- **A script schedule proposal no longer holds the chat's turn**; it waits as a card for up to a day.
- **A real message withdraws a PPM card the chat is waiting on**, a message held behind your card tells its sender why, and an unanswered card reminds you at 20 minutes and at an hour.
- **The touch Remote Desktop toolbar uses the app's button sizes** and scrolls sideways when it is too wide.

### Fixed

- **PPM keeps to one instance per database**: two starts after a reboot no longer fight over the public port, and each Telegram update runs once.
- **Remote Desktop keeps the session through UAC, the lock screen and the sign-in screen**, and the picture comes back by itself.
- **A foldable opened flat (Galaxy Z Fold) can control Remote Desktop**, and a fold keeps the session.
- **Nothing of PPM's covers the Remote Desktop page**, and keys typed into it stay with the machine.
- **Remote Desktop no longer starts ffmpeg twice**, and waiting at the enrol screen no longer ends in "The connection closed".
- **The Console Host installer accepts the signed viewer package.**
- **Telegram sends Ogg, FLAC and WAV card files as documents** instead of an audio group Telegram refused, and the card desk lists every waiting card.
- **PPM's token is compared in constant time** on every HTTP request and socket.
- **A project folder that is not a git repository** no longer fills the log with errors, and PPM stops polling it.
- **Scrolling up fast through older chat pages** no longer jumps back or freezes.
- **The chat's context meter shows the last call's context**, and long approval cards stay answerable.
- **The phone message box starts at two lines and grows.**
- **The memory guard holds `tsc` started with node options.**
- **Manager chats' tool calls fail less**: card drafts and `supersedes` are read as text, and tasks understand the usual ways of naming you.
- **Schedules**: a long last-run error stays in its column, and a recovered script schedule stops showing as failed.
- **Recent projects** keep every device's newest open time.
- **On Linux, a file a shell command moves into place** shows in the session review.
- **Antigravity rules are shared from every folder agy reads them from.**
- **"Do you have a domain on Cloudflare?" is asked only while a public link runs.**
- **An extension can no longer take the name `ppm console-host`.**

## [0.27.0-beta.4] - 2026-12-07

### Added

- **Listen on every answer** once the speech engine is installed in Settings → Voice: the answer is read aloud on the host and plays sentence by sentence as it is read, so the first words come in about two seconds; a second press stops it, and one reply plays at a time.
- **Auto-listen** (off by default) reads the answer to a voice message by itself, in the tab that spoke and as a silent Telegram voice note under the answer; "After every message" extends it to typed messages.
- **Settings → Voice installs the voice reply engine** (sherpa-onnx with the Supertonic 3 voice, downloaded only after you accept its license) and sets the voice, speed and quality; on Linux it names `bzip2` when the host lacks it.
- **The PPM Assistant's Telegram bot takes files sent as documents** (PDF, DOCX and others, up to 20 MB), and the chat it reached may read that one file without a permission card.
- **A device already enrolled through PPM can let another device into the Console Host** (Windows, beta): the code panel issues enrolment codes on the relay too, after a fresh fingerprint scan, at most three per session.
- **Enrolment codes come with a QR link** that opens the right page with the code filled in (`enroll-code`, the installer and the code panel).
- **Use desktop controls / Use touch controls** in Remote Desktop switches the viewer by hand, and that choice and the Touch/Mouse toggle are remembered per device.
- **The page offers a reload when the server runs a newer PPM** than the one it loaded.

### Changed

- **A new install is asked nothing about new features**: each starts at its recommended setting and shows as NEW in Settings → Tools. An upgrade answers every open feature on one screen (Turn on recommended, Save choices, or Later) instead of one step per feature.
- **The guided tour no longer asks how familiar you are with PPM**; it asks only what you want to do.
- **Voice messages are transcribed in the language you speak**: a new Language setting in Settings → Voice starts on auto for a new install, and an existing install keeps Vietnamese.
- **A script schedule proposal no longer holds the chat's turn**: it waits up to a day as a card above the composer, in the PPM Assistant and on Telegram (where it says it can be allowed only in PPM), and the chat goes on meanwhile.
- **A real message withdraws a PPM card the chat is waiting on**: a message from the PPM Assistant, another chat or your own words from Telegram settles the card as not allowed and the AI asks again after reading it. PPM's own news, schedules and digests never withdraw a card, and neither does a provider's own approval or question.
- **A message held behind a card only you can answer tells its sender why**, and an unanswered card reminds you again at 20 minutes and at an hour.
- **A card's files reach Telegram grouped**: audio plays in place with one tap, other files come as documents byte for byte, and a full-page design screenshot comes as a document so its text stays readable.
- **The touch Remote Desktop toolbar uses the app's button sizes** (28 px text buttons, 24 px icon buttons, smaller on a phone) and scrolls sideways when a multi-display host makes it too wide.

### Fixed

- **Remote Desktop keeps the session through a UAC prompt, the lock screen or the sign-in screen**: a panel says what is on the PC and the picture comes back by itself, instead of ending on ffmpeg's "Output file does not contain any stream".
- **Remote Desktop no longer starts ffmpeg twice** when it connects with a pinned quality.
- **A foldable opened flat (Galaxy Z Fold) can control Remote Desktop**: the touch viewer is chosen by the main pointer rather than the screen width, and a fold keeps the session.
- **The Console Host installer accepts the signed viewer package** (`install.ps1`, `update.ps1 -Ui`), which it refused since beta.2 because of the signature file beside the manifest.
- **"Do you have a domain on Cloudflare?" is asked only while a public link runs**, and never over the guided tour.
- **The Telegram card desk lists every waiting card**, including one held for quiet hours and one made while no chat was connected.

## [0.27.0-beta.3] - 2026-12-04

### Added

- **Code for PPM (relay)** in the Remote Desktop viewer's settings menu (the More panel on a phone): on a direct session it shows a relay code, when it stops working, and a Copy button.
- **When the machine refuses something that needs its full rights** (an administrator prompt, the lock or sign-in screen, Ctrl+Alt+Del, privacy mode), a panel says why and links to **Open over Tailscale** and **Get Tailscale**; an administrator window adds "Or close the admin window".
- **The relay viewer offers the service's own page over Tailscale** when the relay refuses something.
- **A Lock button in the viewer** (desktop and phone) locks the machine, since Windows ignores a sent Win+L.
- **The viewer's menus show "This device's passkey"**, the short id the machine's passkey list and log use.
- **The Console Host service lists and removes single passkeys** (`ppm-console-host.exe passkeys`, `remove-passkey <id>`, as administrator); each new passkey is logged with its device name, and the service's status counts passkeys per connection path.
- **`update.ps1 -Relay on|off` and `update.ps1 -Ui <folder>`** turn the relay on or off and update the viewer page without reinstalling, so passkeys are kept.

### Changed

- **A relay session has the machine's full rights**: UAC, the lock screen and Ctrl+Alt+Del work with nothing dimmed. Only a session the service caps dims Control and privacy mode, with a note saying what can be done there.
- **Ctrl+Alt+Del works from the normal desktop too**, where Windows shows its security screen as for the real keys.
- **Files copied on the machine and Restart are buttons on PPM's strip** instead of a "..." menu, and their outcome is shown on the strip or in the dialog.
- **A device with no relay pin is not offered a scan on the relay**, so a scan that could only fail no longer counts toward locking it.

### Fixed

- **Nothing of PPM's covers the Remote Desktop page any more**, so its click guard no longer holds clicks because of PPM: toasts move to a corner clear of it, tooltips over it are hidden, the Remote Desktop window stays above other windows with its resize edges outside its border, and on a phone the BETA ribbon and device badge give way to the full-screen sheet.
- **Keys typed into a Remote Desktop viewer stay with the machine**: Ctrl+N no longer opens an editor tab in PPM, and digits no longer tag the current chat.
- **Waiting at the enrol screen no longer ends in "The connection closed"**, and a scan after a long wait opens the session in one tap.
- **When nobody is signed in at the machine's screen** (for example an RDP connection took the session), the relay viewer says so instead of speaking of a different user.
- **The click guard's "covered" notice says how to fix it** (close or move the window, menu or badge over Remote Desktop), and a viewer moved partly off screen is reported correctly.
- **On a phone, the note beside Control wraps** instead of running under the file buttons.
- **The tour counts "Open AI chat" as done only once the chat has loaded its settings**, so a failed load followed by Retry no longer skips the step.
- **On Linux, a file a shell command moves into place** (`mv`, `git mv`) now shows in the session review.
- **An extension can no longer take the name `ppm console-host`** for a CLI alias of its own.
- **The PPM Assistant says why it does not change Settings → Web Browser** instead of knowing nothing about it.

## [0.27.0-beta.2] - 2026-12-02

### Added

- **Remote Desktop reaches the sign-in screen, the lock screen, administrator prompts and Ctrl+Alt+Del over Tailscale (Windows, beta)** through an optional service an administrator installs.
- **Through PPM the service acts only with your own account's rights**, and each device is approved once with a passkey.
- **The service brings H.264 video, the machine's sound, display switching, a privacy mode that blacks out its screen, a text clipboard, Send file / Get copied files and Restart this machine.**
- **Settings → Remote Desktop shows the service and can switch it off**, as do `ppm console-host status` and `ppm console-host off`.
- **The PPM Assistant knows which cards you answered**: each choice, OK, Allow or Deny on a tool card and dismissed card, newest first, and `card_lookup` shows one card whole.
- **Telegram says plainly what a card press did**: a check mark beside the choice and a "You chose: …" line with where and when.

### Fixed

- **PPM's token is compared in constant time** on every HTTP request and socket.
- **A project that shows titles only on Telegram keeps its choices and drafts out of the Assistant's answered cards** whenever its session is linked to Telegram.
- **The Remote Desktop phone sheet always has a close button**, also before a session opens and clear of the BETA ribbon.

## [0.27.0-beta.1] - 2026-12-01

- **Update channels and lighter idle chats**: choose Stable or Beta in Settings → General, and a chat left quiet for 10 minutes now frees its memory.

## [0.26.52] - 2026-12-01

### Changed

- **Bypass asks for nothing again**, as before 0.26.50; the always-ask limits apply in Bypass only if you turn on the new "Always-ask limits also in Bypass" switch (off by default).

### Fixed

- **Smart runs read-only shell commands without a card**, long PowerShell pipelines, `Select-String`, git and `gh` reads included; read-only commands also run unasked in Ask mode.
- **Fewer false always-ask cards**: deleting a scratch or temp folder the command made, a test home under temp, directory listings, GitHub reads and PR or issue comments posted through `gh api` no longer ask; a project that lives under temp is still protected.
- **Smart's judge answers faster**: it stays warm with thinking off, reads who sent the request, and a command that would only read no longer gets a card just because the judge timed out.

## [0.26.51] - 2026-11-30

### Fixed

- **No approval card for a chat replying to the session that asked it**, one waiting on its answer, or one that messaged it in the last day; new work to an unrelated session with more rights still asks.
- **In a project where you allowed Bypass, chats the PPM Assistant or the manager chat opens start in Bypass** unless the project names a mode for new chats.
- **Fewer false Smart cards**: words like `reply_count` no longer read as sending a message, SendMessage to the chat's own agents runs like Agent, and the judge gets 45 s instead of 20 s before falling back to a card.

## [0.26.50] - 2026-11-30

### Added

- **Smart mode** (formerly Edit automatically): reads and edits inside the project run at once, and other calls go to a small judge (Claude Haiku on your account) that allows them or shows the card.
- **Some calls always ask, in every mode including Bypass**: messages to people, production, hard-to-recover deletes, money, secrets, and anything that changes what an AI may do. Each such card says which limit it hit.
- **Opening a PR and commenting on a PR or issue run in Smart without asking**; every other message to people still asks.
- **A call the judge allowed carries an AI-approved mark** under its tool card, with the reason. The mark survives a reload and shows on other devices.
- **Per-project Permissions** (project menu): the mode new chats start in, Bypass approved once per project with a Revoke button, the judge's strictness (strict, balanced, relaxed), and the project's production words and hosts.
- **A chat created by another chat takes the higher of its creator's mode and the project's mode.**
- **`session_set_mode` and `ppm chat mode` change one chat's mode.** Lowering applies at once; raising waits on a card only you can answer.
- **Codex chats follow the same rules**: your own Codex MCP servers ask through PPM, and a chat whose MCP config Codex cannot report is refused rather than run unasked.
- **PPM asks once whether to move your Ask chats to Smart** and make Smart the default, with Allow & remember on. New installs start in Smart.

### Fixed

- **Edit automatically no longer asks before every Edit and Write** inside the project.
- **Grep and Glob stay available in every chat**, the PPM Assistant and design chats included.

## [0.26.49] - 2026-11-30

### Added

- **"AI rule changes wait for my approval"** in Settings → PPM Assistant → Manager chats, on by default: every AI change to rules, the manager's own rules file included, waits on a card in PPM and on Telegram.
- **With it off, an AI's rule change applies at once and a note says so**, with Restore this version in the layer's history; only a new duty line in rules other chats read still waits.
- **Team chats create and change agents at once**, followed by a Team changed note naming who did it and each field before and after; `org_member_update` can also archive an agent.
- **The agent chart folds each node's child chats behind one pill**, the phone gets a floating Add agent button, and the manager chat can be given a title and icon.
- **`/team` on Telegram links each agent to its chat in PPM.**
- **The project rules layer holds 16 KB**, as `.ppm/manager.md` did before.

### Fixed

- **A rules card shows a long held change whole and is decided on the card**, instead of a Review in Settings button that opened the wrong tab.
- **A rules card closes in PPM and on Telegram once its change is no longer held** (replaced, approved, reverted or edited).
- **Rule diffs on cards read as a review**: the + or − sits in its own gutter, so a rule starting with a dash no longer looks added.
- **`org_overview` hides title-only projects' details only when the answer goes to Telegram.**
- **Manager chats settings buttons take the standard height.**

## [0.26.48] - 2026-11-29

### Added

- **Agent team chart (off by default; PPM asks once whether to turn it on)**: give a chat a lasting role with a title, an icon and someone it reports to, and see every project's agents, departments and the chats they started in one chart.
- **The chart opens from the rail, the phone drawer's Team tile or the palette**: a window on desktop with zoom, pan and drag-to-change-superior, a level-by-level list on a phone.
- **Add agent** makes a new chat or takes an existing one; **Turn into agent** is in a chat's menu, and agents carry an Agent badge and their own icon in chat lists and tabs.
- **Layered rules**: global, project, department and agent layers merge into the rules a chat receives, with a Rules screen showing the merged text, an editor, held changes and history per layer.
- **Each project's manager rules are copied into its project layer** on upgrade and stay in step with the manager rules dialog.
- **Agents can propose rules for their own layers**: a cautious line applies at once and is marked as AI-added; anything else waits for your approval.
- **Team chats can create and change agents** through `create_session` with a role and `org_member_update`, and every such change asks on a card that also reaches Telegram.
- **The PPM Assistant can read the whole team** with `org_overview`.
- **`/team` on Telegram**: a read-only, paged list of the agent team with a filter and each agent's card.

## [0.26.47] - 2026-11-28

### Added

- **Manager reports can carry files**: the card lists them with Open and Download, a PPM page plays a video full screen, and Telegram gets each file as a document (a video over 50 MB is compressed first).
- **Files on cards are limited to the manager's project and folders you list** in Settings → PPM Assistant → Manager chats; private folders, `.env` files and keys are refused.
- **Original / Smooth for card videos and the File Explorer**: Smooth is a lighter ~4 Mbit/s copy for slow links, remembered per device; Download still gives the original.

### Fixed

- **The File Explorer plays videos in the browser's own player**, so a tap no longer toggles play and full screen works on iPhone.
- **On a phone, opening a file from the explorer closes the explorer sheet** instead of playing behind it.
- **The pinned "Waiting for you" list on Telegram keeps up with the cards**: an answered card leaves within about a second and a new one shows within 5 s.

## [0.26.46] - 2026-11-28

### Fixed

- **Typing in Remote Desktop on a phone reaches the host as you type**, in order, with Backspace, Enter and the key bar buttons no longer lost.
- **Zoomed in on a phone, the view follows the cursor** when it nears the edge, as in TeamViewer and Windows App.

## [0.26.45] - 2026-11-28

### Added

- **Right-click in Remote Desktop on a phone by holding a finger for half a second**, as in Windows App, or with a Right click button above the toolbar; a ring shows where it landed.
- **Drag and drop in mouse mode**: tap, then touch again and drag, to move files and windows or select text.
- **F1-F12, Alt+F4, Print Screen and Ctrl+Shift+Esc on the phone key bar**, behind a new Fn key.
- **A Pointer size choice (Small, Medium, Large)** for the phone's virtual cursor, under More.

### Fixed

- **A two-finger right-click in mouse mode clicks at the cursor**, not between the fingers.
- **A manager's morning digest answer written as plain text is refused with a hint** instead of showing that project empty on the digest card.

## [0.26.44] - 2026-11-27

### Fixed

- **An OK on a card PPM raised itself reaches the manager chat with what the card said**: on "handed-off tasks need a look", it sends the findings to the manager even when the wake budget would refuse.
- **Answering a card counts as writing to the manager chat**, so a project paused by its wake budget starts again without typing in the chat.

## [0.26.43] - 2026-11-27

### Fixed

- **A reply to the pinned card list on Telegram is never dropped**: it goes to the card you meant, or PPM asks which card it answers and keeps your words until you pick one.
- **Exports and password changes ask for PPM's password** (account tokens, Codex accounts, saved database connections), and five wrong guesses lock the check for five minutes.

## [0.26.42] - 2026-11-27

### Changed

- **The Windows safety net confirms itself once the picture arrives**: the "I can still reach this PC" bar is gone, and you only see one line, with an OK button, if the net did turn a screen back on.

## [0.26.41] - 2026-11-27

### Fixed

- **"Bring session back" works with the Windows helper already installed (v2)**: it no longer hides the button and asks for a setup; the newer version is only suggested.
- **The Windows session row gives numbered steps for someone on a phone**: what to tap, what it costs, why it is safe from afar, and where to set up the helper if it is missing.
- **A capture failure from a disconnected Windows session is explained in plain words**, and no longer suggests reconnecting over RDP, which disconnects it again.
- **A tall Remote Desktop checklist scrolls back to its title** in a short window.

## [0.26.40] - 2026-11-27

### Added

- **Remote Desktop on a Windows PC left disconnected by RDP**: the checklist says so and brings the session back to the screen through a small helper installed from Settings → Remote Desktop with one administrator prompt.
- **A virtual display for Windows PCs with no monitor**: the same helper adds one (1920x1080); the checklist offers it instead of streaming Windows' 1024x768 fallback screen.
- **A safety net for those helper actions**: unless you confirm "I can still reach this PC" within 5 minutes, the PC gets a screen back by itself.
- **The viewer says when Windows ignores your input** because an administrator window is in front, and which app it is.
- **One pinned list of the cards waiting for you on Telegram**, each answerable from the list with its own buttons; asked once as a new feature, with a switch in Settings.

### Fixed

- **Remote Desktop capture failures on Windows say why** (disconnected session or no display) instead of a bare "Capture failed".
- **A slow Remote Desktop helper no longer reads as a failure**: PPM waits up to 60 seconds and says "not known yet" when it has to stop waiting.
- **Renaming the machine in Settings no longer re-registers it with PPM Cloud.**
- **PPM Cloud reconnects with a new device key** after `ppm cloud link` instead of retrying the refused one.

## [0.26.39] - 2026-11-26

### Added

- **Read a card's answer without opening it**: an answered card folded in the Assistant shows one line of your reply and the first two lines of the manager's answer.

### Fixed

- **"Show more" on Assistant cards is a normal-sized button on phones** instead of a 44 px tall one.

## [0.26.38] - 2026-11-26

### Added

- **A setting for card reminders on Telegram**: turn them off or choose the wait (1–240 minutes, 5 by default) in Settings → PPM Assistant → Telegram; the Assistant can change both.

### Fixed

- **One Telegram reminder for unanswered cards**: cards due together arrive as one message listing each card, each card is reminded about once, and a reminder due in quiet hours comes once they end.
- **A slow Telegram no longer duplicates messages**: a reminder whose send timed out is not sent again, and a card is sent at most twice.

## [0.26.37] - 2026-11-25

### Added

- **Answer the Assistant's cards by voice in PPM**: a mic on the reply bar, the "Other" field of decisions and of question cards, on desktop and phone, with the same transcription and review as the chat's voice messages.
- **The web browser's picture defaults to Auto**, up to 30 frames a second, and while you scroll over a slow link it sends smaller pictures, then a sharp one when you stop.

### Fixed

- **Typing in the web browser over a slow link shows at once** instead of sometimes waiting for the caret's next blink.

## [0.26.36] - 2026-11-25

### Added

- **The AI can fix learned voice words**: the PPM Assistant reads and undoes them through its settings tools (logged, with Undo), and any chat can use `ppm speech learned list|remove|restore`.

### Fixed

- **Voice self-learning now learns from the PPM Assistant**: one chat counts once a day instead of once ever, so a word misheard on three days is learned.
- **A voice message replying to a card on Telegram answers that card**, going to the manager chat that sent it like typed words do.

## [0.26.35] - 2026-11-25

### Added

- **Manager chats withdraw stale cards**: a card a newer one replaced, or one you handled elsewhere, leaves Waiting on you saying why and what replaced it, with Restore to bring it back; on by default, switch in Settings → Tools → Cards.
- **On Telegram a replaced card is rewritten** and the new one arrives as a reply under it; a reply to a withdrawn card asks before sending, so your words are never lost.
- **A manager's report can name its task**: closing the task clears that task's done and failed cards and marks its waiting ones.

## [0.26.34] - 2026-11-25

### Added

- **A web browser inside PPM (BETA)**: PPM runs the host's Chrome or Edge with a profile of its own and shows it in a window (a tab on a phone), with sound, dialogs, uploads, downloads and clipboard; off until you choose, switches in Settings → Web Browser.
- **AI chats can drive that browser** through PPM tools after you allow each chat once; you watch it in the Browser window and can take it back at any time.

### Security

- **The browser's traffic goes through PPM's own proxy**, which refuses DNS rebinding and PPM's own addresses; reaching this machine and your network is a switch.

## [0.26.33] - 2026-11-25

### Added

- **Allow & remember on approval cards** (in the chat, the PPM Assistant and Telegram): a kind of request is then approved in that project without a card; risky requests always ask, Settings → Approvals lists and removes the rules, and the feature stays off until you turn it on.
- **The PPM Assistant shows every card a chat is waiting on**, including queued ones and Design chats' cards; a card left 3 minutes rings Telegram again, and an MCP server that loses its sign-in mid-session raises a card.
- **Choose the chat that owns a schedule**: "Owned by chat" in the schedule form and card, `ppm schedule owners [--dry-run]` to link older schedules from the trace, and a chat's AI can claim a project schedule nobody owns.

### Fixed

- **Older schedules are linked to the chat that made them**: migration 82 reads the Claude tool answers migration 80 missed, and a watch that reports to another chat belongs to that chat.
- **Buttons follow the app's button heights** (28 px, 26 px on a phone): approval and Assistant card buttons, the Approvals pane, the schedule owner field and Voice's Try it buttons.

## [0.26.32] - 2026-11-24

### Added

- **Whisper on the GPU**: Settings → Voice Input offers the NVIDIA CUDA build on Windows (Metal on a Mac), about six times faster, plus a **Try it** box that shows the transcript, the time and whether the GPU ran.
- **Voice messages can be sent as heard**: the chat box and Telegram each choose between the Haiku clean-up and Whisper's own text (now the default, about 3 s faster), with hints of learned and close project words for the AI.
- **PPM learns misheard words from how the chat's AI read them**: three separate readings make a learned word, and Settings → Voice gets a Learning tab with **Don't learn** and **Restore**.

### Changed

- **PPM on Windows wants Bun 1.4.4**: older Bun keeps growing in memory, so `ppm start` warns below it and the release binaries are built with it.
- **The supervisor and server restart themselves at a quiet moment** on Windows when their memory stays over a limit, never while a chat is working.
- **Upward scroll jumps nobody asked for are logged for now** (numbers only, no message text) to the session trace, to find any that are left.

### Fixed

- **A chat keeps your place when content above it changes**: a card, a folded line or a finished answer no longer moves the text you are reading, and a fling back to the bottom is followed again.
- **The PPM Assistant dates new messages on the server's clock**, so a browser clock running ahead no longer puts cards above the message just sent.
- **`ppm start` returns at once on Bun 1.4.4** instead of waiting for as long as PPM runs, and `ppm stop --kill` also stops the edge forwarder.
- **Undoing the voice clean-up switch** gives the chat box and Telegram each its own setting back, and Telegram voice hints arrive intact.

## [0.26.31] - 2026-11-23

### Fixed

- **A chat's schedules chip lists the schedules its AI created**, script and prompt schedules included; each row opens in Schedules.
- **Approvals and questions from chats a manager opened show up in Waiting on you**, answerable from the PPM Assistant and Telegram, and session-tool cards now wait an hour instead of ten minutes.

## [0.26.30] - 2026-11-23

### Fixed

- **Manager chats are no longer cut off after 20 reports an hour**: every report reaches the PPM Assistant, and one repeating a card that is still open is folded into that card instead of filed again.

## [0.26.29] - 2026-11-23

### Fixed

- **A chat Claude Code no longer has a transcript for carries on by itself**: PPM starts a new session with the chat's history and shows one quiet note with **What was sent**; switched off (Settings → AI Provider), a note offers **Start fresh here** or **New chat** instead of an error.
- **No more doubled error lines** when a Claude turn fails, and a first message that failed at once is retried as a new turn rather than a resume.
- **Transcripts are found under `CLAUDE_CONFIG_DIR`** when it is set, and a signed-out Claude CLI gets its own message pointing to `claude auth login`.

## [0.26.28] - 2026-11-23

### Changed

- **A chat waiting on another chat stops waiting when any message reaches it**: a card answered from Telegram, another chat's message, the PPM Assistant, a schedule or manager news now ends the wait instead of sitting unread for up to 10 minutes; the tool card says who ended it.
- **Handing work to another chat no longer waits by default**: the AI waits only for an answer it needs at once, and a running wait has a **Stop waiting** button on its card.

## [0.26.27] - 2026-11-22

### Fixed

- **Huge projects no longer bloat the server's memory**: the file index is walked in a short-lived child process and searched on one worker per project, so a folder with hundreds of checkouts stops growing PPM by gigabytes.
- **A file list cut at 300k entries keeps the shallow files**, and the command palette says when the list was cut, with a link to File Filters.
- **The chat footer's left chips scroll sideways when they overflow** a narrow pane, with faded edges, instead of the last chip being cut off.

## [0.26.26] - 2026-11-21

### Added

- **PPM comes back by itself after running out of memory (Windows)**: the autostart task checks every 2 minutes, waits for memory to free up, restarts PPM and says "out of memory" when that is what killed it; it gives up with a notification after 5 starts in 30 minutes and leaves a `ppm stop --kill` alone.
- **Low memory notification**: under 15 GB free it names the chat whose processes grew fastest and what PPM released; a second one goes out under 10 GB.
- **Quiet chats give their memory back**: a chat idle for 60 minutes between turns releases its Claude process and the MCP servers under it, and under 10 GB free the longest-quiet ones go first.
- **Heavy commands wait their turn**: a chat's test run, type check, build or e2e is refused while memory is low and waits (up to 5 minutes) while another heavy job runs on the machine.
- **The three memory thresholds (15 / 10 GB, 60 minutes) are in Settings → AI Provider.**

### Fixed

- **A supervisor restart keeps the tunnel and its URL**: a new supervisor adopts the previous one's tunnel and edge, and `ppm start`/`ppm restart` no longer kill a live tunnel left behind.
- **Health checks do not kill a PPM that is only paging** while the machine is out of memory.
- **A pid reused after a reboot is no longer mistaken for PPM's own** (Windows Fast Startup), so start-up neither kills a stranger nor refuses to start.

## [0.26.25] - 2026-11-21

### Fixed

- **A chat no longer jumps away from where you were reading after a reconnect**: history is reloaded only when the chat actually missed something while the connection was down.

## [0.26.24] - 2026-11-21

### Fixed

- **Card choices on Telegram sit right under the card body**, one line each with the button's label and its description, instead of a "Choices" list at the very end.
- **A long card keeps its buttons**: long descriptions no longer take away every choice; Telegram shortens them and points to PPM, while labels and buttons are never cut.

## [0.26.23] - 2026-11-21

### Added

- **The PPM Assistant changes Settings for you**: it reads and changes settings and installs Whisper, language servers, drivers or the WebRTC relay; in Full mode ordinary settings change with no card, while permissions, accounts, history limits and installs always ask. Secrets are never read. Off until the "PPM has new features" question is answered.
- **Settings changes have history and Undo**: every change the Assistant makes is kept for 90 days in Settings → PPM Assistant → Changes, and can be undone there, from the chat card or from Telegram.
- **Voice messages learn your words by themselves**: Whisper is given each project's names, task codes and CLAUDE.md terms, and a word the clean-up fixes the same way a few times is learned, with Undo/Restore in Settings → Voice Input. Asked about once voice messages are on.
- **Learned words fade after 30 unused days**, so a wrong correction does not stay; words you typed or taught by editing never fade.
- **Monday's morning digest lists the words learned that week.**

### Changed

- **Voice on Telegram says more**: the card lists every word the clean-up changed and how long each step took, a voice note sent while the feature is off gets a button to turn it on, and audio files are read like voice notes.
- **The clean-up can fix misheard Vietnamese words by context** (its own switch in Settings → Voice Input).
- **Lowering a history limit or switching off the "Needs approval" notification always asks**; raising a limit or switching it back on does not.

## [0.26.22] - 2026-11-21

### Added

- **Multi-line vault values**: a vault item can hold several lines (recovery codes, keys), drawn as discs while hidden, and the AI's output is checked for each line on its own.
- **Files on Secure and Sealed vault items**: attach JPEG, PNG, WebP or PDF files, encrypted on disk and kept with backups; preview, download, rename and delete them in Settings → Vault. No AI reads them.
- **Vault notices on Telegram link back**: Open in PPM and Open Vault open Settings → Vault on that item.

## [0.26.21] - 2026-11-21

### Added

- **Voice messages**: record in the composer or send a voice note to the Assistant's Telegram bot; Whisper transcribes it on the host, Claude Haiku fixes misheard terms from the chat's context and word lists, and the bubble plays the audio back. Off until the "PPM has new features" question is answered.
- **Voice message controls**: review the transcript before it is sent (or press Send to send it as soon as it is ready), turn the Haiku clean-up off in Settings → Voice Input, see how long each step took, and put Whisper's original text back.
- **A voice message stays in the chat's draft**, so reopening or reloading the chat brings back the recording and its transcript.
- **Folder and file paths in AI answers are clickable**: a folder opens the file browser, a project file the editor; Telegram answers link them too.
- **Open the file browser at any folder** from the Assistant (`ui_open_file_browser`, `open_file` on a folder) or from a `/files?path=` link.
- **Edit the path in the file browser on a phone**, with a chip for each folder on the way.

### Changed

- **The model is told a voice transcript may hold misheard words**, so it asks rather than guesses.

### Fixed

- **Two pinned folders with the same name** now say where each one sits.

## [0.26.20] - 2026-11-20

### Added

- **Other on a chat's question card**: in the Assistant window the Needs your answer card is now the chat's own question form, Other field included; on Telegram each question has an Other button and your next message (or a reply to the card) answers it.

### Fixed

- **A question with no choices can be answered from the Assistant and Telegram** instead of being sent back to the chat; a reply Telegram cannot take still goes to the chat word for word.

## [0.26.19] - 2026-11-20

### Added

- **PPM Assistant Full mode**: in turns you start (in PPM or on Telegram) the Assistant does what you asked without its own approval cards, like a bypass chat. Sending anything off the machine, PPM's own turns (watches, digest, schedules), Secure/Sealed secrets, database writes outside the connections you tick, and more than 10 actions a turn or 30 an hour still ask.
- **Full/Ask switch** in Settings → PPM Assistant → Permissions and at the top of the Assistant window; Full asks to confirm, Ask is one tap. New installs stay on Ask until the "PPM has new features" question is answered.

### Changed

- **An open Assistant chat restarts when idle after its mode changes**, so the new permissions apply on its next turn.

## [0.26.18] - 2026-11-19

### Fixed

- **The Waiting on you bar is 44px tall on a phone again**, as it was before 0.26.16; desktop is unchanged.

## [0.26.17] - 2026-11-19

### Added

- **Ask manager in a task's quick view and on Telegram task cards**: it opens the project's manager chat with the task as a chip; on Telegram your next message goes to the manager chat and its answer comes back under it.

### Changed

- **A task shows one button per chat**: Open chat only for a chat the task was handed to, Ask manager alone when the manager works on it, and no Ask manager in a project with no manager chat.

### Fixed

- **Open chat and Ask manager fit whole in the 340px quick view**, and Ask manager is disabled once the manager chat working on the task is deleted.

## [0.26.16] - 2026-11-19

### Changed

- **Buttons on a phone are sized like the chip row above the chat composer instead of 44px**: the buttons under a message, the Waiting bar, the Assistant's filter, manager chips and card buttons, the task long-press sheet, and the task page's card and footer buttons.

## [0.26.15] - 2026-11-18

### Added

- **PPM's own tools get readable cards**: task, chat-history, schedule and report calls show a one-line summary, with buttons that open the task or the chat the call named.
- **New manager chats start with a rule to hand hands-on work to child chats**; an older project's rules dialog offers the same rule with an Add button.

### Changed

- **Opening another project's chat from a card, chip, task or schedule shows it in a floating window** and keeps you in your project; a phone still switches project.

### Fixed

- **A tab still on a chat's old id no longer stops that chat's running turn.**
- **A chat picked in Chat History always opens in view**, even after closing tabs in another project had left PPM opening tabs in a hidden panel.
- **A checked option in a menu shows a filled dot** instead of an empty ring.
- **A merge conflict's Accept bar sits on its own row** instead of over the code and over the next conflict's bar.
- **Every floating window's tile in the titlebar and dock has its colour.**
- **The chat list never shows PPM's shared-context block as a chat's title.**
- **A design's toolbar in a narrow pane moves the buttons that do not fit into the ··· menu**, keeping Chat and Layout in the bar.
- **Time and date pickers and select arrows follow the theme's dark or light mode**, so their clock is visible on dark themes.
- **Removing a dev-linked extension deletes its link**, so one of the same name can be linked from another folder.
- **A Postgres table lists each column once when another schema has a table of the same name**, and foreign keys into another schema show.
- **Git Graph no longer says "Failed to look up projects" when PPM listens on a port other than its configured one.**

## [0.26.14] - 2026-11-18

### Fixed

- **The decision set drops a card the moment it is answered, dismissed or closed**, wherever that happened (PPM, Telegram, the manager), and opens the card that takes its place; its tabs and N/M now count only cards still waiting.
- **A manager chat's Waiting chip counts the decisions waiting on you**, instead of saying 1 however many there were.

## [0.26.13] - 2026-11-18

### Added

- **A chat or the PPM Assistant can propose a script schedule**: a card shows the whole script, folder, cron, time zone, next three runs and input values, and the schedule is created only once you allow it in PPM (Telegram offers Deny only). A `.ppm-schedule.json` may carry its own input values.
- **A script schedule can run on its own time zone**, so a watch kept to UK working hours fires on the UK clock.
- **A chat can pause its project's schedules at once, with no card**; turning one back on still asks on a card.

### Fixed

- **A task result's who-and-when no longer runs under the Edit button**: on a desktop it is cut with a tooltip, on a phone it wraps on its own line.
- **A schedule card shows a Windows path exactly as the script receives it**, and a seconds cron's next runs include the seconds.

## [0.26.12] - 2026-11-18

### Added

- **Review changes and the diff tab can show a diff side by side or inline, as in VS Code**: one button switches both tabs and the choice follows you to other devices (a phone stays inline). Side by side, each block's Stage, Discard, Unstage or Undo sits right above its lines.

### Changed

- **Antigravity and Codex models are no longer written into PPM**: "Auto" is the model the CLI itself picks, shown by name ("Auto (Gemini 4 Carbon)"), so a new model becomes the default by itself. A model you chose stays as it is.

### Fixed

- **Switching the public tunnel on or off no longer restarts PPM's server** and cuts every running chat; it only starts or stops the tunnel.
- **Pages of one design can be clicked through** on the canvas and the review page, and a long design page scrolls with the mouse wheel again.
- **A new chat's model chip shows the provider's default model and effort** instead of "Model" until the first turn.
- **Garbled em dashes** in the changelog and the npm package description are repaired.

## [0.26.11] - 2026-11-18

### Fixed

- **The chat no longer jumps back when its connection drops mid-answer**: the answer stays on screen while the turn is replayed, then is swapped for the replayed one at once.

## [0.26.10] - 2026-11-18

### Added

- **Compact task quick view**: status, urgency, importance, assignee, waiting-on and due date are chips you edit in place (Due opens Today / Tomorrow / In a week / Pick a date / No due date), and the next step folds to two lines.
- **Links in the task quick view**: a task's links show with their live state (PR, Jira, chat), folded past four.
- **Double-click a window edge or corner** to stretch the floating window out to the edge of the screen; with Alt/Option it fills that whole direction.

### Fixed

- **A next step whose save failed is kept** and saved again when you next leave the field.
- **Task link pills and chip rows** get a full 44px press area on a phone, apart from each other.
- **Window content no longer covers the resize strips** at a floating window's edges.

## [0.26.9] - 2026-11-17

### Added

- **Schedules window**: a Schedules button on the rail (a tile in the phone drawer) lists every project's schedules as Needs attention, Next 24 hours, Later and Off, with next and last run, on/off, Open prompt and Run now; the button counts the next 24 hours and shows a red dot for a failed, stuck or paused schedule.
- **Task reminders**: Remind... on a task page sets a reminder that belongs to the task and is deleted when the task closes; the Schedules window opens the task it reminds about.
- **Task strip at the top of a chat**: a chat working on a task shows its code, title, status, due date and snooze in one line; a press opens the task, and +N lists the others.
- **Linked sessions by latest interaction**: the Sessions popover says when each linked chat last talked with this one, lists the newest first with the ones waiting on you at the top, and gets a name filter past eight rows.

### Changed

- **A working chat changes only its own task**: an ordinary chat can edit the result, next step, notes, links and waiting-on of the task handed to it, start it and move it between In progress and Waiting, and asks the manager to close it (`propose_close`); every other task and setting is read-only to it.
- **The Assistant's schedule tools give each schedule's own time zone** instead of the server's.

### Fixed

- **Assistant card text at chat size**: a card drawn in the set of decisions no longer shows its text larger than the chat.
- **Schedule limit message names the chat**: a task reminder that hits the 20-schedule limit says which chat is full.
- **Sessions filter and Unlinked fold stay as you left them**, and the bulk unlink acts only on the matching rows.
- **Chat task strip** no longer sits under the phone's BETA ribbon.

## [0.26.8] - 2026-11-17

### Added

- **Snooze a task**: hide a task until a day, or until its Jira status or PR changes; it leaves the daily list, the Tasks chip, Telegram `/tasks` and the morning digest, sits under a folded "Snoozed" row, and comes back marked "Back today" with the manager told.
- **Waiting tasks say on whom and until when**: "Waiting on you · Tomorrow", "Waiting on Việt · 2d", with a "Waiting on you" filter, on Telegram `/tasks` and in the morning digest too.
- **Spend Claude's free limit resets**: the account card lists every free reset with its expiry and uses one with a click (thanks @thangho98).

### Changed

- **Task chip only in the manager chat**: opening a task's own chat no longer attaches the task to your message; the manager chat still does.

### Fixed

- **Restart news reaches the Assistant every time**: no hourly cap holds it back, it names every chat a shutdown cut off and the background work it killed, and a chat title is no longer mistaken for a secret.

## [0.26.7] - 2026-11-17

### Changed

- **A task's quick view from the chat**: clicking a task in the chat's Tasks list or a task chip shows it beside the list to read and edit its status, urgency, people, due date and next step, with the list kept open; "Open in window" opens the full task without opening the sidebar, and a phone shows it in the same sheet.

### Fixed

- **Task fields keep unsaved text**: a due date or next step that failed to save is sent again, and closing the view keeps what you typed.

## [0.26.6] - 2026-11-17

### Added

- **Answer waiting decisions together**: the Assistant's decision cards gather into one set at the end of the chat, one tab per card; send one answer or all of them after a review, and the frame takes the colour of the card that is open.
- **Reply to a card with pictures**: paste or attach up to 5 images to a card reply in PPM, or reply to a card with a photo on Telegram.
- **Task codes everywhere**: every task shows its code (`#12`, `alpha/12`) beside its title; click it to copy, and search the Tasks list or the command palette by it.
- **Tasks open in a window**: on a desktop a task opens in a floating window you can turn into a tab; on a phone it opens in a bottom sheet.
- **The Assistant runs read-only commands without asking**: `git status`, listing files, process and memory info run without a card, new read tools cover PPM's status, logs, memory and Jira config, and a Permissions block in Settings controls it; edits stay off unless you let it act on its own.
- **Who ran `ppm restart`**: `ppm restart`, `stop` and `upgrade` record the process and chat that ran them in `ppm.log`.

### Fixed

- **Command palette path results**: whole file names, real file icons, and the folder shown once.
- **Telegram card replies**: a reply to a card already decided is refused instead of being sent anyway.

## [0.26.5] - 2026-11-16

### Added

- **The answer comes back to Telegram**: when you message a task's chat from Telegram, its reply arrives under your message, and you are told when it is waiting on an approval or a question instead.
- **Task links open their web page**: Jira, PR and URL chips open in a new tab; pasting one full Jira issue URL is enough for a project with no Jira set up, and Telegram task cards link them too.

## [0.26.4] - 2026-11-16

### Added

- **Open chat from a task brings the task along**: the chat's message box shows the task as a chip, and the message you send carries the task's reference, so a chat handling many tasks knows which one you mean.
- **Message about a task from Telegram**: a "Message about this task" button on `/tasks` cards, and a reply to a task card, send your next message to the chat working on that task.

## [0.26.3] - 2026-11-16

### Added

- **A task store for each project**: tasks with status, urgency, due dates, live links and the chat working on each, in the project sidebar beside the open task, on the phone, and as a Tasks chip in the manager chat.
- **`/tasks` on Telegram**: go through what to do first and change a task's status from your phone.
- **The manager checks on handed-off work**: a chat that stalls or finishes without reporting wakes the project's manager, or puts a card in front of you when there is none.

## [0.26.2] - 2026-11-16

### Changed

- **The Assistant's waiting cards sit in the chat**: each card shows once, whole, where it arrived; a Waiting chip above the message box steps between them, and cards you have answered fold to one line you can open again.

## [0.26.1] - 2026-11-15

### Fixed

- **Every chat's waiting approval or question now reaches you**: it shows in the Assistant's Waiting on you and on Telegram with its expiry time, can be answered from Telegram where that is allowed, and a line says when it expired.

## [0.26.0] - 2026-11-15

### Added

- **Secret vault with three tiers** in Settings: public items the AI reads freely, secure items unlocked with a vault password, and sealed items with a second password, shown only to you by default; values stay out of logs, traces, the notebook, Telegram and, after the turn, the chat's history files.
- **Cards with one button per choice**: a manager's card with `options` shows a button for each choice in PPM and on Telegram.
- **Cards show Markdown** (bold, lists, `code`) in PPM and on Telegram.
- **A Telegram reply carries what it replied to**, quoted as data, so the Assistant knows which message you meant.
- **Restart news lists chats whose background work was stopped**, and asks before rerunning work in an unknown state.

### Fixed

- **A card reply is answered once**: when the manager answers with a new card, that card arrives under your message instead of the card plus the same text.

## [0.25.9] - 2026-11-15

### Added

- **Open a Design chat from any chat**: `create_session` takes a design, and `send_to_session` reaches Design chats; the Design tab shows those messages live.
- **`design_screenshot`** photographs a design's variants, and a manager's card can carry them, sent to Telegram as photos.
- **A manager's answer to your card reply comes back where you replied**, under the card on Telegram or in PPM, even while Telegram is quiet.

### Changed

- **A card reply that asks a question or rests on a wrong assumption is not an OK**: every manager answers it and asks again with a new card.

## [0.25.8] - 2026-11-15

### Added

- **The PPM Assistant is told after every PPM restart** (upgrade, crash, watchdog, manual or boot) why it restarted, the versions before and after, and which chats it cut off mid-turn in every project, so it can ask each project's manager to resume them; switch it in Settings → PPM Assistant.
- `ppm restart --reason "<text>"` records why you restarted.

### Fixed

- **An upgrade no longer takes PPM down**: a reused Windows process id could make the supervisor kill its own edge, tunnel and new supervisor; a server-tree kill now never reaches them, and a new supervisor that dies brings the old one back to restart the server.
- The previous `ppm.err.log` is kept as `ppm.err.log.1` when PPM starts.

## [0.25.7] - 2026-11-15

### Added

- **Schedules that send a prompt into an existing chat**, with a time zone, one-shot runs and one catch-up after a restart; set them in Settings → Schedules, with `ppm schedule add --session`, from the chat's ⏰ chip, or let the chat's AI schedule its own prompts (off until you turn it on).
- **A scheduled run shows in the chat as one line** that opens to its prompt; a schedule starting with `/` runs as that command in Claude chats; you are notified when an AI creates a schedule.
- **Give the PPM Assistant a name, ways to address you and a personality** in Settings → PPM Assistant; the name shows on its window, cards and Telegram messages.

### Changed

- **Waiting on you opens full screen on a phone**, and a card waiting there is named once in the stream instead of showing its buttons twice.
- While PPM's schedule tool is on, Claude chats start without CronCreate, CronList and CronDelete, so Claude schedules through PPM; `/loop` still works.

### Fixed

- **The edge forwarder is replaced once Bun's leaked memory takes it past 1.5 GB**, at a quiet moment, instead of growing for days.
- Stop holds a chat's waiting scheduled prompts until the chat is next idle.

## [0.25.6] - 2026-11-15

### Added

- **Cards waiting on you are pinned** above the Assistant's stream and in their manager chat, can be answered with **Reply** quoting the card, and show long content whole on desktop, phone and Telegram.
- **The Assistant can rename manager chats** (new ones are titled "QL <project>") and **show a folder or file in the project's Explorer** (`ui_reveal_path`).
- **Telegram stays quiet while you are at PPM**: switch it with `/quiet` or the bell beside "Waiting on you"; an urgent card still rings.

### Fixed

- **A login callback can be pasted from the desktop terminal too**, with or without `http://`.

## [0.25.5] - 2026-11-14

### Fixed

- **A background agent resumed with SendMessage is no longer killed** when the chat's sign-in token is renewed: PPM tracks background work by task, so the chat is woken when the agent finishes instead of going silent.
- **Token renewal waits** while a chat's CLI has reported background activity in the last 3 minutes.

## [0.25.4] - 2026-11-14

### Changed

- **A Telegram card with several questions asks them one at a time in one message**: "Question 2/3" with that question's own buttons, Back and Next, and a summary with Send; nothing is answered until Send.

### Fixed

- **The Codex model list uses the account a chat would use**, and keeps the last list instead of starting Codex when no account can serve.
- **A signed-out Codex account is retried less and less often** (5 minutes up to hourly), and its errors name the account and are logged once an hour instead of every 5 minutes.

## [0.25.3] - 2026-11-14

### Fixed

- **A chat waiting on your database approval or login now tells Telegram**, with the project, chat, connection and the SQL (secrets hidden), and a link to answer in PPM; Telegram never takes the password.
- **A database change waits 30 minutes for your answer** instead of 10, with one reminder 5 minutes before it ends.
- **SQL or a reason that mentions a password is never sent** to Telegram or to push and ntfy notifications.

## [0.25.2] - 2026-11-14

### Added

- **Extensions can run chats of their own**: create a chat bound to the extension's instructions, toolsets and tool policy, send it messages and read its answers without a browser (RPC and REST), and keep it bound across `/clear`, forks and restarts.
- **`ppm.ai` for extensions**: one-shot completions on Claude or Codex with structured output, web search, a chosen account and cancellation, plus model lists, quota usage and whether you are at the device.
- **Extensions can notify you** through PPM (`ppm.notify`), with a link back to their own command or panel.
- **Extension MCP toolsets** are served to the chats an extension binds.
- **Run extension commands from the terminal**: `ppm ext run`, and `ppm <name>` aliases an extension contributes.
- **Richer extension UI**: composer dialog, tree rows with tooltips, icons, badges, links, wrapping and a long-press sheet on phones, a data folder, window placement and the device's time zone.

### Fixed

- **A chat waiting on another chat no longer hangs 10 minutes** when that chat is stopped on your card: the wait ends at once and says which card is waiting.
- **Manager chats' cards reach Telegram** with the project and chat named and "waiting for your answer"; cards made while the bridge was off are sent when it starts.
- **Telegram shows what it is waiting for** during a long wait on another chat.
- **Manager chats report when they leave you something to do or decide.**
- **The extension host survives an extension's crash or unhandled error** and rebuilds itself if it dies; installed and dev-linked extensions come back after a restart.
- **An extension reads only the chats it created**, can call `ppm.ai` only within limits, and a Codex one-shot leaves your own MCP servers out.
- **The command palette filters a Windows path** (`D:\dir\fi`) by the name being typed, and finds commands by their title.
- **`ppm projects` lists your projects**, and adds or removes them through the running PPM.

## [0.25.1] - 2026-11-14

### Added

- **The Assistant can make an existing chat a project's manager chat** (`manager_assign`), or stop it being one (`manager_unassign`), after a card. It prefers adopting a chat you point at over creating a new one.
- **`ppm manager list | assign | unassign`** does the same from a terminal, through the running PPM.

## [0.25.0] - 2026-11-13

### Added

- **PPM Assistant: an AI chat (Claude or Codex) that works on PPM itself.** It reads your projects, chats, databases and the screen you chat from, opens, moves and closes tabs, and runs palette commands; anything that changes data asks with a card first. A window on a desktop, a tab on a phone.
- **The Assistant runs your chats**: it lists the chats waiting on you, opens and messages chats, answers their approval cards after showing them word for word, and reports when a watched chat finishes.
- **Assistant tools with cards** for git (commit, push, sync, stash, merge, cherry-pick, revert, tag, branch delete), schedules, port forwards and the public link, projects (add, rename, move, remove), database connections, chats (stop, organize, delete, review and revert their changes) and typing a command into a terminal. Git cards name the repository hooks that will run.
- **Manager chats**: each project can name one chat the Assistant may message without a card, within limits, guided by a guarded `.ppm/manager.md` rules file. Its reports and decisions show as cards above the Assistant chat, with OK, Edit and replies.
- **Morning digest, quiet hours and an Assistant notebook** for notes it keeps between turns (your own lines stay yours).
- **PPM Assistant on Telegram**: a connected chat continues the main Assistant session, with cards, buttons, photos and `/new`, `/sessions`, `/status`, `/stop`.
- **Settings → PPM Assistant** with General, Sessions & Telegram, Digest & quiet hours, Manager chats and Notebook tabs.
- **`ppm` commands go through the running PPM**: a write reaches the server that holds its database, shows up on open screens at once, and prints which PPM it reached; with no server running it writes directly and says so. `--profile` picks the database.
- **The CLI covers every area of the app**: projects, chats and change review, git (incl. worktrees, stash, cherry-pick, tags), database connections, settings, notifications, Telegram, MCP, accounts, extensions, language servers, Jira, processes and services, designs, logs, schedules, group chats, teams, PPM Cloud and port forwards.
- **Open screens follow changes made elsewhere**: projects, chat lists and titles, theme and settings panes, extensions, Jira, designs, schedules and database connections refresh when the CLI, the Assistant or another device changes them.
- **Antigravity chats**: pick Antigravity (Google's `agy` CLI) as a chat's provider, with streaming, approvals, Stop, images, its slash commands and skills, extra accounts, a quota panel and PPM's tab and database tools. Needs agy installed and signed in.
- **Open a tab straight into a new floating window.**
- **A terminal an AI typed into keeps its AI-chat mark**, shown on its tab.

### Changed

- **Breaking: PPMBot's coordinator, task delegation and the `ppm bot` CLI are gone**; the PPM Assistant replaces them. Your bot, connected chats and settings are kept under Settings → PPM Assistant → Sessions & Telegram.
- **Breaking CLI changes:**
  - `ppm config set` refuses secret keys and keys that have their own command (use `ppm theme`, `ppm ai`, `ppm proxy` and so on).
  - `ppm jira config set --token` is replaced by `--token-prompt`, which asks at the terminal.
  - `ppm git pull` takes `--rebase` instead of `--remote`/`--branch`; `ppm git push` defaults to the branch's own remote and `--branch` needs `--remote`.
  - `ppm chat create` always creates the chat in a project (`-p`, or the current folder's).
  - After upgrading, restart an already running PPM once so CLI writes can reach it.
- **Approval cards are clearer**: no second tool card, a denied call shows as denied, and Codex command cards show the command, folder and reason.
- **Every chat remembers its permission mode on the server.**

### Fixed

- **A config save no longer wipes projects another process added**, nor their Jira and per-project settings.
- **A project's avatar is kept across restarts.**
- **A chat whose first turn never reached the CLI starts on the next message** instead of failing with "No conversation found".
- **A provider's approval stays answerable after its turn ends**, e.g. from a background agent.
- **A renamed chat's open tabs are retitled at once on every device.**
- **A chat created on the server shows its stored permission mode**, and two Codex messages in one turn no longer run together.
- **Codex question cards show their questions and choices** instead of an empty form.
- **A Claude turn that ends in an API error is reported as failed**, not as done.
- **A slow Codex start no longer fails after 15 seconds.**
- **A fresh port forward no longer vanishes from the panel** when the process scan is slow.
- **Floating windows**: a titlebar button on a window behind another works on the first click, a window dragged left draws over the sidebar, and a tab inside one keeps its state after a reload.
- **Middle-click closes a tab again** when the tab strip overflows.
- **`ppm` finds the current folder's project on Windows** whatever the case or separator.
- **A Telegram reply containing `<` or `&` is no longer refused**, and long replies split cleanly.
- **The page no longer loads Google Fonts.**

### Security

- **Secrets never go on a command line**: `ppm config set` refuses secret keys, commands ask for tokens at your terminal, MCP secrets reach Claude through a private file, and saved credentials (database, Jira) are dropped when their endpoint changes.
- **A SQLite connection may not open PPM's own databases, their snapshots or the Cloudflare login**, by any path spelling or hard link.
- **Git write routes refuse option-shaped refs, remotes and worktree paths**, so a push branch like `+main` or `:main` can no longer force-push or delete a remote branch.
- **The CLI checks a server's identity before sending it the token**, and the proof is only given to direct local requests.
- **Kill and signal check the expected process name**, and an AI chat cannot end another chat's provider process.
- **The proxy auth key is shown redacted** unless you ask to reveal it.
- **A secret answer to a question is no longer written in clear to the session trace.**

## [0.24.1] - 2026-11-12

### Fixed

- **An HTML page that saves settings in `localStorage` no longer opens blank in Preview.** The preview now gives it a storage that lasts until the page is reloaded.

## [0.24.0] - 2026-11-10

### Added

- **Claude Fable 5.2 is selectable** in the model picker, above Fable 5.1 (Agent SDK 0.3.322, Claude Code 2.1.322).
- **`ppm export skill` installs from a release binary, and for Antigravity and Codex too.** The skill was copied from `assets/` on disk, which a release binary does not have, so a release could not install it; it is now built into the binary. `--format antigravity` installs it where agy reads user skills (`~/.gemini/config/skills/ppm`), `--format codex` where every Codex account reads them (`~/.agents/skills/ppm`), and `--scope project` puts either in the project's `.agents/skills/ppm`. The skill itself is rewritten against the CLI and HTTP API as they are.
- **Excel files open in PPM.** Clicking an `.xlsx` or `.xlsm` shows it as a read-only table with its sheets as tabs along the bottom, so a workbook no longer has to be downloaded to look at it. Large sheets show their first rows with a note saying so, and an old `.xls` or a password-protected workbook says why it cannot be shown.

### Fixed

- **A chat in Chat History could not be opened when its old tab had moved on to another conversation.** A chat tab whose session was switched in place (from the tab's own History list, a cleared or migrated session) kept the id it was opened with, so clicking the original session, its notification or a link to it found that tab by its id and focused the other conversation, with nothing to say why. A chat now opens in the tab that holds that session, or in a new tab, and the address bar names the session on screen, so a reload or a copied link reopens what you were looking at.
- Codex turns rejected before starting now clear the streaming state. Text being streamed is labeled “Responding” instead of “Thinking”, and split UTF-8 characters survive the subprocess stream intact.
- Codex image-view calls show previews live and in session history; native local-image attachments are retained when history is loaded.
- **A failed upgrade was shown as "Updating, reconnecting…", and the page then reloaded as if it had worked.** When the install itself failed, PPM answered with the installer's output, for example `npm ERR! network request to https://registry.npmjs.org/… failed`, and the update flow took any message that mentioned "network" or "fetch" for a server that was restarting. It waited for a server that had never gone down, found it answering at once and reloaded the page, so the error was never shown. Only a request that got no answer at all, or a gateway error page from a proxy or tunnel while PPM is down, now counts as a restart; anything PPM answers itself is shown as "Upgrade failed: …".
- **Cloning a large repository from Add project could report "Clone failed" after 10 seconds while git finished cloning in the background.** `POST /api/projects/git/clone` now disables Bun's 10-second idle request timeout while the clone runs.
- **Project file routes no longer reach a folder next to the project whose name starts the same.** For a project at `/home/u/app`, a path like `../app-secrets/…` passed the check, so viewing a file (raw, probe, transcode, Word preview) could read from `app-secrets`, and an upload could create folders and write files there; such paths are now refused.
- **A branch or tag name starting with `-` was read by git as an option.** PPM's API for deleting a branch, merging, cherry-picking, reverting and tagging passed the name or commit it was given straight to git, so asking it to create a tag named `-d` at `v1.0` deleted the tag `v1.0` instead. Such names are now refused before git runs, as are names holding `..` or the characters git reserves for revision syntax, and cherry-pick, revert and a tag's commit now take only a commit hash: a branch name or `HEAD~1` there is refused too.
- **`ppm restore` could leave PPM with a half-written database, or none.** It moved the current `ppm.db` aside first and copied the snapshot in its place afterwards, so a copy that failed partway (a full disk, say) or a crash between the two steps left a broken file or nothing at all where PPM opens its database, and with nothing there PPM would start on a new, empty one. The snapshot is now copied beside the database and checked before anything is touched, the current database is kept under a second name (`ppm.db.replaced-<time>`, as before) without being moved out of the way, and a single rename then puts the snapshot in its place. A restore that fails at any step leaves the current database as it was, and says so.
- **When Telegram refused PPMBot's request for new messages, PPMBot asked again straight away, as fast as Telegram could answer.** Telegram refuses while another program is reading the same bot, or once the bot's token has been revoked, and PPMBot kept asking until that was fixed. It now waits 2 seconds after a refusal and twice as long after each one that follows, up to 30 seconds, or as long as Telegram asks it to (up to 5 minutes), and goes back to normal as soon as a request succeeds. Turning PPMBot off now also ends a wait at once: turning it off and on again while it waited after a network error used to leave the old loop running beside the new one.
- **`ppm start --minimal` could still start the review address.** Minimal mode shut off design review pages (`/s`) but not the review address in front of them: with review links switched on, the supervisor started its worker and Cloudflare connector anyway, `/api/share-host` answered, and Settings → Remote Access offered the Review links tab. Minimal mode now leaves that address off and hides the tab, and the saved setting is kept for the next full start.
- **`create_session` refused in a Claude chat that had never picked a permission mode.** It answered that PPM could not tell which mode the session runs under, but such a chat runs as Bypass permissions, the provider's own fallback, and the session it opens now gets exactly that mode.
- **A running chat sometimes stopped scrolling with the reply until you scrolled down yourself.** When the chat area got taller while following the reply (the message box shrinking after a multi-line message, the queue or a bar above the box going away, a phone keyboard closing), the browser moved the scroll position to the new bottom, and the chat took that for you scrolling up. It then stopped following although it was still at the bottom. It now keeps following, and scrolling up still stops it.
- **A file dropped on the message box was attached twice.** The box handled the drop itself and then let it reach the chat area, which attached the same files again. Only the chat area handles a drop now.
- **An attachment removed from the message box came back after a reload and was sent with the next message.** Removing it deleted the uploaded file but left it in the saved draft, so the restored chip pointed at a file that no longer existed. Removing an attachment now updates the draft too.
- **Two hunk-staging errors showed `â€”` instead of a dash**, for a renamed file and for a binary file.
- **A long design page in the canvas did not scroll with the mouse wheel or trackpad in Chrome.** The app's design kit is a copy of the app's own CSS, which sets `overscroll-behavior: none` on `html` and `body`. A long design page also sets `body { overflow: auto }` so the page can grow, and the two together stopped every wheel at `body`, a box that has nothing to scroll; only dragging the scrollbar moved the page. The canvas and the reviewer page now give `body` back the default overscroll behaviour. This changes how a scroll passes from one box to the next, not anything drawn.
- **A design made of several pages could not be clicked through in the canvas.** The canvas stops every link that leaves the page it shows, so that a design cannot load something else into PPM. That included links to the design's own other pages, so a table of contents or a "back" link did nothing and only added a *Link blocked* note. Links to another HTML page of the same design now open that page in the canvas; links anywhere else are still stopped.
- **`--json` output could not be parsed.** Every command printed the version banner on stdout first; it is now left out when `--json` is given.
- **Opening a long Claude chat could take up to 45 seconds, and past 30 the chat opened empty until Reload messages.** To show the messages after the last compaction, the history was read from the first byte of the transcript every time, because every compaction in current Claude Code keeps a few earlier messages and that switched off the shortcut that skips the rest. A week-long session had a 1.77 GB transcript, so each open read 1.77 GB (8.5 s and 5.7 GB of RAM) to show 31 messages, and with the session still running the result could never be reused. PPM now reads the transcript backward from its end to the last compaction and the messages it keeps (1 MB for that session), so the history loads in about 40 ms. The answer is the same: on the 60 largest transcripts on the test machine it matched the old read byte for byte. The same read now serves the tool-result check during a turn.
- **An idle account's five-hour usage bar said "Resets now".** Claude sends no reset time for a window nothing has started, and the absence was read as "zero minutes from now"; the bars, the ··· menu and the rings' tooltip now say nothing when the provider said nothing.

## [0.23.37] - 2026-11-10

### Changed

- **Every usage bar says when it resets**: Switch account's cards give the countdown and the time ("Resets in 3h 12m · 03:52", "Thu 09:00"), in red when the bar is full; the ··· menu and the rings' tooltip give the countdown alone.
- **Linked sessions that need you or are running are listed first** in the Sessions tab, then unread answers, then idle ones.

## [0.23.36] - 2026-11-09

### Changed

- **Chat usage shows both windows**, as two labelled rings ("5h 47%", "Wk 52%") that colour on their own and stay hidden until there is a figure; usage, History and ··· now sit in one chip-shaped group.
- **The `/` and `@` lists float above the composer** instead of pushing the chips up, with tinted icons by kind, the match highlighted, kind filters and keyboard hints.
- **Tidier footer on narrow chats and phones**: smaller chips with even padding (still 44px to tap), and the model name is no longer cut by its chevron.

### Fixed

- **Switch account's usage bars are all the same length**, whatever the label or figure beside them.

## [0.23.35] - 2026-11-09

### Changed

- **The chat footer is one row of chips over the composer.** Agents and linked sessions share one activity chip (Agents and Sessions tabs), beside the changes and connection chips; usage, History and a ··· menu with account meters and Switch account sit on the right. Phones get bottom sheets and 44px touch targets, and the conversation fades out just above the chips.
- **Linked sessions can be unlinked**, one at a time or with Unlink idle & done, with Undo for six seconds and an Unlinked group to relink them; a session that messages the chat again comes back.

## [0.23.34] - 2026-11-09

### Fixed

- **Long messages from another session fold like your own**, with Show more / Show less, and the linked-sessions bar under a chat can fold into one line ("N linked sessions", with a dot when one needs you); each device remembers your choice.

## [0.23.33] - 2026-11-08

### Added

- **Point a chat at a turn of another chat.** Copy turn link on any of your messages and paste it into another chat: it becomes a chip with the session, "Turn N" and the provider, and a click opens that session on that turn, even one far back in a long chat. The AI can search this project's chats and read their turns (`search_sessions`, `list_session_turns`, `read_session_turns`, each switchable in Settings → Tools); another project's turns only when you sent their links. The chat search builds a new index (`search-index-v3.db`) once on first use; the old file is left alone. A browser still on an older version shows a sent chip as plain text until it reloads.
- **A chat can open other sessions and message them.** Claude and Codex chats get `create_session`, `send_to_session` and `session_status` (each switchable in Settings → Tools): the sessions they open are ordinary ones you can see, open, write into and stop, a message from another session shows as its own bubble that leads back to the sending turn, and linked sessions sit in a bar under the chat. PPM asks before a session is created (switchable), at 20 messages between two sessions, and before a message reaches a session with more permissions.
- **New features are introduced in the tour, and stay off until you choose.** A "PPM has new features" step asks once per install, not per browser, whether to turn a feature on or off; the six session tools above are the first, and they stay off for every chat until it is answered or one of their switches is set in Settings → Tools. Installs with a chat get it at once; new ones after the basic tour. Put off three times (one per 12 hours, however many screens are open), it stays off and is marked NEW in Settings → Tools.
- **Settings → Storage.** Shows the size of PPM's database, its backups and the session trace, with the trace limits and Query Audit (which it replaces). The unused `session_logs` table is dropped and the database is compacted on start, which shrank a long-lived install from 677 MB to 8 MB and its hourly backups with it; long tool output in the session trace keeps only its first and last 4 KB.

### Fixed

- **The page no longer hangs for up to a minute on Windows after a chat starts.** Processes PPM started (Claude, Codex, git…) kept copies of the browser's connections open, so a reload waited on a connection nobody answered; they no longer inherit them.
- **Web Preview is easier to find in the command palette**, now listed as "Open Web Preview / Forward a Port".

## [0.23.32] - 2026-11-08

### Fixed

- **PPM no longer slowly eats all the memory on Windows.** Bun before 1.3.11 leaks a little memory every time it goes idle, so PPM's background process grew about 400 MB an hour (15 GB after a day and a half); the Windows downloads now ship a fixed Bun, and PPM warns in its log with the fix (`bun upgrade`) when it runs on an affected Bun.

## [0.23.31] - 2026-11-06

### Fixed

- **A chat no longer hangs when the AI asks two questions at once.** The second card replaced the first, and after you answered it nothing was left to answer the first, so the turn waited forever; the questions now come one after another.

## [0.23.30] - 2026-11-05

### Fixed

- **An AI question now shows the preview Claude attached to its options.** A plan or mockup Claude put "in the panel next to the options" was dropped, leaving only the bare question; it now sits beside the options (below them on a phone, scrolling inside), follows the option you move to, and stays readable on the answered card.

## [0.23.29] - 2026-11-04

### Fixed

- **Links inside an HTML file preview work.** A link that opens a new tab or goes to another site used to do nothing; a PPM address now opens as a PPM tab (a chat link opens the chat) and any other site in a browser tab, and pages can ask with `{ ppm: "open-tab", url }` and get `open-tab-ack` back.

## [0.23.28] - 2026-11-04

### Fixed

- **PPM no longer freezes for up to a minute and a half at a time.** Listing a project's chats read the start of every Codex transcript on disk (thousands of files, across every project) on each request, and the whole server waited for the disk, many times a day; it now remembers what it read, rereads only changed files, and never makes other requests wait.
- **The usage panel opens straight away.** It shows the numbers it last loaded while fresh ones arrive, instead of "Loading..." on every open, and no longer waits for its slowest request.

## [0.23.27] - 2026-11-04

### Changed

- **Release notes open in a window you can read.** The version chip's popover now has **Read all release notes**, which opens the last 30 releases in a resizable window on a desktop and a near-full-screen sheet on a phone, with the installed version marked.

## [0.23.26] - 2026-11-04

### Added

- **Accounts added from `claude setup-token` show their 5-hour and weekly usage.** That token cannot read the usage page, so PPM reads the figures from a one-token message to Haiku every 5 minutes, which spends a tiny amount of the account's limit.

## [0.23.25] - 2026-11-04

### Added

- **Claude accounts can be renamed.** A pencil on each card in Settings → Accounts → Claude gives it a name of your own, which signing in again keeps.
- **Max Turns goes up to 1000, or can be switched off.** Settings → AI Provider accepted 1 to 500 steps per message, so a long task stopped every 500 steps, about every hour and a half, and waited for someone to say continue. 0 now means no limit, and up to 1000 steps are accepted. At 0 or above 500, Settings warns that every step is a paid model call, so a task left running unattended can cost a lot.
- **Design review links can open without making PPM public.** Share for review now has a **Review-only address** switch: it gives links an address of their own, answered by a separate PPM process that serves the review pages and nothing else (no editor, chat, file, API or sign-in page answers there, whatever is sent), published through Cloudflare. It starts on a temporary trycloudflare address; **Use my domain**, in the same dialog, puts it on your domain, either on a Cloudflare tunnel of its own or added to the tunnel PPM's public link uses (it keeps working with that public link off). While it is on, links are copied with that address only, and the dialog says when an address opens PPM itself. The same settings are in Settings → Remote Access → Review links. It needs PPM sign-in on; a PPM started before this version picks it up after `ppm restart`.
- **PPM can stop what a chat left running once the chat has been idle, if you turn it on.** Servers, emulators and daemons that a chat's commands started and walked away from (`npm run dev &`, `nohup`, a `systemd-run --user` unit) keep running for as long as PPM does. On Linux with a systemd user session, each chat's commands and MCP servers now run in a systemd slice of the chat's own, so whatever they leave behind can be found however it detached. Set **Settings → AI Provider → Stop leftover processes after** to a number of minutes and, once the chat has been idle that long, what it left running is stopped, never a command or MCP server still in use; deleting the chat stops everything it started. At 0, the default, nothing is stopped: `ppm.log` names what 30 idle minutes would have stopped, so you can see what a limit would do before setting one. A unit an agent starts with `systemd-run --user` joins the chat's slice too; one that must outlive the chat names its own slice: `--slice=app.slice`. If `systemd-run` stops working, commands run as before instead of failing. Nothing changes on macOS or Windows.
- **Schedules can run JavaScript, not only a prompt.** A script schedule runs on a cron with seconds, as often as every 5 seconds, or stays on as one process that PPM restarts after a crash. The script gets `ctx`: its inputs (secrets stored encrypted), a state kept between runs, a log, notifications, and the AI, either as a one-off answer (`ctx.ai.ask`) or as a turn in a real PPM chat (`ctx.ai.chat`). Settings → Schedules has a script editor, input declarations, a live log and a status for each schedule; the CLI gains `ppm schedule export`, `import`, `state` and `set-state`.
- **Schedules can be shared as a file.** Export writes `<name>.ppm-schedule.json` with the script and its inputs, but no secret, path or state. Import shows the whole script, asks you to confirm you trust it, and creates the schedule turned off. Two examples ship in `templates/schedules/`: watch a web page for a change, and a weekly summary written in a chat.
- **`ppm start --minimal` runs PPM with only chat, files, the editor and Settings.** The window keeps its usual sidebar, tabs and panels, but shows only chats and their history, the file explorer, search, the editor and the Settings panes that apply; the terminal, database, Git, Design, extensions and the other panels are hidden. The server skips extensions, scheduled agents, Jira watchers, PPMBot and database startup, and refuses the hidden features' requests with a message saying they are off in minimal mode, even from a browser still showing a full-mode page. Projects, chat providers and accounts, attachments, sign-in and remote access work as before. The mode belongs to the running PPM: `ppm restart`, a restart after a crash and autostart keep it, `ppm status` shows it, and changing it means `ppm down`, then `ppm start` with or without `--minimal`. Tabs opened in full mode are kept and come back when PPM runs in full mode again.

### Fixed

- **A one-year token from `claude setup-token` can be added as a Claude account.** It was refused as an invalid token because it cannot read its profile; PPM now checks that it can run a chat instead. Its usage stays empty, since Anthropic does not let that token read usage.
- **A long chat made the PPM server read the chat's whole transcript back on every tool call.** To catch a tool result the stream might not carry, PPM looks it up in the transcript once the tools have run, and it took the rest of the very response that asked for the tool as that sign: so on every tool call it read the transcript before the tool had even started, and passed each result on twice. On a 7-day chat with a 1.47 GB transcript that was a full read about every 8 seconds; the server's memory swung between 4.9 and 12.8 GB and requests to PPM timed out while it read. It now waits for Claude's next response, and reads the transcript only when the stream never carried the result. Over three tool calls on a 401 MB transcript, the server's peak memory went from 1,466 MB to 203 MB.
- **MCP servers a chat had started could outlive it until the machine ran out of memory, and PPM was stopped with every session in it.** Claude starts a chat's MCP servers (Playwright, Slack, …) and stops them when it ends, but some kept running after it, with their browsers. On a machine that chats all day they added up: about 30 by the evening, swap full, and the system's out-of-memory killer stopped PPM, taking every chat, terminal and server started from it. Each Claude process now runs in a process group of its own, and when it exits, whatever it left behind is told to stop and is killed 20 seconds later if it has not. Commands Claude ran in its shell are in groups of their own and keep running, as before. The log names what was left behind and how Claude ended. Not on Windows, which has no process groups.
- **In Safari, and in every browser on iPhone and iPad, a design canvas and an HTML preview showed the page without its own files.** The page's stylesheets, images and scripts were all refused, so it came out unstyled and the canvas check listed each file as blocked by the Content Security Policy, followed by collapsed elements and page overflow. Newer WebKit builds load those but still refused the page's own requests for its files, which the PowerPoint export reads images with and the canvas check's screenshot needs. The policy now names the page's address with its scheme, which WebKit matches too.

## [0.23.24] - 2026-10-31

### Fixed

- **A chat could send one of your earlier messages again by itself, and act on it.** When a Claude process died, PPM restarted it and re-sent a message to get going again — but it had already thrown away the record of what the chat was doing, so it reached back to the message that *opened* the chat, sometimes hours old, and handed it to Claude as if you had just typed it. On 30 October two chats in different projects replayed their opening instruction within a second of each other after the same crash. A replayed instruction runs for real, so one that published, deployed or changed a database would have done it a second time. A restart now resumes a turn that was interrupted, re-sends your message only when nothing of it had reached Claude yet, and sends nothing at all when the chat was simply idle.

## [0.23.23] - 2026-10-30

### Fixed

- **Long chats no longer slow down while the AI is answering**: since 0.23.13 every streamed update, ten a second, redrew the whole conversation and parsed all of its Markdown again, so the longer the chat the slower PPM got. Only the message being written is redrawn now, and opening a chat draws each message once instead of twice.
- **Switching projects no longer loads more of every chat's history each time**: a chat came back scrolled to its top after its project was switched away, which read as the reader scrolling up and fetched another page of older messages on every switch back — so each switch made the next one slower. Chats now come back where you left them.
- **Switching tabs and projects and typing a `/` command are quicker in long chats**: the row of actions under each answer no longer redraws whenever anything in the chat changes, the tab bar no longer forces the whole page to be laid out each time its tabs change, and the message navigator no longer measures the conversation while it is closed. Times like "5m ago" now update by themselves.
- **A question from Claude often showed only after the chat was stopped.** Claude Code asks with an AskUserQuestion card, or for a tool approval outside bypass mode, and then sends nothing until it is answered, but PPM handed the question to the chat only when Claude Code's next message arrived. When that never came, the chat sat on "thinking" until it was cancelled, and the card appeared for a turn already over — 7 of the 10 questions in one week's session trace. The question now shows the moment Claude Code asks.

- **The chat's effort said High while every Claude turn ran at Max.** Claude Code lets `CLAUDE_CODE_EFFORT_LEVEL` override the effort PPM asks for, from the environment or from the `env` block of a Claude Code settings file such as `~/.claude/settings.json`, and a `maxEffortLevel` there caps it; neither showed in PPM. The model chip now shows the effort the turns actually run at, with a warning sign when something outside PPM decides it, and its picker says what overrides your pick and where it is set — `CLAUDE_CODE_EFFORT_LEVEL=max in ~/.claude/settings.json`, say — while keeping your pick for when it is removed. It also says when the model cannot run the level picked: Extra and Max run as High on a model without them, and Haiku takes no effort level at all. The answer comes from the Claude Code process at the start of each turn; before a chat's first message PPM reads the same settings files. **Settings → AI Provider** shows the same warning under the default Effort.

## [0.23.22] - 2026-10-30

### Added

- **`ppm.log` now answers "why is PPM using so much RAM" by itself, with nothing to turn on.** A summary every 30 minutes names this process, its children by program, the biggest child branches with the chat session each one serves, the busiest routes and the open sessions, terminals and LSP servers; a warning goes out the first time memory crosses each threshold, and a line marks every Claude or Codex subprocess starting and exiting. Route names are logged with ids, paths and tokens replaced.

- **`PPM_MEM_DIAG=1` records more:** private bytes, handles and every child process with the chat it belongs to, the edge forwarder writes its own `mem-diag-edge.log`, and `scripts/mem-diag-report.ts` lines memory growth up against what was spawned and what was served.

### Fixed

- **The server leaked about a transcript's size of memory every time a chat tab opened, until the machine ran out.** Reading a file through Bun's file stream never gave the memory back, so a day of tabs reconnecting took the server to 25 GB and every new Claude session died at start. Transcripts, chat images, the app's own files, downloads and imported files are now read and sent in a way that returns it.

- **A video or audio file asked for in part (seeking) was sent from that point to the end instead of just the part asked for.**

- **Push could not be turned on in Brave, and the pane said only "Registration failed - push service error".** Brave delivers push through Google's service and keeps it off until "Use Google services for push messaging" is turned on in brave://settings/privacy; the pane now says so, and to restart Brave and turn push on again. In other browsers that cannot reach their push service, the pane names the service (Google's for Chrome, Mozilla's for Firefox, Apple's for Safari) and what may be blocking it, and gives up after a minute: Chrome never answers on a network that blocks Google's service, which left the switch stuck for good. Firefox with `dom.push.enabled` off in about:config is told to turn it on. The message stays under the switch instead of in a toast that was gone in four seconds, and while the browser registers the pane says it is waiting, which just after the browser starts takes about half a minute.

- **Brave was listed as Chrome among the devices that get push.** Brave's user agent is Chrome's, so "This device" and the saved device both said "Chrome on macOS", and a Mac with push on in both browsers showed two identical rows. The name now says Brave. A device turned on before this keeps its old name until push is turned off and on again in it.

- **A Claude chat's "Chat completed" notification quoted the previous turn's answer.** Claude keeps one stream for every turn of a session, and the answer a notification quotes was reset only when that stream started or a tool ran. So a follow-up's notification began with the last turn's text — after a long answer it held nothing else — and a turn that wrote nothing quoted the previous answer as its own. Each turn now quotes only what it wrote.

## [0.23.21] - 2026-10-26

### Fixed

- **A pending AI question no longer takes focus back**: two chats waiting on questions side by side can each be answered, and the chat above a question can be scrolled up to read.

## [0.23.20] - 2026-10-26

### Fixed

- **On Windows the server no longer freezes for up to a minute and gets restarted**: PPM started from autostart now runs at normal memory and disk priority.
- **Stall logs now say what the server was waiting on**, so the cause of a freeze is on record after a restart.

## [0.23.19] - 2026-10-26

### Fixed

- **A maximized or snapped window no longer shows its title bar at the bottom** after a reload.

## [0.23.18] - 2026-10-24

### Fixed

- **Web preview tabs follow navigation**, keeping Reload, Copy URL and Open in browser on the current page.

## [0.23.17] - 2026-10-23

### Fixed

- **Codex can ask and wait for your answer in Default mode**, then continue the same turn without switching to Plan.
- **Codex async questions now show selectable answers**, retain their answered state after reload, and send replies back to the conversation.

## [0.23.16] - 2026-10-22

### Fixed

- **Renewing a Claude sign-in no longer cuts a running chat short.** PPM now renews an account's token while nothing is running on it and moves idle chats onto the new one, so "Token refreshed — retrying" no longer appears mid-answer and subagents are not killed by it.
- **Reconnecting no longer covers the chat.** Returning to a phone tab keeps the chat readable; a small pill appears only if reconnecting takes longer than 800 ms, and turns into "Connection lost" with Retry after 8 s.

## [0.23.15] - 2026-10-22

### Added

- **The AI can work on your saved databases without ever seeing their passwords.** Every connection with **Available to the AI chat** on (the default; it is in each connection's settings) is offered to Claude and Codex through three tools PPM serves itself, so the AI never holds a password, URL or key.
  - **`db_query`** reads. Its SQL runs in a read-only transaction on every connection, readonly or not, so it cannot change anything, and the rows reach the AI marked as data, not instructions.
  - **`open_query`** opens a Query tab beside the chat holding a script the AI wrote, on the right connection and database. Nothing runs until you press Run.
  - **`db_execute`** changes data only once you approve it. A card in the chat shows the connection, the AI's reason and the exact SQL, and **Run once** runs it after you type PPM's password; you are notified as for any approval. It runs in one transaction: a statement that fails, or a number of rows changed other than the one the AI said to expect, rolls all of it back. MySQL and MariaDB commit a CREATE, ALTER, DROP or TRUNCATE by itself, with everything before it, so there the card says which statements cannot be rolled back before you approve, and the result says which were kept. A readonly connection can be changed this way too, for that one script. Declining, sending a message, pressing Stop or not answering within 10 minutes runs nothing.
  - **Run with write access (once)**: a Query tab on a readonly connection whose script was refused as a write now offers to run it once with write access, after PPM's password — which is how a script the AI opened for you runs on a readonly connection.
  - Everything the AI ran is in the query audit log as the AI's, and in the Query tab's History with the agent badge.
  - Inside an AI chat, `ppm db tables`, `schema`, `data`, `query` and `run` refuse and name the tool to use instead, so the AI cannot step around a switch in **Settings → Tools** or an approval through its shell; with the tool switched off, the chat is told the database is closed to it. At your own terminal nothing changes.
  - PPM's password is the one you sign in with. It confirms that you, at the screen, want the change; it is not a secret from an agent running as your user, which could read PPM's own files.

- **The AI can show you the app it is running, read your terminals, and type a command for you to run.** Three more tools in **Settings → Tools**, on by default, for Claude and Codex:
  - **`open_url`** (Show running apps) opens a server running on PPM's machine, such as the dev server the AI just started, in a tab beside the chat. From another device it goes through the Tailscale forward you already have for that port, or a private one PPM starts, which only your own Tailscale devices can open and which stays in Port Forwarding until you stop it. PPM never makes a public link for it, starts private forwards for four ports of a chat at most (forward any more yourself in Port Forwarding), and opens only that machine's own servers, never other sites.
  - **`read_terminal`** (Read terminals) reads what PPM's terminals in the chat's project printed, as the screen shows it, so you need not paste an error into the chat. What it reads reaches the AI marked as data, not instructions.
  - **`run_in_terminal`** (Type commands) opens a terminal in the dock with a command typed at the prompt, for a step that needs your password or your eyes, such as `sudo apt install`. Nothing runs until you press Enter, and the command must be one line you can read in full. When the new shell starts by asking a question of its own, such as an update's `[Y/n]`, nothing is typed and the AI asks you to answer it first. Once you have run it, the AI can read what it printed.
  - Each call is a card in the chat, such as "Open app localhost:5173/" or "Type in terminal sudo apt install ffmpeg".

- **Settings → Tools turns each of PPM's own AI tools on or off.** One switch per tool — Open files, Show pages, Show running apps, Read terminals, Type commands, Read databases, Open Query tabs and Change databases — for Claude and Codex alike, in place of the single "Let the AI open tabs in PPM" switch, whose choice Open files and Show pages keep until you switch either. Every other tool starts on. A new chat gets only the tools that are on; turning one off also stops it in chats already open, and with Change databases off the AI is told to hand you the script in a Query tab instead.

- **Share a design for review.** Share for review makes a link anyone can open without a PPM account; reviewers pin comments and reply to each other, and their threads land on your canvas to answer or send to the AI. Each link has its own expiry, revoke and "Update to latest", and you can edit the message before it goes into the chat. (An older build drops comment replies the next time it saves.)
- **Notifications for reviewer comments**, at most once a minute per link ("Reviewer comments" in Settings → Notifications).

### Fixed

- **Security: HTML in chat, Markdown, Mermaid diagrams or `.docx` previews could run script in PPM's page and read your sign-in token.** It now goes through an allow-list; ordinary formatting still renders.
- **Security: anyone who could reach a development server could stop it** through `GET /api/debug/crash`; it now needs sign-in and `PPM_DEBUG_CRASH_ROUTE=1`.
- **Long-pressing an element on a design canvas sometimes closed the comment form as it opened.**
- **A chat that had changed a few thousand files slowed all of PPM down while its changes bar was worked out.** The bar asked for its list again every time the transcript moved, and every answer re-read and re-diffed each file the chat had changed: two to three minutes on a session with 1,923 files, a new ask about every minute, and every other chat, Source Control and the session list waiting behind it. The list is now worked out only once you open the changes bar, its Review button or a turn's pill; until then the bar says how many files changed. From then on PPM keeps it and sends the row of each file the agent has just changed, so the bar, the pill under each answer and an open Review tab stay current without asking again, and the bar's refresh button works out again only the files that moved, in milliseconds. The first list of such a chat still takes a while, without holding up anything else. Past 500 changed files, the bar lists the 500 changed last instead of the first.

- **Inline blame showed nothing in a project folder that holds several repositories.** It asked git in the folder itself unless the right repository was picked in Source Control; it now blames each file in the repository that holds it. A diff tab opened from Git Graph on such a file also no longer says "No content changes" or "not a git repository".

- **Scrolling up past a compaction showed "File not found" in a chat whose session had changed folder.** Claude Code names the transcript in a compaction summary after the folder the session was started or resumed in, so a session resumed in a subfolder (a bot reopening it inside a checkout, say) pointed at a project folder that was never created. When the file a summary names does not exist, PPM now looks for that session's transcript in the folder of the chat's own project instead, and in no other project's.

- **Remote Desktop on Wayland showed a solid green or black picture on a host without a GPU encoder.** It happened on a fresh Ubuntu 24.04 with GNOME (#48). The software encoder splits each frame into slices, and PPM sent every slice to the browser as a frame of its own, which no browser can decode. Slices of one frame now travel together. The same fix repairs the Android viewer on a host without a hardware encoder, and makes Remote Desktop on an X11 host without one respond about a second sooner: it had avoided the split by encoding many frames at once, which held each frame back by about a second on a 24-thread machine.

- **Remote Desktop on Wayland no longer needs gst-plugins-bad, and notices GStreamer packages installed while PPM runs.** A host with the software encoder but not that package passed the checklist and then lost every session at start to `no element "h264parse"`; PPM no longer uses that element. And PPM looked for GStreamer elements once per run, so a GPU encoder installed afterwards was ignored until PPM restarted, although the checklist says it re-checks automatically. It now looks again until nothing is missing, and at the start of every session. Once the host is ready, the Remote Desktop window also stops re-checking it; it used to re-check every two seconds for as long as a session lasted.

- **Login with Claude could refuse the code you pasted, and then refuse every retry.** The code Claude shows ends in `#` and the id of the sign-in link it came from. PPM dropped that part and paired the code with the newest link the dialog had opened, so a code from an earlier tab (a second Login with Claude, or a tab left open) failed with "Code challenge failed", and the link it had used was then spent, so every Connect after that said "Invalid or expired OAuth state". The code is now matched to its own link, a refused code no longer spends the link, and a link PPM no longer holds (older than 10 minutes, or from before a restart) takes the dialog back to Login with Claude with a message saying so. Signing in again from an account's card no longer reports a plain success when Claude signs in a different account: that account is kept, and the message names the one that is still signed out.

## [0.23.14] - 2026-10-08

### Added

- **Designs open in a floating window on a desktop**, canvas on the left and the chat in a column on the right whose width you can drag (280–440px, remembered). Closing the window closes the design; Settings → Design → *Open designs in a window* turns it off, and a phone still shows a design full screen.
- **A window dock in the status bar.** Every floating window gets a chip, in the order you opened them: in front, behind or minimized at a glance, with a dot while an AI turn runs. Minimize now sends a window there instead of shrinking it to its title bar; when the bar is full, `+N` (or a right-click on the dock) lists every window with search, close and Minimize all.
- **Windows snap to the right side**, from a title-bar button or by dragging a window past the right edge, and a double-click on the title bar maximizes it.

### Changed

- **A narrow chat stays readable.** Below about 420px wide the review bar, the history bar and the composer chips shrink to icons, with the names in their tooltips, and the chips stay on one line. The model chip shows "Opus 5.5" instead of a raw id like `claude-opus-5-5`.
- **The running-agents bar is one line** however many agents run: their avatars, how many are running and done, and the first one's current step. Tap it for the list, or with one agent, for its session.

### Fixed

- **Sending a chat message did nothing on a plain-HTTP address, such as a LAN IP.** Since 0.22.3 the message left the box and was never sent, with no error on screen: the send asked the browser for `crypto.randomUUID`, which a browser offers only on HTTPS or localhost. Dropping files into the OS File Explorer on such an address failed the same way. Both work there again; Tailscale, tunnel and localhost addresses were never affected.

## [0.23.13] - 2026-10-08

### Added

- **One click installs what Settings used to give you commands for.**
  - **Settings → Design** installs the suggested design skill, ui-ux-pro-max 2.15.0, for each design provider you use (Claude's `~/.claude/skills`, Codex's `~/.agents/skills`) and names it in your design instructions. The result is the same as running `uipro init --global`, checked file for file, from a download pinned by checksum; a skill folder that is already there is left alone. Its scripts need Python 3, and PPM says so when the machine has none. The commands are still there under "Install it yourself instead".
  - **Settings → Language Servers** and the editor's missing-server dialog install clangd and the Lua server by downloading the project's own release (pinned by version and SHA-256, and started once to check it runs on this machine), and Solargraph with the machine's Ruby, all into PPM's own folder; Remove deletes them again. Every server in the list now has an Install button wherever the machine can carry it out. Solargraph is not offered on Windows, and says so when a gem needs a C compiler the machine lacks.
  - **Tailscale on Linux** and **Voice Input on a Mac**: a step that needs your password or Homebrew has a button that types its command into a PPM terminal, where you press Enter. For Tailscale one command installs, starts and lets PPM manage it, so the password is asked once; for Voice it is `brew install whisper.cpp`, and the pane carries on once whisper.cpp is there. Nothing runs until you press Enter.

- **The AI can open files and show you the pages it makes, in PPM tabs.** Turn on **Settings → AI Provider → Let the AI open tabs in PPM** and Claude and Codex get two tools. Each opens a tab on the device you sent the message from: beside the chat on a desktop, or in place of the chat on a phone. PPM serves the page itself, so it works the same over a LAN address, the tunnel and a phone. Turning the setting on also turns off Claude's claude.ai Artifact tool inside PPM. It applies to new chats.
  - **`open_file`** opens a file the way you would: code in the editor, at a line when the AI points at one, and HTML, Markdown, images, PDF and CSV in their viewers.
  - **`open_preview`** is for what the AI made: a page, chart, report or mockup. The tab opens and the page loads. The AI then gets the page's script and loading errors, its layout problems, and a screenshot at the size the tab has on your screen, so it can fix what it sees and call again; a tab that is already open reloads in place. Tried with real Claude and Codex: each fixed a page whose chart library 404'd in one round, in 73 s (Claude) and 107 s (Codex) end to end.
  - **HTML previews may load scripts, styles and fonts from a CDN**: cdn.tailwindcss.com, cdn.jsdelivr.net, unpkg.com, fonts.googleapis.com and fonts.gstatic.com. `fetch`/XHR still reach only the files next to the page.
  - **Every call is a card in the chat**, such as "Preview · dashboard.html · 2 problems" or "Opened · totals.ts:20". Its **Open** button brings the tab back after you closed it, from the chat's history, or on another device.
  - If no PPM window is showing the chat, the tool answers at once that nothing was shown and says where the file is, and the AI passes that on.

- **A Logs window in place of Report Bug: read what PPM logged, see what AI made of the errors, and report a bug from the lines that show it.** The Logs button at the bottom of the rail (in the menu on a phone; Logs and Report a Bug in the command palette) opens a window on a desktop and a tab on a phone, with three tabs:
  - **Logs** reads `ppm.log` and its rotated copies, `cloudflared.log` and the consoles of open PPM tabs as one list, sorted into AI & chat, Shell & tools, Server, Extensions, Files, Automation, Tunnel and Browser, each with its count of errors and warnings. Filter by level, tag, text (plain or a regular expression), chat and time (15 minutes, an hour, since the last restart, today, everything kept). Repeats fold into one line with a count, restarts are marked, and new lines arrive live while the window is open: Follow keeps the newest in view and stops once you select lines, so the list holds still while you pick; Pause holds them back. The list keeps its place when you go to Issues or Report and back. Select lines with click, Shift, Ctrl or a drag (on a phone, long-press one and tap the last) and add them to the current chat, a new chat or the report, or copy them; the lines in view can be saved as a `.log` file. A chat's ⋯ menu has Show logs for this chat.
  - **Issues** is the last 24 hours of errors and warnings, grouped by cause by Claude Haiku 4.5 on your own Claude account and labelled a likely PPM bug, your setup, upstream or expected, with why and, where it can, a fix. Info lines are never sent, and secrets, home folders, email addresses and chat ids are removed first. Each issue leads to its lines, into a chat, or to a drafted report. Auto sorts new patterns at most every ten minutes and only while something is looking at them; the Logs button shows a red count of likely bugs, which can be switched off.
  - **Report** turns the chosen lines into a GitHub issue for hienlh/ppm: a title, labels, what happened, steps and what was expected, written by you or drafted by Claude from the lines, each snippet with 5 or 20 lines of context either side if you want them, and your environment. Home folder, email addresses, chat ids and project names can be masked, secrets and quick tunnel addresses always are, and the preview marks every masked spot. Nothing is sent from PPM: Open GitHub issue opens GitHub with the report filled in for you to read and submit (copying the body instead when it is too long for a link), and open issues that look like the same problem are listed beside it.
  - The login screen's Report Bug opens a GitHub issue holding only the PPM version and browser, since the Logs window needs signing in. `/api/logs/recent`, the log tail it used to read, needs signing in now too.

- **Log levels, and a log that records what PPM did.** Every line in `~/.ppm/ppm.log` now carries one of `DEBUG`, `INFO`, `WARN`, `ERROR` or `FATAL`, and `ppm logs --level warn` shows only that level and above (with `-n` and `-f` too). `INFO` is the default; `ppm config set log_level debug` turns on the detail without a restart, and `PPM_LOG_LEVEL` pins a level for one process.
  - Every HTTP request is logged once, with method, path, status and time — a change at `INFO`, a read at `DEBUG`, a failure at `ERROR` with the message it returned (and the stack when a handler threw) — and every WebSocket opening and closing. Secrets in query strings and preview tokens in paths are cut out.
  - Settings changes (the field names, never the values), database creation and migrations, server start-up and shutdown are logged; a database that will not open and a port that will not bind are `FATAL` before the process exits.
  - Each part of PPM now records what it did: every chat turn's start and end with its outcome (`success`, `aborted`, `error`, …), account token refreshes and accounts taken out of rotation, git writes (commit, push, branch, merge, …), terminals opening and exiting, Remote Desktop and Android sessions, language servers, database pools, SSH tunnels and import/export jobs, extensions (including their own console output), Task Manager kills and signals, and the supervisor's restarts, upgrades, tunnels and PPM Cloud connection — a server that keeps crashing and is given up on is `FATAL`.
  - A helper process that dies on its own — ffmpeg, the emulator, a language server, the Codex app-server, the WebRTC relay, the extension host — is an `ERROR` with the last of its output, where it used to vanish without a trace. Failures that were caught and dropped are logged, and one that repeats on every poll is logged once and then at `DEBUG`.
  - The log used to be 81% one streamed SDK event, which rotated everything else out within about nine hours. Per-event chatter is `DEBUG` now, and chat text, tool output and shell commands, some of which used to be written into the log, are not logged at all. Accounts are named by id, never by email.
  - `/api/logs/recent` (the old bug report's log tail) returns only `INFO` and above, and a Telegram bot token, an ntfy topic and a Remote Desktop stream name are redacted like the other secrets. A bug report also drops a quick tunnel's address, which lets anyone reach the forwarded dev server.
  - CLI commands write their log lines to stderr, so a command's own output (`--json`, a pipe) stays clean.

- **Settings → Remote Access → Tailscale: PPM at a private address on your tailnet, with an on/off switch.** Turned on, PPM answers at `https://ppm.<your-tailnet>.ts.net` on every device signed in to your tailnet: a Tailscale Service hosted by this machine, with a real certificate and nothing opened to the internet. Tailscale decides most of the setup in its admin console, so the pane walks through it and checks each step itself: install Tailscale, let PPM manage it (Linux), sign in, turn on MagicDNS and HTTPS, tag the machine, and create the service. Each step links to the page that does it and turns green on its own once Tailscale reports the change. Signing in happens in the pane, with the sign-in link and a QR code so a phone can finish it, and a bottom sheet on a phone.
  - Once on, the pane says whether an admin still has to approve this machine as the service's host, and gives the `autoApprovers` snippet that makes that automatic. When it is live, the address can be copied, opened or shown as a QR code.
  - The address survives restarts and reboots: Tailscale keeps it, and PPM puts it back at start-up if it went missing. A `svc:ppm` set up by hand before this shows as on.
  - It never takes over a name that already points somewhere else without asking, turning it off clears it only while it still points at PPM, and turning it on needs PPM's password to be on, since anyone in the tailnet could otherwise open PPM. The name (`ppm`, `ppm-mac`, …) can be changed while it is off.

- **Forward a dev server and open it in a PPM tab, over Tailscale or Cloudflare.** Forward, in the sidebar's Port Forwarding panel, offers Tailscale (`https://<machine>.<tailnet>.ts.net:<port>/`, reachable from your tailnet only, at a URL that stays the same from one forward to the next) or Cloudflare (a public link), and Open in a tab shows the page inside PPM, with its toolbar under the thumb on a phone. Both go through a small hop on the host that makes the request look local to the dev server: Vite 8 listens on `[::1]` only and refuses a Host that is not localhost, so forwarding a Vite server with its defaults used to fail either way. A page that refuses to be framed (Rails and Django do by default) still shows in the tab: the hop lets the address PPM is open at frame it, and every other site is still refused. A Tailscale forward lasts as long as the `tailscale serve` process PPM runs for it, and PPM stops those when it exits, so a restart leaves no dead handler behind (only a `kill -9` of PPM itself can).

- **Every file a chat changed, in one place, like Cursor's review.** A bar above the composer reads "N files changed +X −Y" for the whole session, across all its turns — the chip under each answer still covers that turn only. It opens into the file list (a bottom sheet on a phone), and Review or any file opens a Review tab that goes through the changes block by block, the way Cursor and Zed review an agent's edits: each block sits in place in its file, compared with the state the file was in *before the session first touched it*, and is kept or reverted right there. That is not git: an uncommitted edit from before the session is not counted as the session's, and a file edited in three turns is one set of blocks. The tab follows the chat while it runs and works on its own after a reload.
  - PPM keeps that "before" itself, under `session-baselines/` in its directory, because nothing else has it: Claude Code's transcript drops a tool's `originalFile` above ~10 KB (kept at 9.8 KB, gone at 13.6 KB), and an Edit's `old_string` is a fragment. Claude's copy is taken by a PreToolUse hook just before the write, in every permission mode, sub-agents included; Codex applies a patch before PPM hears of it, so its "before" is the patch reverse-applied to the file. The first copy wins, a file over 5 MB or binary is listed without a diff, credential paths are never copied, and a session's copies go when it is deleted or after 30 days without a change.
  - Files a Claude session changed with shell commands are listed too — a `cp`, a `sed -i`, a `printf >>`, a formatter, a `git checkout --` that threw a change away. PPM runs `git status` just before and just after each command in the repositories it can reach (its directory, the ones it `cd`s into or names, and the ones the session has written in), about 6 ms each, and a file whose status or timestamps moved in between is one the command changed. Its "before" is read ahead of the command when git already listed the file, and from HEAD otherwise. An edit committed in the same command is still found. A file git ignores or one outside any repository is not, and the list says so. Codex's shell commands are not followed yet.
  - A session from before this falls back to git HEAD for the files its transcript names, inside the project only, and says so above its blocks.
  - **Keep or revert, block by block.** Keep (Y) leaves a change and moves on; Revert (N) writes the block's original lines back to the file on disk at once, byte for byte (line endings and a missing last newline included), and leaves what it put back in place, dimmed. Every answer can be undone from a toast for 5 seconds, and a decided block has Change, which opens it again or undoes its revert later. J and K move between blocks across files; Keep file and Revert file… (confirmed first) answer a whole file, and a binary or very large file is only answered whole; Keep all remaining keeps everything still open. Lines are coloured like the chat's code blocks, with the changed part of each line marked. On a phone the tab shows the file in focus with Previous, Revert, Keep and Next under the thumb and the file list in a sheet; in a narrow split the list folds behind an "N files" button.
  - **Answers are kept on the server**, so a phone and a desktop agree and a reload loses nothing. An answer applies only to the version on screen: a file the agent changed while you were reading it is left alone and drawn again. A file whose blocks are all kept is marked reviewed and leaves the bar's totals behind one "N reviewed — Show" row, as a checkbox or "Mark all reviewed" in the bar does; the bar shrinks to "All N files reviewed" once nothing is left. If the agent changes a reviewed file again it comes back as "New since review" with only the new blocks open.
  - **Each block names the turn that wrote it.** A chip on the block ("Turn 2 · 14:03") opens the prompt that asked for the change, with Copy prompt and Show in chat, which brings the chat to the tool call and flashes it; a block two turns wrote names both. PPM records each file's state just before and just after every call that writes it — a file tool, a shell command, a Codex patch — as small deltas beside its "before", and works out which call put each line in the way `git blame` walks commits. A change no call made, such as your own edit or a formatter, names no turn.
  - **Keep, revert, or revert a whole turn from the chat.** The pill under each answer says how that turn's edits stand ("3 edits to review", "Kept", "2 reverted"), and its tray — a sheet on a phone — keeps or reverts each edit, keeps them all, or opens the Review tab. Revert turn… shows first what it will do: what goes back in which file, a file the turn created removed, and any line a later turn changed again named and left alone ("app.ts line 2 stays as it is — Turn 2 changed it again."). It writes nothing if a file changed since that preview, leaves alone one that changes while it writes, and Undo puts it all back.

- **Add selected code to chat.** Select code in the editor and Monaco's own yellow lightbulb offers Add to current chat and Add to new chat, in the same menu as a language server's quick fixes and refactorings (Ctrl+. opens it too). Selecting does not open anything by itself. The chip carries the file path, the selected line range and the editor's current text, unsaved edits included. When the line has no room for the bulb, Monaco puts it in the glyph margin left of the line numbers, which standalone Monaco turns off; it is now on, two lanes wide, with the bulb centred in it instead of pressed against the editor's edge, and the line-number column reserves three digits instead of five so the code starts where it did (2px further right). A click anywhere on the bulb opens the menu and keeps the selection.

- **Add a terminal selection to chat.** Select text in a terminal and Add to current chat and Add to new chat appear right under it, as the editor offers them for a code selection (and as Cursor shows its Add to Chat). Either one adds the selection as a "Terminal selection" chip without sending anything, and clears the selection. On a phone, select in select mode; the buttons are finger-sized.

- **Fix with AI and Explain with AI on errors and warnings in the editor.** Every error and warning offers both, the way Copilot's Fix and Explain do (Cursor has the first as Fix in Chat): in the lightbulb menu beside the language server's own quick fixes, each marked with a sparkle, and Fix with AI also as a one-click action in the problem's hover, next to Quick Fix. When they are the only fixes on offer, the bulb itself is a sparkle. Either one opens a new chat and sends the request at once: each problem with its line, column, source and code, then the code three lines either side as the editor has it, unsaved edits included. Explain asks for an explanation without changing any files. Hints and infos are not offered. TypeScript and most other languages report errors only while the language server is on (LSP in the editor toolbar); Monaco's own JSON and CSS checks report them either way.

- **Reply to a user or AI chat message.** Select Reply to quote a completed message while keeping your draft and attachments. Quotes reach the AI on normal and mid-turn sends, survive history reloads, and remain readable if their source is unavailable. Reply drafts recover after reload or rejected sends; quote cards jump to a uniquely identified original message.

- **The database sidebar is now a DBGate-style workspace, for SQLite, PostgreSQL, MySQL and MariaDB.** It was a list of connections, a table list and a read-mostly grid. It now follows DBGate's screens, one area at a time:
  - **Connections**: a connection tab with General, Advanced, SSH Tunnel and SSL pages; Test shows the server version and its databases. A connection can **ask for its password** instead of storing it (Database Log In holds it until Disconnect), be limited to a list of databases, set the isolation level and a query timeout. The sidebar shows CONNECTIONS above TABLES, VIEWS, FUNCTIONS, with folders, status, filters and menus.
  - **MySQL and MariaDB**: the `mysql2` driver installs from **Settings → Database Drivers** (or `ppm db driver install mysql`) rather than shipping in the binary; SSH tunnels use `ssh2` the same way.
  - **Data grid**: DBGate's filter row and filter syntax with Set filter, Filter multiple values, Choose value and Lookup dialogs and a Filters panel; sort on several columns; 100 rows at a time with Fetch all; a Columns panel; the Rows / Count / Sum label.
  - **Editing**: edit cells, add and delete rows, undo and redo, then **Save** shows the script and runs it in one transaction. Deleting a row other rows still point at offers **Delete references CASCADE**.
  - **Form view (F4), Cell data and References**, including following a foreign key from a cell.
  - **Copy advanced** in nine formats, **Generate SQL** (INSERT / UPDATE / DELETE) from selected rows, and **Export ▾** of the current view as CSV, TSV, JSON, NDJSON, SQL, XML or XLSX.
  - **Structure tab**: add, change, rename and drop columns, keys and indexes with a preview of the DDL; new tables. SQLite changes that `ALTER TABLE` cannot express rebuild the table in SQLite's 12 documented steps.
  - **Import/Export tab**: export several tables at once (one file each, one XLSX workbook with a sheet per table, or a zip) and import CSV, JSON or JSON-lines files into new or existing tables, as jobs you can stop.
  - **Query tab**: runs a script one statement at a time with a **Messages** tab and a **Result** tab per statement, marks the line that failed, can go on past an error, **Stop** cancels the running statement on PostgreSQL and MySQL / MariaDB, a row limit per tab, EXPLAIN, **Format** (Shift+Alt+F: the script laid out by `sql-formatter` in the engine's own dialect, a MySQL `DELIMITER` block left as typed), a **History** panel read from the query audit log, and Ctrl+S to save the script as a `.sql` file.
  - **On a phone**: the tree is a drawer, menus open on long-press as bottom sheets, filters and columns are sheets, a tapped row opens as a form, and Run sits in the thumb zone.

- **Source Control, a new Review changes tab and the Git Graph now work as one flow: stage block by block, review, commit.** The three show the same changes, the same staged blocks and the same commit message, and an action in one shows in the others straight away.
  - **Source Control** lists every changed file in one Changes group — staged, unstaged and new together — each with a checkbox (ticked, partly ticked or empty), a dot per block (green once staged), its +/− and its status letter. The branch row always says where the branch stands and offers the one action it needs: Push ↑n, Pull ↓n, Sync, Publish for a branch with no upstream, or Synced. The commit box adds Commit and push, Amend last commit, Commit with sign-off and Undo last commit (only while that commit is not pushed; its message goes back in the box). A merge, rebase or cherry-pick that stopped part way shows a banner with Abort and Continue, each conflict gets a Resolve that opens the conflict editor, and ticking a file that still has conflict markers asks first. Stashes (apply, pop, drop) and worktrees fold out below. On a phone the rows are 56 px, the checkboxes 48 px, and the commit box sits at the bottom, under the thumb.
  - **Review changes** goes through what you have not committed block by block, the way the chat's session review goes through an agent's edits: Stage (Y), Discard (N), or Lines… (L) to stage single lines. J and K move between blocks across files, and the commit box is in the tab. A binary, very large or renamed file is one block for the whole file. Clicking a file in Source Control opens it here. On a phone the tab shows one block at a time with Discard and Stage at the bottom, and the file list and the commit box in sheets.
  - **Git Graph** takes the app's colours, icons and font. A commit opens in an inspector on the right — an overlay below 900 px wide, a bottom sheet on a phone — with Checkout, Branch…, Cherry-pick, its message and its files, each with its own file-type icon. The Uncommitted changes row opens the commit box with a checkbox per file, and Review. The toolbar picks which branches are drawn, searches by message, author or hash, lists stashes and worktrees, and has Fetch, Pull ↓n and Push ↑n. A branch, tag or stash changed outside PPM, in a terminal for example, shows within the 5-second refresh instead of waiting for Refresh.
  - **One commit message per repository**, kept on the server: what you type in one of the three boxes appears in the others, it survives a reload, and a commit from any of them clears all three.
  - **A discard can be undone.** Discarding a block or a file shows a toast with Undo, and a discarded block keeps its Undo in the Review tab. git keeps nothing of a discarded change, so PPM keeps a copy for a day, up to 100 per repository, under `git-discards/` in its directory. Undo refuses rather than overwrite anything changed since; a file over 20 MB is not copied, and its discard says it cannot be undone.
  - **Every view follows a change at once.** A git action made through PPM's git routes — everything in Source Control and the Review tab, and in the Git Graph its commit box, its toolbar and applying, popping or dropping a stash — tells Source Control, the Review tab, the Git Graph, the status bar and the file tree's colours to look again. The Git Graph's commit, branch and tag menus still run git themselves, and are seen at the next poll at the latest. After the Git Graph's Fetch, Pull or Push the status bar used to wait up to 10 seconds for its own poll; it now follows in about 0.6 s. The Git Graph's Fetch goes through PPM for that reason, and fetches every remote with prune.

- **Push notifications to your phone or computer, switched on per device in Settings → Notifications.** It is standard Web Push: Chrome and Android deliver it through Firebase Cloud Messaging, Firefox and Safari through their own services, and PPM signs each push with its own key, so there is no Firebase project to set up. A notification says what happened and on which machine, with the detail worth reading without opening PPM — the end of the answer, the command waiting for approval, the question asked — and tapping it opens that session in the PPM window already open, or in a new one. A session has one notification at a time: a newer one replaces it. Push needs PPM on HTTPS or localhost, and on iPhone and iPad it works only once PPM is added to the Home Screen; the pane says which applies. Every device that receives push is listed with when it last got one, Send a test and Remove.

- **Settings → Notifications decides what is sent and when, for push, Telegram and ntfy alike.** Each kind can be switched off (chat finished, needs approval, AI has a question, scheduled run, Jira). By default a notification waits a minute and goes out only if the chat is still unread by then: opening it on any device, or answering the approval, cancels it. "Right away" sends at once.

- **Connect Telegram in one tap.** Connect Telegram makes a single-use link (with a QR code on a desktop); opening it in Telegram and pressing Start connects that chat — no pairing code to copy, and PPMBot does not have to be on. The pane walks through creating a bot with @BotFather, and a token is checked with Telegram before it is saved, so a mistyped one is refused with Telegram's reason instead of failing silently later. Telegram messages carry the same detail as push and link to the session.

- **PPMBot has a Telegram bot and chats of its own, set up the way Notifications are.** Settings → PPMBot → Telegram now has the same parts as Notifications → Telegram: the bot token with the steps to create a bot in @BotFather (checked with Telegram before it is saved), a switch that turns PPMBot on and says whether it is running, the chats that can use PPMBot with Disconnect, and Connect Telegram with a single-use link and a QR code. There are no pairing codes any more: Connect Telegram is the only way in, as with Notifications, so nothing waits for approval, and a chat that writes to the bot without being connected is told once where to connect it. Notifications and PPMBot used to share one bot and one list of chats, so connecting a chat for alerts also let it command PPMBot, which runs tasks on this machine, and alerts arrived in the middle of PPMBot conversations. Now a chat connected in Notifications gets alerts and nothing else, and a chat connected in PPMBot can use PPMBot and gets no alerts. Controls are 44 px on a phone.
  - Upgrading leaves nothing behind: every chat that got alerts still does, and a PPMBot that was on keeps answering on the bot it used, with a note in both panes suggesting a bot of its own. A PPMBot that was off starts with no bot. PPMBot's token is stored outside the config object, so nothing that shows config can reveal it.

- **Notifications through ntfy**, on ntfy.sh or a server of your own. Enter the server, a topic (PPM suggests one that is hard to guess) and, for a server that requires sign-in, an access token; PPM checks that the address answers as ntfy and that the server accepts the token before saving, and saving a different server in Settings drops the token saved for the old one instead of sending it to the new one. Every phone or computer subscribed to the topic gets the same text as push, with a tap that opens the session; an approval or a question goes out at ntfy's high priority. ntfy has its own switch, Send a test, a link to the topic and a short guide, including the `upstream-base-url` setting an iPhone needs to get instant alerts from a self-hosted server.

- **The System Monitor's Apps page works on Windows.** It used to say "This host does not list desktop applications". An app is now what Task Manager's Apps group shows — a process owning a visible, titled, top-level window — read over Win32 and named by its executable's own description. The page is sorted by memory, biggest first.

- **The System Monitor's Services page works on Windows.** It used to say the host had no service manager; it now reads the Service Control Manager, with startup type, exit code and pid on the list and this boot's Event Log entries behind each service. One long-lived PowerShell session answers every poll rather than a process per poll.

- **Remote Desktop offers each Windows monitor separately.** Windows listed one display — the whole virtual desktop — so monitors of different sizes streamed as one oversized frame holding area no screen shows. Each monitor is now its own entry to capture and control.

- **An Install ffmpeg button on Remote Desktop's Windows readiness screen.** The checklist used to offer only a `winget` command to type into a terminal. It now runs the install on the host, shows its progress and WinGet's own error, and the re-check picks up the result without restarting PPM.

- **A long chat opens a page at a time.** Opening a chat tab used to parse and render every message since the last compaction, which on a long session is thousands of bubbles and, on the server, minutes of CPU for a transcript in the hundreds of megabytes. History now arrives in windows, and scrolling up asks for the next one.

- **An opt-in server memory monitor, `PPM_MEM_DIAG=1`.** Off unless set. It appends memory use, what grew and a few gauges to `<ppm dir>/mem-diag.log` every 30 seconds, and writes a heap snapshot the first time the heap crosses 1, 2, 4 and 8 GB — for diagnosing a server whose memory climbs.

### Changed

- **PPM's own public link moved from the sidebar's Tunnels panel to Settings → Remote Access, next to Tailscale; forwarding a port stays in the sidebar.** Remote Access has one sub-tab per way to reach PPM itself: Tailscale (the pane as it was) and Public link, which puts the on/off switch first, shows the link with Copy, Open and a QR code, and sets the two kinds of address side by side — a temporary trycloudflare.com one, or your own domain, set up right there. The sidebar panel, now Port Forwarding, opens with one row each for Tailscale and Cloudflare saying where it stands, and Set up (Manage once it is done) opens that service's sub-tab: signing in happens there, never in the panel. Below them it takes a port and a choice of Tailscale (your tailnet only) or Cloudflare (anyone with the link, no sign-in needed), and lists every forward with Open in a tab, Copy and Stop; a tunnel started outside PPM asks before it is stopped, and PPM's own link opens the Public link tab instead of offering Stop. Remote Access and Forward a Port in the command palette open them, on a phone too.
- **A readonly connection is now enforced by the database itself, on every path — `ppm db query` included.** It used to be protected by a check of the SQL text alone, which let a write hidden in a function call through: `SELECT nextval('s')`, `setval`, any function that writes. PostgreSQL now runs each statement inside `BEGIN READ ONLY`, MySQL / MariaDB inside a READ ONLY transaction on a READ ONLY session, and SQLite opens a readonly handle. A statement that ran before on a readonly connection can now fail.
- **Dates and times come back as the database prints them.** `ppm db data` and `/api/db/connections/:id/data` used to turn PostgreSQL timestamps into ISO strings in UTC; they now pass the database's own text through, as `psql` shows it. Anything that parsed the old ISO / UTC form needs updating.
- **`verify-full` (PostgreSQL) and `VERIFY_IDENTITY` (MySQL) now check the certificate's name when the host is an IP address.** Bun did not check the name at all for an IP target, so a certificate that does not list that IP was accepted; it is now refused.
- The separate PostgreSQL viewer and its CodeMirror SQL editor are gone: every connection, and a `.db` file opened from the file tree, uses the same data and Query tabs. `@codemirror/lang-sql` and `@uiw/react-codemirror` are no longer dependencies.
- **Clicking a file in Source Control opens it in the Review changes tab instead of a diff.** Open diff in the file's menu still shows the whole file's diff. The list is now the default view; if you had picked the tree, it stays a tree.
- **The Git Graph's commit details moved from the pane under the graph to an inspector on the right, and the Refs column is gone**: branch and tag labels lead the commit's subject, keep their whole names and take the colour of their line in the graph, the subject being what is cut short. Create worktree, Rebase and Interactive rebase are no longer on the commit menu — rebase is on a branch label's menu, interactive rebase in the command palette, and Add worktree… in the Worktrees menu. Refresh is in the View menu.
- `POST /git/pull` now takes `{ rebase? }` and pulls from the branch's upstream; it no longer takes a remote or a branch. `POST /git/fetch` takes `prune`.
- **Telegram alerts are no longer held back while a PPM tab is open.** They used to go out only when no browser was connected, so a tab left open anywhere — even in the background — meant no alert at all. They now follow the delay and unread rule in Settings → Notifications.

### Fixed

- **A container started from a PPM terminal or chat could restart PPM and end every session.** Under systemd, every process PPM started inherited systemd's notify socket, and systemd believed what any of them told it. `podman run` reports its container's monitor as the service's main process, so PPM "ended" when the container did, and a private `dbus-daemon` reports the service as stopping when it exits. Only the supervisor holds the socket now; the server, the edge forwarder, cloudflared and everything they start no longer get it (#38).

- **The running-agents bar listed every named agent twice, and grew over the chat.** An agent given a name was reported once as an Agent card and again as a teammate, so a session that fanned out to eleven agents showed 22 rows covering the whole conversation. Each agent is one row now, and from four agents on the list scrolls inside about three rows under an "N agents running" header that folds it away: open on a desktop, folded on a phone.

- **Save closed a new database connection's form.** It now stays open, as DBGate's does, as that connection's form: a second Save updates the connection instead of adding another one, and Edit on the connection brings that tab forward when it is in the focused panel. Connect still closes it.

- **Account rotation sent most chats to one account.** A chat kept the account it started on for as long as it existed, so chats resumed days later all went back to it: five landed on one account in a single morning while another sat at 3%. A chat now keeps its account only while that account still holds the chat's prompt cache, which is all that staying saves, and is routed like a new chat once the cache has lapsed. Round-robin also started over at the first account after every restart, and skipped an account whenever another one dropped out of the list; it now carries on after the account it handed out last. And moving an idle Claude chat to another account in the usage panel now applies to its next message, as it already did for Codex, instead of waiting until something restarted the chat's process.

- **A tool call made alongside another one lost its result when the turn ended.** The card showed a tick and nothing in it. Each block of a reply is stored as its own message, so two calls made at once sit in two messages with both results after the second, and the history reload that ends every turn put both results under the second call. Each result now stays with the call that made it.

- **A chat that stopped on an error looked like it had simply finished.** A turn that hit Max Turns (500 steps for one message by default) showed its red line only until the chat reloaded its history, which happens on every reload and at the end of a long turn, and the notification still said "Chat completed". A bar above the composer now says why the last turn stopped — "Stopped after 500 steps (Max Turns)", with where the limit is set — and stays through reloads and reconnects until the next message, with a Continue button that picks the work up again. The notification for such a turn reads "Chat stopped" with the reason. The stop is read back from the session trace, because Claude's own transcript ends at the last tool result and has no record of it.

- **A link into Settings did nothing while Settings was already open.** Open General in the Tailscale pane's password notice and Codex accounts & login in AI Provider did nothing at all, and Manage accounts in the chat's usage panel, or the link from a missing database driver, focused an open Settings window or tab but left it on the pane it was showing. It now moves to the pane the link names.

- **A tap on a Telegram or ntfy notification opened PPM at this machine's LAN address** (`http://192.168.x.x:<port>`) whenever no Cloudflare tunnel was running: plain HTTP on an insecure origin, where the browser turns off notifications, the clipboard and the other permissions PPM asks for, and where you had to sign in again. The link now goes to the tunnel, else to PPM's Tailscale address, else to `localhost`.

- **"Open in PPM" on a scheduled run's notification opened the wrong project.** The link was given the project's path where it needs the project's name, so it fell back to whichever project sorted first.

- **A notification's link opened a Codex session as a Claude chat.** Links now name the session's provider, as the app's own chat URLs do.

- **Extensions could read the Telegram bot token** through `workspace:config:get`. It is now withheld like PPM's other secrets.

- **Scrolling up in a long chat failed with "File too large: 542MB exceeds 256MB limit".** A session that had run for five days reached 543MB and 141 compactions, and "Load previous conversation" refused the whole file on every scroll up, although the part each scroll shows is about 3MB. Only that part is parsed now: the file is scanned as bytes, as far as the end of the part, to find where the part starts and ends. The 256MB bound applies to the part parsed rather than the file.

- **A Codex patch that touched several files counted only the first, and a file it created counted +0.** The chip under the answer and the transcript's change list now name every file in the patch, live and in both rollout formats, and a created or deleted file counts its lines: Codex sends those as the file's content, not as a diff.

- **A refused turn said only "Invalid request sent to the API."** The API reports a refusal as an `invalid_request` error, and the chat showed the generic hint for that error. The CLI's own text in the message says what happened and what to do next (rephrase in a new session, or change the model), and it is now the error the chat shows.

- **A diff on a phone was one changed line between screens of hatching.** The inline view hides the original side in a 35px column, and the diff viewer forced word wrap on it there too, so every original line was many rows tall and the visible side was padded to match. It now stays unwrapped in that mode, as Monaco keeps it itself; the Source Control diff tab had the same problem.

- **Closing or switching a diff no longer throws "TextModel got disposed before DiffEditorWidget model got reset".** `@monaco-editor/react` disposes the two models before the diff editor still showing them; the viewer now detaches them first.

- **A terminal could die with "double free or corruption" the first time you typed in it.** Some terminals are mounted but not on screen: the dock's active tab while the dock is hidden, and on a phone every dock terminal, because the dock is always restored collapsed there. Such a terminal was fitted to xterm's smallest size, 2 columns by 1 row, and that size went to the shell. zsh with a themed prompt corrupts its own memory redrawing that narrow. It then aborted on the first keystroke after the terminal was shown, which could be an hour later and at an ordinary size, so the crash pointed nowhere near its cause. Replaying the sequence against zsh with an oh-my-zsh + oh-my-posh config, 20 of 20 shells left at 2x1 died on that keystroke and none of the shells left at 80x24 did. A terminal is now never fitted below 20x2. The server also drops a smaller size, which covers a browser still running an older bundle. In Chrome against a scratch server, a terminal in a hidden dock gave its shell 2x1 before the fix and 80x24 after, then 140x11 once the dock was opened.

- **The language server's quick fixes never appeared for an error.** The code-action request handed the server an empty list of diagnostics, and typescript-language-server finds its fixes from that list, so with LSP on an error had no Change spelling, no Add import, nothing. Measured against the real server, the same request offered no quick fix with the list empty, and Change spelling to 'answer' plus Remove unused declaration with the two diagnostics it had published. The request now carries the diagnostics touching the range, exactly as the server sent them.

- **The lightbulb menu cut off its longest action** ("Move to a new…"). Monaco sizes that menu to its widest row and expects its 4px padding outside that width; Tailwind's global `box-sizing: border-box` put the padding inside, so every menu was 8px too narrow.

- **New File and New Folder from a right-click menu did nothing.** In the project explorer the name box appeared and was gone about 10 ms later, so the toolbar button was the only way to create a file. Radix hands focus back to whatever held it before the menu opened — the right-clicked row — a moment after the menu closes, and does it unconditionally; the box had already taken focus, reads a blur as "done", and done with nothing typed means cancel. Rename escaped only because its box replaces the very row focus would have gone back to. The explorer window lost the same race another way: its name field focused while the menu's focus trap was still up, so it sat there unfocused and whatever was typed next went to the list behind it. A context menu now leaves focus where the chosen item put it (and still returns it to the row when the item moved it nowhere), and the window's field takes focus again once the menu has closed. In Chrome against a scratch server the box survived 0 of 5 attempts before and 5 of 5 after.

- **The video player's seek bar came and went between two opens of the same file.** A video already in the media cache fires its load events before React has put the element in the page, and React drops them, so the player never learned the duration. It now reads that state from the element whenever the source changes.

- **Dragging the video player's seek bar showed no frame until the release, and then the thumb jumped back.** A drag now seeks as it goes and holds a playing video still until the release (a transcoded stream still waits for the release, since each seek there is a new ffmpeg job), and the thumb stays where it was let go. The spinner fades in after 300 ms instead of flashing over every quick seek.

- **On a phone, a long press that opens a menu no longer closes it when the finger lifts.** The menu opens after 400 ms, but the browser still treats a touch shorter than its own long-press delay as a tap: 500 ms by default on a phone, up to 1.5 s with a longer "Touch & hold delay". That tap landed on the menu's backdrop and closed it. This applied to every long-press menu in the app.

- **On a phone, three controls outside the database screens are now 44 px touch targets:** the drawer's close button (which also had no accessible name), the version line at the foot of the drawer, and a toast's close button. Each was 17 to 32 px; the two close buttons look as they did.

- **Pull failed whenever the branch had diverged from its remote.** git 2.33 and later refuse a plain `git pull` then ("Need to specify how to reconcile divergent branches") unless the repository says how to combine the two. PPM now merges, as GitHub Desktop does, when the repository sets none of `pull.rebase`, `pull.ff` or `branch.<name>.rebase`, and leaves it to git when it sets one.

- **Popping or applying a stash from the Git Graph brought staged changes back unstaged.** It now restores the index too; when the staged part no longer fits, the changes come back unstaged and a toast says so.

- **The conflict editor never showed the file.** It measured the space for the editor while its loading spinner was still up, found none, and never measured again.

- **The Git Graph lost your place every 5 seconds.** Its refresh cleared the selected commit and the search results, and Refresh or loading more commits dropped the branch filter.

- **The Git Graph drew `origin/HEAD` as a label of its own, and listed a branch called "origin".** git 2.48 and later create that pointer on every fetch; it is the remote's default branch, not a branch.

- **The file tree's git colours stood still while Source Control was open.**

- **On a phone, a long-press menu's sheet could be scrolled sideways by 4 px.**

- **An extension panel such as the Git Graph came back in the old theme after its tab moved.** Change the theme, then split the panel, drag its tab elsewhere, or cross between the desktop and phone layouts, and the panel reloaded in the theme it had opened with and kept it until the next theme change. A panel is now told the current theme each time it loads; in Chrome the right theme was in place before the panel's first paint.

- **A Claude chat could be resumed as Codex, answer "transcript was not found" and drop the message.** A session row written while marking a chat unread or claiming an account carried no provider, so every reader fell back to the install's default — which on a Codex-default install was the wrong one. The provider is recorded now.

- **A long chat stopped loading its history and kept the server busy parsing.** Each state update asked the tab to refetch, and the refetch cancelled the one already on its way; on a transcript big enough that an answer takes longer than the gap between asks, none ever finished. Measured on an 85 MB transcript, it took 110 seconds a round and 368 requests piled up.

- **Scrolling up in a long chat could drop the page just loaded, and lose an edit's place.** A refetch that answered after an older page had landed replaced the window with its own stale slice.

- **Two Windows Store apps shared one row in the System Monitor**, because every Store app window is framed by one shared host process. End on either row killed both, and each counted the other's CPU and memory. Each app is its own row now, and a process is counted under one app only.

- **A Windows service could be stopped through the API without the guard that protects critical services.** The guard and the no-op shortcuts read the last listing, which is empty until the page has been opened once and stale after any change — so a direct request could stop RPC or Audio, and a stop followed by a start answered "already running" without starting it.

## [0.23.12] - 2026-10-02

### Added
- Open System Monitor from the command palette on phones and desktops.
- Record session runs and browser console events in a retained trace that can be read back.
- Stream Remote Desktop over HTTP through a WebRTC relay, with Wayland screen capture.
- Run and control an opt-in Android emulator from the browser.

### Improved
- Start a new Claude chat faster by preparing its CLI while the composer is open.
- Open tabs, floating windows, and Settings panes without a spinner once their code is loaded.

### Fixed
- File changes no longer freeze large projects or repeatedly download the file index.
- Large file indexes walk, compress, and search off the server event loop; content search uses ripgrep when available.
- Linux directory watching avoids per-directory descriptors and self-inflicted inotify queue overflows.
- Release binaries include both the extension host and file index workers.

## [0.23.11] - 2026-10-01

### Added
- Settings → Design: your own instructions for every design chat, with `/` to name installed skills; a gear in the sidebar's Designs header opens it.
- Design mode asks a few short questions before the first build when the request leaves key things open, including how many variants to make.
- Design variants: up to five directions per design with a Variant switcher; keep or drop one by asking in the design chat.
- Design systems per app: the first design for an app builds its design system automatically (real CSS, fonts, icons and a component map read from the app's code), with a showcase page and a reminder when it gets outdated.
- Settings → Design → "Apps in this project" declares each app of a multi-app project (separate frontends, a mobile app).
- "Build in new chat" replaces "Hand off to code": one click opens a new chat with the brief and a screenshot of the design attached.
- **The System Monitor works on macOS.** On a Mac it had the Overview and the process table and little else: Services failed with `systemctl` not found, Apps said the host lists no desktop applications, Performance had a CPU and a Memory page and no drives, interfaces, GPU or fans, most CPU rows were em dashes, and memory read **99.7% used** while Activity Monitor said about 80%. Every page now has its Mac counterpart, read from the kernel over `bun:ffi` where it can be and from one shared tool read a tick where it cannot — no root, no helper binary, nothing installed.
  - **Memory is Activity Monitor's.** Used = App Memory + Wired + Compressed from `host_statistics64`, cached files shown apart, swap from `vm.swapusage` — 27.04 GiB against 27.01 from `vm_stat` run through Activity Monitor's own formula. The old figure agreed with `top`, which counts the file cache as used.
  - **CPU**: performance and efficiency cores, per-cluster caches, the top clock from the power manager's frequency tables, threads and open files from the kernel, and the **current clock and package power** from IOReport (no root, as `macmon` reads them), with the SMC's core temperature. The GPU page gets the same: clock against its top state, power, temperature, core count and Metal version.
  - **One page per drive and per interface**: read/write rates, busy time, response time and the APFS partitions of each disk (within 3.6% of `iostat`); every interface System Settings lists plus VPN tunnels and VM bridges, with Wi-Fi signal, link rate and channel from CoreWLAN in 5–10 ms — never `system_profiler`, whose scan stalled the network for 3.8 s. The built-in SSD's temperature comes from its NAND sensor (37 °C, the same as its SMART figure at that moment).
  - **Fans**: each fan's speed with the range its controller keeps it in. A Mac without fans has no Fans page, as on a Linux laptop.
  - **Per-process GPU and disk**: GPU % from each process's GPU time in the registry, disk I/O from `proc_pid_rusage` — another user's process reads as an em dash, not 0.
  - **Apps** are application bundles: a browser with twenty helpers is one row with its own icon, and a widget lists only once its app has a process of its own.
  - **Services is launchd**: the system domain and both of the user's, the GUI session's and the background one's (the jobs `launchctl print` lists, less the running applications' own instances, which the Apps page shows), status, last exit, logs from the job's own files or the unified log since the job started (since boot when it is not running), CPU and memory per job, and start / stop / restart / enable / disable. PPM's own job, every `com.apple.*` job and the whole system domain refuse the actions that would hurt, with the reason shown.
  - The sensor reads are budgeted, because each one stops the server's event loop: 4.1–4.7 ms a tick for the SMC (was 11.5–19 ms), ~4 ms for IOReport, and the SSD every ten seconds.
  - Also fixed on the way: `nettop` now runs with `-n`, so the Processes page no longer sends 18 DNS lookups a tick; and the credential guard compares every protected folder by its real path too, so a PPM directory under a symlinked `/tmp` or `/var` no longer lets a symlink to `ppm.db` through.

### Fixed
- A new chat's first message no longer fails when choosing its account fails; the chat starts on the server's own pick.

## [0.23.10] - 2026-10-01

### Added
- Tap an Agent/Task card, or a teammate row, to open its own live step-by-step session window (desktop) or bottom sheet (mobile), instead of expanding inline in the chat.
- A running-agents bar under the conversation lists every agent still writing — including a backgrounded agent and one resumed by a teammate message — and clears once it goes idle.

### Changed
- Agent/Task cards collapse to a one-line summary (description, step count, status) instead of an inline step list, so a long-running agent no longer fills the chat scroll.

## [0.23.9] - 2026-09-30

### Fixed

- The Codex usage refresh button fetches current quota for every account instead of showing a stored snapshot.
- Codex account cards in an open usage panel update as background quota polling runs.

## [0.23.8] - 2026-09-30

### Changed

- **A new chat tab is ready the moment it opens.** Provider, mode and model chips and the `/` list show on the first frame from a copy saved in the browser. The account, draft, usage and tags then arrive in one request instead of six.
- **Recent chats appear instantly everywhere.** The sidebar, welcome screen, tab bar and history panel share one saved list, refreshed in the background with a small "Syncing…" note. Renaming, pinning, tagging or deleting a chat updates the list at once.
- A new tab's usage chip now shows the account that tab will actually run on.

### Fixed

- The `/` command list is loaded as soon as a chat opens, so typing `/` right away no longer waits for it.
- Opening a Codex chat no longer stalls other requests while its history is read.
- Session titles, recent chats and saved commands cached in the browser are wiped when you are signed out.

## [0.23.7] - 2026-09-28

### Added

- **The System Monitor is now a full system monitor.** It had one page: a row of summary cards and a process table. Everything that makes Mission Center worth opening — which disk, which network interface, which GPU, what the memory is actually made of, which applications are running as opposed to which processes, and what systemd is doing — had no surface at all. The window now has five pages, and every number on them is measured without root.
  - **Performance** — a sidebar of every device on the machine, each with its own live sparkline, and a detail page per device. CPU: utilisation and kernel time, current, base and maximum clock, temperature, package power, threads, handles, uptime, sockets, cores, logical processors, virtualisation, L1/L2/L3 cache and the governor in force. Memory: the composition bar (in use / modified / standby / free), available, cached, committed, swap — and **the DIMMs themselves**, one row per slot with its manufacturer, type, form factor, speed and size, plus how many slots are populated out of how many the board has. Disks: active time and transfer-rate graphs, read and write speed, average response time, totals since boot, capacity, SSD-or-HDD, whether it is the system disk, removable, rotation rate and serial. Network: link speed and address per interface, typed as Ethernet, Wi-Fi, Bridge, VPN or Docker rather than listed as eight identical rows. GPUs: utilisation, video memory, encode/decode, clocks, power, temperature, driver, OpenGL, Vulkan and PCIe link. Fans: RPM, duty cycle and the temperature each one is answering to.
  - **Apps** — the applications you started, not the processes they spawned. A browser with nineteen renderers is one row with one icon, one CPU figure and one memory figure, ending as a group. They are identified from the systemd app cgroup each process lives in (`app-<desktop-id>.scope`), which is how the desktop itself knows, and the icon is the one that app's own `.desktop` entry names.
  - **Services** — every systemd unit, system and user scope kept as separate lists because a user unit and a system unit of the same name are different units with very different consequences. Filter by running, failed or enabled-at-boot; start, stop, restart, enable or disable one from its context menu behind a confirmation; open any unit for its state, main PID, user, unit file path and **this boot's log**, read from journald. Two `systemctl` calls serve a whole list rather than one per unit.
  - **Processes** gains Mission Center's own right-click menu: **Details…** (parent, user, state, threads, nice, start time, control group, executable, working directory, command line), **Send signal** (SIGTERM, SIGKILL, SIGSTOP, SIGCONT, SIGHUP, SIGINT, SIGUSR1, SIGUSR2) and End process — all of it refused, with the reason shown, for PPM's own processes, its tunnel, and anything OS-critical. Per-process **GPU** and **disk** columns are new too, read from DRM fdinfo and `/proc/<pid>/io`.
  - **The CPU graph is re-pointable, the way Mission Center's is.** Right-click it (long-press on a phone) for *Change top graph to* — overall utilisation, **one graph per logical processor**, all threads overlaid, or all threads stacked — and *Change bottom graph to* — temperature, package power, clock speed, or nothing. The per-thread grid is the one that earns its place on a hybrid part: a 12900K's eight P-cores, their SMT siblings and eight E-cores behave nothing alike, and a single averaged line says none of that. It lays out 24 threads in six columns of four exactly as Mission Center does — which is *not* `ceil(sqrt(n))`, that gives five — and drops columns rather than shrinking past legibility when the window is narrow or the screen is a phone.
  - Each graph now states what it is and where its top is — "Utilisation over 6 minutes / 100%", "Temperature over 6 minutes / 66.0 °C". The span is read from the points themselves rather than written into the label: PPM's window is 200 readings at the server's own cadence, which differs between the full and light tiers, so a fixed "over 1 minute" would be wrong on one of them and wrong again on a window that has only been open eight seconds.
  - Stacked mode divides each thread by the thread count, so the top edge of the stack is the machine's overall utilisation rather than 2400%.
  - **A drive's partitions, with what is actually on them.** Each disk page now lists its partitions with their label, filesystem, mount point and a used/total bar — the figures `df` prints, `statfs` arithmetic and all, so a btrfs root reads the same in both. One row per *partition* rather than per mount: a subvolume layout mounts one filesystem at seven places that all report identical numbers, and seven identical bars say nothing seven times. A partition that is not mounted says so; one whose usage the kernel refuses says *that*, with no bar, rather than drawing an empty one. The lookup was the hard part — `/proc/self/mountinfo` reports btrfs under an **anonymous** device number (`0:35` here) rather than the block device's own (`259:2`), so matching on that field alone finds no mount at all on most Arch installs, and the bug is invisible on ext4.
  - **Swap is a graph of its own, and zram is named.** The memory page drew one line and listed swap as a number underneath; swap now has its own graph against its own total, drawn only where there *is* swap — a flat zero line over an axis that does not exist reads as "nothing is swapping", which is a different claim from "there is nowhere to swap to". Beside it: how much **zram** is holding compressed and how much that saved, summed across every device, absent entirely on a host with none.
  - **The GPU page is three graphs, as Mission Center's is** — utilisation, video encode/decode and memory usage — each captioned with its span and its ceiling. And an integrated GPU finally has a memory figure instead of an em dash: i915 publishes no `mem_info_*` attribute, so the number is summed out of its clients' DRM fdinfo against the machine's RAM. Checked against Mission Center running beside it on the same host at the same moment: it read 2.52 GiB / 62.5 GiB, this read 2.54.
  - **Swap per process, and the Services page shows what each unit is actually using.** The process table, the app rows and the group roll-ups gain a **Swap** column from `VmSwap` in `/proc/<pid>/status` — 3.2 ms for 561 processes, beside the 1.7 ms `/proc/<pid>/io` already costs. Every unit on the Services page then carries live CPU, memory, swap, drive and GPU, summed over the processes in its cgroup. Those sums are the *same numbers the Processes tab is showing*, rolled up in the browser rather than recomputed in the Services route: that route is two `systemctl` spawns on a 3 s poll with no counters of its own, and computing CPU% there would mean a second set of deltas over a second interval — the same process reporting two different figures on two pages of one window. A unit is identified by **scope and name together**, because `dbus-broker.service` exists in both scopes on an ordinary desktop and one key for the two would publish one figure for two different units. A unit with no rows is a dash only when it OUGHT to have processes: systemd reports a mount as `active (mounted)`, a finished oneshot as `active (exited)` and a listening socket as **`running`** with an empty `MainPID`, so the row has to agree with the unit's own type — going by `ActiveState` dashed 97 of this host's 222 rows and going by `SubState` alone still dashed 14 sockets, where the honest reading is zero.
  - **Preferences** (the gear beside the connection light): temperature in °C or °F, and whether the CPU graph draws its kernel-time line. Both are per device — the unit you read in belongs to whoever is looking, not to the machine being watched — so a phone and a desktop watching the same host can disagree. Mission Center's update-interval and data-point-count settings are deliberately **not** here: PPM's tick rate is the server's and is shared by every subscriber, so a per-client control over it would either do nothing or change the rate for somebody else's window.
  - Everything is read from `/proc`, `/sys`, `/run/udev/data`, DRM fdinfo, RAPL and hwmon, and `systemctl`/`journalctl` for the units — no root, no daemon, no helper binary. A value the host cannot measure is **absent**, and an absent value renders as an em dash: the one thing a monitor must never do is state a measurement it did not take.

- **`bg-surface-hover` never existed, so every row hover and every meter track in the System Monitor was a no-op.** The class was written against `--surface-hover`, a token that only lives in the extension panels' injected stylesheet — in the app Tailwind emitted **no rule at all** for it, and a class that resolves to nothing reads exactly like a class that works. 21 uses in the System Monitor alone: no hover feedback on any Processes, Services or Apps row, and the memory composition bar, the partition bars, the Performance sidebar sparklines and the Overview per-core strip all painted their track `rgba(0, 0, 0, 0)` — measured at a contrast ratio of **1.00** against the card, i.e. 24 CPU cores drawn as floating stubs with no frame behind them, which is what made the card look broken rather than idle. Defined once in `globals.css` as `color-mix(in srgb, var(--text) 8%, transparent)`, derived from the text colour exactly as `webview-shell.ts` does it — never from a panel colour, because some themes give `--panel` and `--panel-2` the same value and a hover mapped from either is invisible in precisely those themes. `tests/unit/web/tailwind-token-exists.test.ts` now fails on any colour class in that directory naming a token `globals.css` does not define.

- **The Services page answered a 500 on macOS and Windows instead of saying it could not read them.** `Bun.spawn` does not report a binary that is not on `PATH` through an exit code — it **throws synchronously**, and in the shared `defaultRunner` that call sat outside the `try`, so the exception escaped a function typed to return a `Promise<RunResult>`. Every provider built on that runner shells out to a tool belonging to one OS (`systemctl`, `plutil`, `powershell.exe`, `findmnt`, `xdg-user-dir`), so "the binary is absent" is the *normal* case on any other host — and for the Services page it meant the route threw, answered 500, and the page rendered the exception text, while the collector underneath it has a `supported: false` path and the page has a branch that says "this host has no service manager PPM can read". A missing binary now comes back as a run that failed (`code: null`, the message on stderr), which is the shape every caller already handles for a non-zero exit. Reproduced by taking `systemctl` off `PATH` — before: `THREW → Executable not found in $PATH: "systemctl"`; after: `supported: false` with a warning naming the reason on each scope. It was invisible on Linux, which is the only platform this repository can run, and `tests/unit/services/host-info/spawn-runner.test.ts` now spawns a missing binary for real rather than stubbing the thing under test.

- **The Services page is a table with column names you can sort by.** It showed five figures per unit with no header at all — the labels were `title` attributes, i.e. a tooltip you had to already suspect was there — so the fourth number along was unidentifiable, and 222 units could only ever be read in one order. It now carries Mission Center's own eight columns in its order (**Name, PID, CPU, Memory, Swap, Drive, GPU, GPU Memory** — PID and GPU Memory are new, and GPU no longer shares one cell with its memory), each a sticky header that sorts on click: descending, ascending, then back off to the page's own order. That third state matters and is why the cycle has one: the default is failed first, then running, then alphabetical, which is the reason the page is usually opened at all, and a sort that could only be replaced would have taken it away. Two rules are inherited from the Processes tab rather than reinvented. **An unmeasured figure sorts last in either direction** — 189 of this host's units have no `MainPID`, and ascending by PID must not read as "these units have the lowest one"; a unit that owns no processes is a real 0 and sorts among the numbers. And ties break on the unit name, because the list is rebuilt from a fresh array every 2 s tick and the hundred-odd units that all read 0% would otherwise trade places on every one of them.
  - The columns arrive in a ladder on the panel's own width (`@container`, not the viewport — the window is routinely narrower than the screen): CPU and Memory first, then PID and Swap, then Drive, GPU and GPU Memory. All three of the header labels, the cell visibility and the grid template come from one table, because a column added to the header and forgotten in the template does not fail — it shifts every cell after it one track left, so the number under "Memory" is the swap figure and nothing says so. Verified by measuring: header and row templates identical, and all eight right edges matching to the pixel.

- **An Overview card opens the device it is about.** The five cards read a whole-machine figure each and the Performance page holds the per-device detail, but getting from one to the other meant changing tab, finding the device in a sidebar of twelve and clicking it — for a number you were already pointing at. Each card is now a button that switches to Performance with that device selected: CPU and Memory to themselves, a GPU card to its own GPU, and the Disk and Network cards to the **busiest** drive and interface, since those two cards show a machine-wide rate while the sidebar lists every device separately. Busiest rather than first, because `Disk 0` on this host is an idle Toshiba while the one doing the work is `Disk 1`, and by the metric each surface already prints — active time for a drive, raw throughput for an interface — so the page never contradicts the card that was clicked. A card with nowhere to go (a host reporting no drives at all) stays a plain frame rather than becoming a button that does nothing, and each button names itself ("Disk details") instead of letting a screen reader read the whole card as the control's name. On a phone the same tap lands *on* the device rather than on the list, which removed a piece of state rather than adding one: the panel no longer tracks whether it is drilled in, it asks whether a device is selected.

- **A dialog whose title is one long unbreakable string drew outside its own panel.** Opening a `.service` unit whose name is 60 characters with no spaces in it — `app-google\x2dchrome@8d02dd...service`, which is what systemd names a Chrome window — painted the title *over* the close button and ran the title and the log box past the right edge of the dialog, onto the page behind it. Measured: a 693px-wide column inside a 512px dialog. `DialogContent` is a CSS **grid**, and an implicit `auto` track takes its base size from its items' *min-content* contribution, so one 79-character log line widened the column and every child with it. Tailwind's `break-words` cannot prevent that — by specification `overflow-wrap` does not affect min-content size — so the column is now `minmax(0,1fr)`, whose base size is zero. Two smaller faults in the same dialog went with it: the close button is absolutely positioned over the header's first line, which now reserves that corner whenever the button is there; and the dialog's own `max-w-2xl` was **dead**, because the primitive caps width with a `sm:` variant that outranks a bare class at every width where it mattered — the dialog was 512px wide while its source said 672. `tests/unit/web/dialog-long-title.test.ts` pins all three.

- **The Overview cards are ruled like every other graph in the window.** `MetricChartCanvas` has carried Mission Center's 10x5 ruling all along and it defaults to off, which the five Performance detail pages all override and the five Overview cards did not — so an idle machine's CPU card was a flat line pinned near the bottom of an otherwise blank box, correct to the pixel (measured: ink at 86-89% down for a 7.4% reading) and reading as a rendering fault. The grid is what turns that empty space back into headroom.

- **A core waiting on the disk no longer reads as a core at 100%.** The Overview card's per-core strip drew one bar solid red, every tick, for a thread that was 3% busy — and the number behind it came out of `os.cpus()`, which cannot express the state it was in. libuv's Linux `uv_cpu_info` reads the `iowait`, `softirq` and `steal` columns of `/proc/stat` into a throwaway variable, so a core parked in iowait shows a *tiny* total delta with no idle in it: measured on this host, 6 jiffies of which 0 were idle, while the kernel reported 195 of 201 in iowait behind a 191 MB/s write. Busy came out as 6/6. The sample is now taken from `/proc/stat` directly, where iowait counts as not-busy (as `top` and Mission Center both have it) and softirq counts as kernel time instead of vanishing from the total — `os.cpus()` remains the fallback for every other platform. Re-measured against the kernel across all 24 threads afterwards, the worst disagreement is a point or two of sampling skew and that core reads 4% against 4%.

- **The Overview GPU card no longer claims an integrated GPU has zero VRAM.** It printed "VRAM 0 MB / 0 MB" for a UHD 770, which is a different statement from "this device has no dedicated memory" — and the Performance page's own GPU detail already rendered that case as an em dash, so the two disagreed about the same number on the same host.

- **A Mac with 8 GB of swap in use said nothing about swap at all.** `node:os` carries no swap figure, so off Linux `swapTotalMB`/`swapUsedMB` were simply absent — and the memory page renders an absent field as an em dash, i.e. as the claim that this host's swap cannot be measured. On macOS it can: `vm.swapusage` is one sysctl, and on the M1 Max this was found on it read **8039 MB of 9216 MB in use**, matching what the collector now reports to the megabyte on the same sample. Swap that is genuinely off stays a real `0` rather than becoming an em dash, because the UI hides the graph on a zero total and dashes only on `undefined`, and those are different claims. The cost was measured rather than assumed, since this runs on every tick: **1.33 ms**, against the 1.7 ms `/proc/<pid>/io` already costs per tick on Linux — and Linux pays none of it, because the `/proc/meminfo` branch returns before the reader is ever called.
  - The *used* figure has since changed too — see "The System Monitor works on macOS" above. It was left alone here because it agreed with `top`'s `31G used`, but `top` counts the file cache as used and Activity Monitor does not; `memory_pressure` is still not the fix.

- **The Details dialog told macOS users that running processes were dead.** Opening it on a Chrome renderer using 4.2% of the CPU — visible in the table behind the dialog — answered **“PID 72973 is no longer running”**. The reader was `/proc`-only and the service answered `null` for every other platform, which the route turned into a 404 carrying that sentence: correct on Linux, where a vanished `/proc/<pid>` really does mean the process exited, and simply false anywhere else. The two claims now travel separately — a host with no reader answers **501** saying so, and “no longer running” is said only when a process actually is.
  - And macOS has a reader now, because it turns out `ps` answers **ten of the eleven fields**: parent, state, nice, user, executable, start time, threads, working directory, command line and name. Two of them arrive more directly than on Linux — `lstart` is a real timestamp rather than jiffies to be added to `btime`, and `user` is already the login name, so no `/etc/passwd` lookup is needed and it works across users. Only `cgroup` has no macOS equivalent and stays an em dash, which is the honest answer rather than an invented one. Cost, measured on an M1 Max: 29.7 ms for the first `ps`, then three concurrent calls (`ps -o command=`, `ps -M`, `lsof -d cwd`) at 30–38 ms — on-demand when the dialog opens, never on the tick.
  - Two traps are pinned by tests rather than left to be rediscovered. The parse is **positional**, because macOS `ps` offers no delimiter and two fields contain spaces: `lstart` is always five tokens (a single-digit day pads with two, which a `\s+` split collapses) and `comm` must be last, since a path like `/Applications/Google Chrome.app/…/Google Chrome Helper (Renderer)` holds six spaces. And the state letters are **BSD's, not Linux's** — uninterruptible wait is `U` here where Linux writes `D`, and `Z` is not an edge case: this host had 126 zombies against 645 sleepers.
  - Windows still has no reader; it now says that instead of claiming every process has exited.

- **"Up time —" on macOS and Windows, on hosts that knew perfectly well how long they had been up.** The CPU detail page takes `uptimeSec` from one writer, the Linux per-device collector reading `/proc/uptime`, and that collector is `null` on both other platforms — so the field was absent, and an absent field is drawn as an em dash, i.e. as the claim that the host cannot be asked. `os.uptime()` answers on all three (it reads `/proc/uptime`, `kern.boottime` and `GetTickCount64` respectively) and was used nowhere in the repository. It is now set while the snapshot is assembled, *before* `collectDevices` runs, so Linux's own finer reading is merged over it and that platform's number is unchanged to the decimal.

- **A missing language server has an Install button.** The editor named the server, printed a command and left the user to it — a shell, a package manager and a "then reopen this file" for something PPM can do itself. One press installs it and the open file picks the server up in place, with no reopen; the command stays underneath for anyone who would rather run it themselves. The rule it was written against still holds: nothing installs because a file was opened, and pressing a button that says Install is the user asking.
  - **Into `<ppm dir>/lsp-servers`, never `-g`.** A global `typescript@5` replaces whatever TypeScript the user has installed globally, which PPM has no business doing, and a global bin directory is only found when it happens to be on the *service's* PATH — four entries for a systemd-started PPM here. PPM's own directory is neither, `PPM_HOME` already isolates it for tests, and `bun remove` is the whole uninstall. The same arrangement extensions have had since they shipped.
  - Ten servers come from npm and get the button: TypeScript/JavaScript, Pyright, JSON, HTML, CSS, YAML, Bash, Intelephense, Vue and Svelte — each checked to answer `initialize` when started this way (23, 16, 12, 17, 16, 16, 11, 21, 21 and 24 capabilities respectively). clangd, Solargraph and lua-language-server keep a command to copy and no button: they come from a system package manager, i.e. a password prompt and a choice between pacman, apt and brew that PPM has no business making.
  - **Go and Rust have the button too, and neither one is an `npm install` in disguise.** gopls is built by the host's own Go with `GOBIN` pointed at PPM's directory, so `~/go/bin` is left exactly as it was and the module and build caches stay where Go already keeps them (measured: 1.1 s with a warm cache, and the user's own gopls untouched). rust-analyzer is the deliberate exception to installing into PPM's directory at all — it is a rustup *component*, so PPM runs `rustup component add` **in the project's own directory** and keeps no copy: a private one would be the wrong server the moment a repository pins its own toolchain (1.9 s, landing in `~/.rustup/toolchains/<toolchain>/bin`).
  - PPM installs language servers and never toolchains. Where there is no Go or no rustup there is no button at all, only the command — the check is `PATH`, deliberately, because that is the same `PATH` the server would inherit and be unable to run `go list` from.
  - **`~/.cargo/bin/rust-analyzer` lies**: it is a rustup proxy that exists whether or not the component does — measured on a host with none installed, the symlink was there while `rustup which rust-analyzer` said `unknown binary`. Found on `PATH` it would report an installed server that prints that error and exits when spawned, which is a broken server rather than the missing one the button is offered for, so rustup is asked *before* `PATH` and its 3 ms answer is both the lookup and the installed-check. Related trap in the same area: `Bun.which` reads the `PATH` the process **started with** and never looks at `process.env.PATH` again, so a test cannot simulate a missing toolchain by emptying it — only the explicit `{ PATH }` option is live, which is what the lookup now passes.
  - The browser sends a server **id**, and the packages are the registry's — nothing that reaches the route can name a package, a flag or a path. Two presses join one install rather than running two `bun add`s over one lockfile, and the install directory gets its own `package.json` first: measured, `bun add` in a directory with no manifest does not create one there, it walks *up* to the nearest parent that has one and installs into that.
  - **Settings has a Language Servers pane of its own**, because the editor's button only ever appears on a file that already has no server — so setting a language up *before* opening anything in it was impossible, and there was nowhere to see what the machine actually has. It lists all 15 with their languages, which are installed, which are running right now, an Install button on each one PPM can install here, and the command to copy on the ones it cannot. It asks a deliberately machine-wide route (`GET /api/lsp/servers`): no project is open in Settings, so no project's `node_modules/.bin` is consulted and a rustup component lands in the default toolchain — a repository that pins its own is still served by the editor's button, which runs rustup inside that project. Both routers share one install handler, so the id-not-a-package-name property cannot hold on one and not the other. The on/off switch moved here from Appearance, where it was next to word wrap: a server installed while the feature is off does nothing, and the two belong on one pane.
  - **Each of those rows has a Remove, and only the ones PPM installed do.** The gate is not whether the server is installed but *where it was found*, which is the same walk that decides which one gets started: a copy in the project's `node_modules` is the repository's, one on `PATH` is the user's own, and the TypeScript server PPM ships is its own dependency — removing any of the three would be PPM tidying up after somebody else, and the last would break the server a fresh install has. So those rows say `In project`, `On PATH` and `Bundled` where the others say `Installed`, which is also what explains the missing button.
  - **One npm package can provide three servers**, and pressing Remove on JSON removes HTML and CSS with it — they are all `vscode-langservers-extracted`. That is not a thing to find out afterwards, so the confirmation names them: *"HTML and CSS come from the same npm package, so they go too."* Verified in a browser against a real install: one press, three rows back to Install.
  - Each plan is undone by its own inverse — `bun remove` in PPM's directory, deleting the binary `GOBIN` put there (not `go clean -i`, which would reach into the user's module cache), and for rust-analyzer `rustup component remove`, which is again the one that leaves PPM's directory, for the same reason adding it did. Idle sessions for that server are shut down first; one with an editor open is left running, exactly as the session cap leaves it alone — a session that vanishes under a tab answers every later request with "no longer running" until it is reopened, and on Windows a running binary cannot be unlinked at all.
  - **A compiled PPM could never reach the TypeScript server it ships**, which is what put that dialog in front of a user on a machine where PPM supposedly bundles one. `bundledServerEntry` resolves through `createRequire(import.meta.url)`, and in a compiled binary that URL is `file:///$bunfs/root/…`, so resolution falls back to the process's *current directory* — `~/.ppm` for the systemd unit. Measured: from inside the checkout it answers the real path, from anywhere else `null`, i.e. "TypeScript is not installed" on every release binary. Had it resolved, the spawn was `[process.execPath, entry]` — the PPM executable, which reaches PPM's own CLI, the same trap that made `<ppm> x @openai/codex app-server` die as "unknown command". Both of PPM's own copies now run through the bun that `resolveBunPath()` finds.

- **Speech to text for the chat mic, run on the host.** Whisper runs locally, so dictation works in any browser rather than only the ones that ship a speech API.
- **A master switch for the public tunnel**, so sharing can be switched off without uninstalling anything.
- **A prompt-cache countdown in the composer**, built from the window the API reports rather than guessed from the credential's shape.
- **The compaction notice says what it saved**, and warns before a turn would land on a cold cache.
- **Searchable pickers wherever a branch or repository is chosen** — branch review, Add Worktree, the repository picker, and a new status-bar control that checks out a branch or tag the way VS Code does.
- **Ctrl+` toggles the terminal panel**, the way VS Code does.
- **The account cards in the chat panel got a switch a thumb can hit.**

### Fixed

- **A restart could leave PPM running with nothing listening on its port.** `systemctl restart` brings the new supervisor up while the outgoing one is still committing and checkpointing, and SQLite's default is to fail a contended lock **instantly** — measured, 0ms to `SQLiteError: database is locked`, against 1.5s-and-a-row for a connection that asks for a `busy_timeout`. Nothing in PPM asked for one; only the query audit's own database did, at 2s. The throw landed on the tunnel-config read in supervisor startup, arrived as an unhandled rejection, and ended startup at that line — **before** the edge forwarder, the process that owns the public port, was ever spawned. The server child came back 90 seconds later on its health check; the edge has no equivalent, because the probe that would respawn it is armed just after the spawn that never happened. So PPM sat there healthy on its loopback port and dark on 3210 for eight minutes, and the only way back was another restart. Two changes. Every connection PPM opens now sets `busy_timeout = 5000` — 5s rather than the audit's 2s, because one snapshot of a 300MB database measures ~1.2s and the wait has to cover a checkpoint plus whatever writes queued behind it. And that config read can no longer decide whether the edge is spawned: it falls back to **sharing off**, deliberately not to the resolver's own default, since an absent config row means "on" and a row that merely could not be read must never publish a tunnel for someone who had sharing switched off.

- **Codex disappeared from chat after a restart, and nothing on screen said why.** The provider is registered once, at startup, behind a probe that runs `bun x @openai/codex --version` — and bun re-fetches the npm manifest whenever its cached copy has gone stale, so a server restarting during a network blip probes a perfectly good install and is told `error: ConnectionRefused downloading package manifest @openai/codex`. Measured, that probe fails in **0ms**; the provider is then skipped for the whole life of the process, which on a machine running PPM as a service means until somebody thinks to restart it. There was nothing to notice it by, either: the composer hides its provider chip while only one provider is registered, so Codex did not render greyed out, it simply was not there — one line in the log was the entire record, while Settings went on showing a Codex tab, because a provider keeps its config entry once it has ever been configured. Registration is now retried on its own — 30s, 1m, 2m, 5m, then every 15 minutes, stopping the moment it succeeds and never armed at all for the one failure retrying cannot fix, a host with no bun. Verified against a real server pointed at an unreachable registry: probe 1 failed at 03:04:20, probe 2 registered at 03:04:50, no restart. Settings → AI now carries the reason on the provider's own tab with the time of the next automatic check and a **Check again** button, so the answer to "why is Codex not in the picker" is on the page rather than in `~/.ppm/ppm.log`.

- **PPM's own systemd unit was offered Stop, Restart and Disable.** `/proc/self/cgroup` is read whole, so its trailing newline landed on the innermost path segment and PPM never recognised itself in the list.
- **Starting a tunnel from the API ignored the master switch**, raising a public URL from the server process — which the supervisor never learns a pid for, so nothing reaps it until the next restart.
- **A stalled speech-to-text model download waited forever** rather than failing, with no way back but restarting the server. The timeout is on idleness, so a slow link still finishes a 1.5 GB model.
- **`git checkout <ref>` with no `--` read the ref as a pathspec** when no such ref existed, silently restoring every unstaged change under a directory of that name and exiting 0.
- **Uninstalling a language server left any other server sharing that install running** against files it no longer had.
- **Codex ran through the wrong executable when PPM is a compiled binary**, and read the account before waiting for a new sign-in to load.
- **PPM's own sessions were hidden from the SDK's session list** because its entrypoint had no name.
- **The idle notice quoted a number the SDK never reports.**
- **A database missing `codex_accounts` was left half-migrated.** One migration ran an unguarded `UPDATE` where every statement around it is wrapped, so the ladder threw partway through — and there is no transaction around it to undo the steps that had already run.
- **A host tool whose child outlived it made the five-second timeout do nothing.** Killing a process does not close its pipes, so reading its output went on until the grandchild exited: measured, the process was gone at 150 ms and the read took the full five seconds. The Services, drives and GPU pages could hang well past the bound they advertise.

## [0.23.6] - 2026-09-28

### Added
- A "Use reset" button on a Codex account card spends one of its free rate-limit resets, offered only once a limit is reached and after a confirmation that the weekly reset date will move.

## [0.23.5] - 2026-09-27

### Improved
- New Codex chats reply about 2.5 s sooner, and starting one no longer freezes the whole server for a couple of seconds.
- The Codex session list loads about 4x faster.

## [0.23.4] - 2026-09-27

### Improved
- New chat tabs accept typing immediately, prepare provider settings in the background, and safely queue early sends.

### Fixed
- Codex reads mid-turn follow-up messages during the running task instead of waiting for the turn to finish.

## [0.23.3] - 2026-09-27

### Added
- Show per-model Claude weekly limits and available Codex rate-limit reset credits.

### Improved
- Load mobile chats faster by deferring editors, diagrams, file indexes and slash commands, and deduplicating history requests.

### Fixed
- Background agents no longer leave completed chats stuck processing or erase answers after reload.
- Preserve unsent chat drafts across reloads and show progress while the first message connects.
- Starting or restarting PPM on Windows no longer overwrites the server log.

## [0.23.2] - 2026-09-26

### Added
- "Sign in again" and "Expired" on an account card are now buttons (Claude and Codex, in Settings and the chat usage panels); a Codex account signs in again in place and keeps its settings and chats.

### Fixed
- A Codex account whose login was revoked no longer takes PPM down: it is marked signed out and skipped, turns move to another account, and requests fail within milliseconds instead of hanging.
- Codex's own "Reconnecting..." retries are no longer reported as errors, so a turn that recovers is not cut short.
- The `/proxy/<provider>` endpoints run at most 4 requests at once and answer the rest with 429 + Retry-After instead of stalling the server.

## [0.23.1] - 2026-09-25

### Fixed
- Spinning icons no longer keep a browser core busy: a tool card's spinner cost about a fifth of a CPU core for as long as the tool ran, because the browser redraws an animated SVG on the main thread. The spin now runs on a wrapper the browser can animate on its own.

## [0.23.0] - 2026-09-25

### Added
- Design mode: a Design tab with the design chat beside a live preview of what the AI builds, as a page or a slide deck, at desktop, tablet, phone or slide size; a Canvas/Chat bar on phones.
- Design chats on Claude and Codex follow the project's design system (`designs/DESIGN.md`, `designs/tokens.css`) and start in the same permission mode as any new chat.
- Design version history: a snapshot after every AI turn that changes the design, and restore.
- Comments pinned to elements of a design, which stay on their element through edits and go to the AI in one message.
- Tweak sliders, colours and choices the AI declares, previewed live and applied into the design's CSS.
- Drag and resize elements on the canvas, saved into the design, with an undo that keeps later AI changes.
- Export a design as ZIP, a single HTML file, PDF or PowerPoint with editable text, or hand it off to a new chat that builds it in the project's code.
- The design AI checks the rendered canvas: a `design_check` tool (layout problems, errors, screenshot) for Claude and Codex, plus an automatic check after each turn that reports problems back.
- The Design tab splits chat and preview or shows one of them based on its own width, with a Layout menu (Auto / Split / Canvas only / Chat only) and a full-window preview.
- A design chat opened from chat history, search or a notification opens in its Design tab.

### Fixed
- Text and tool calls already streamed no longer disappear from a chat when a turn switches account midway (rate limit or token refresh).
- Claude's "Additional Instructions" setting now actually reaches the model; it applies to new sessions and is added to Claude Code's own prompt rather than replacing it.
- Allow/deny answers in a Claude chat's tool approval prompt are sent in the form the Claude CLI accepts, so a denied tool is reliably blocked.
- The automatic database snapshot before a schema upgrade is taken again; it had been skipped since schema version 47.

## [0.22.11] - 2026-09-25

### Fixed
- Open chat tabs no longer each keep their own full copy of the project's file list for the `@` picker; they share one. A browser with ten chat tabs on a 42k-file project was holding ten copies.
- A PPM dev server started from an AI agent session no longer lets a browser tab spin at 150% CPU after a tunnel drops Vite's HMR socket. Vite enables console forwarding by itself in that case, and it retried every failed send forever; it is now turned off.

## [0.22.10] - 2026-09-24

### Added
- Sign in to MCP servers that need OAuth (Vanta, plugin connectors) from the chat's new sign-in bar, Settings → AI Provider, or the AI Resources panel; hiding the bar is remembered per server.

## [0.22.9] - 2026-09-23

### Fixed
- Chats on Claude Opus 5.5 no longer fail with "Claude Code 2.1.251 does not support this model"; the bundled Claude Agent SDK is now 0.3.280.

## [0.22.8] - 2026-09-23

### Fixed
- The mobile drawer's utility tiles (Files, Remote, Cloud, Settings, Bug) stay on one row instead of dropping the last one onto a line of its own, and each NEW/BETA badge sits on its icon.

## [0.22.7] - 2026-09-23

### Added
- Claude Opus 5.5 (`claude-opus-5-5`) in the model list.

### Changed
- New installs default to Claude Opus 5.5 and Codex GPT-6 Sol, the current balanced coding models; existing configs are untouched.

## [0.22.6] - 2026-09-23

### Changed
- Make chat welcome tour actions compact and consistent, while preserving touch targets and keyboard focus.

## [0.22.5] - 2026-09-23

### Fixed
- Chat file links carrying a line number (`app.ts:160`) open the file and jump to that line instead of doing nothing.
- The Command Palette understands the same `:line` suffix, so the search fallback still lands on the right line.
- Maths written with `\[ … \]` or `\( … \)` renders instead of showing a stray bracket and raw LaTeX.

## [0.22.4] - 2026-09-22

### Fixed
- Recover chat streaming after tunnel WebSocket gaps instead of showing the response only when the turn ends.

## [0.22.3] - 2026-09-22

### Added
- Adaptive guided tours with experience levels, task choices, saved progress and mobile support.
- Quick orientation for Command Palette and navigation, with reduced-motion-aware step transitions.
- Project-content search in the mobile navigation drawer.
- Sandboxed HTML preview with compact controls and local static assets.

### Fixed
- Find run instructions opens README or package.json; file guidance supports arbitrary text, Markdown previews and empty projects.
- Content search finds Git for Windows grep without PATH changes and reports failures separately from empty results.
- Sort chat history by latest activity and cache model lists, including shared Codex discovery requests.
- Render thinking as Markdown and preserve Codex summary sections.
- Validate model updates using the saved provider type.
- Include Monaco assets in published packages so the editor finishes loading.

## [0.22.2] - 2026-09-22

### Added
- New chats can follow the last focused chat's provider across panels or always use the configured default.

### Fixed
- Show the selected Codex account's usage before sending the first message.
- Restore unsent first messages and drafts when session creation or connection fails.
- Fix loading Codex history before compaction on Windows and validate transcript paths.
- Clear stale model options when switching chat providers.

## [0.22.1] - 2026-09-18

### Fixed
- **An extension's panels wear the icon its manifest declares.** Git Graph, Blame, File History, Compare, Interactive Rebase and Reflog were six tabs with the same puzzle piece on them, and the extension list in Settings drew one too — the names had been in the manifest all along, with nothing reading them. Three separate half-tables of icon names became one, so a name that works in the command palette now works on a tab and in a tree view as well.

### Changed
- **The Git Graph is panned by dragging it, and has no scrollbar of its own.** The scrollbar sat in the 24px header row with its thumb across the word "Graph", and moving it under the header only traded that for a strip taking a row between the header and the first commit. Drag the graph sideways instead — the pointer says so, a finger still scrolls the list vertically, and a drag no longer opens the commit it ends on. A thin marker shows where in the lanes you are while something is moving them, and fades out after.
- **Codex's daily guard paces a weekly quota over five weekdays, not seven days.** A seventh of the week each day meant the allowance kept rising over a weekend nobody was working, and the week's real capacity was already spent by Thursday. Weekdays are counted in UTC so every device agrees on which day it is.

## [0.22.0] - 2026-09-18

### Added
- **The Git Graph's columns can be turned off** — right-click the table header, or Settings → Columns. Hiding one gives its width to the graph.
- **Review a whole branch against another as one list.** A feature branch with sixty commits could only be read one commit at a time, and the alternative — squashing them into one — is not a review. A new tab lists every file that differs between two refs, with the tree on the left, a diff on the right, and a per-file reviewed tick.
  - Every file opens at the **merge base**, not at the base branch's tip. That is what a review means, and the Compare panel had been listing files one way and opening them the other, so the base branch's own commits rendered as deletions inside a branch review.
  - A reviewed tick stores the file's head-side blob id rather than `true`. Keying it to the commit throws all progress away whenever a new one lands; a plain boolean keeps a file ticked after it has been rewritten, which marks unreviewed code as reviewed.
- **Remote Desktop works on Linux hosts.** It was Windows and macOS only. Which backend runs is chosen per *session* rather than per platform, because a Wayland session almost always runs XWayland too: XWayland sets `DISPLAY` and answers an X11 capture **successfully**, with a view of XWayland clients only — a black screen rather than an error. A session is looked up afresh every few seconds, so a desktop that starts after PPM does is found, and an X11 → Wayland re-login stops input being sent to a display that is gone.
  - Keystrokes are sent as evdev codes rather than keysyms. Asking X for "the key that produces an a" answers with the physical Q on an AZERTY host, which is the wrong key on exactly the layouts where it matters.
  - A host missing libX11 is told to install libX11, not libXtst: the capability probe reports each library separately, because `dlopen` resolves all symbols or none, and one absent optional symbol used to cost the host its mouse with a message pointing at the wrong package.
- **Event-loop lag is now measured, and attributed.** PPM serves every request, every WebSocket frame and all of the chat work from one process with one event loop, so anything synchronous holds up everything else for as long as it runs — which is why expanding a folder in the file explorer could sit on a spinner for seconds while a chat session was busy. That much was visible from outside (`/api/health`, which returns a literal, measured **18.9s** on a loaded instance against **0.12-0.65ms** on an idle one of the same binary), but it named no culprit, and nothing in PPM recorded it at all.
  - A monitor samples the loop four times a second and records every tick that slips, together with the process CPU consumed across the same gap. That second number is the point: a stall we spent *running* is our own synchronous work and worth hunting in this code, while a stall we spent descheduled is the machine being oversubscribed — and no change to PPM fixes that one, moving work to a worker thread least of all, since there was no CPU to move it onto. The two are indistinguishable without it.
  - Readable at `GET /api/system/event-loop`: how long the loop has been unavailable for, the worst single stall, and the recent ones with their cause and the resident set at the time.
  - It holds its samples in memory and writes nothing to disk. `~/.ppm/ppm.log` is already 261 MB with 54% of its lines exact duplicates, and a diagnostic that feeds the problem it diagnoses is not one.

### Fixed
- **Tooltips no longer appear under the pointer and stop the panel scrolling.** They opened with no delay, so merely crossing a toolbar fired one — and the box that appeared owned the wheel, because tooltip content is hoverable by default. They now wait half a second, close the moment the trigger is left, and ignore the pointer entirely.
- **The Git Graph is a list of commits again in a panel that is not wide.** With enough parallel branches the graph column grew to whatever the lanes needed and took the whole row: every commit message was zero pixels wide and the columns behind it were clipped off the edge with no way to scroll to them. The graph is now capped to what the panel can spare and pans sideways from a strip in its header, the message column has a floor it cannot go under, and a narrow panel drops date, hash and then changes instead of crushing what is left.
- **Discarding a hunk that had moved could discard the wrong one.** The Source Control panel sends back the position a hunk held when the list was drawn, and a file edited in the meantime moves them. Stage and unstage re-find the hunk by its content, which is right for them — but two identical blocks in one file have the same content, so discarding fell back to the first match and could throw away an edit the user never looked at. Discard now refuses rather than guesses, and says to reload and pick it again. It is the one of the three that cannot be undone.
- **A compacted chat could not be scrolled back into, permanently.** Transcripts over 50MB were refused outright and the route answered 403, which the browser had no way to explain — so a session with thirteen compactions, at 77MB, loaded nothing when you scrolled to the top, every time, for exactly the chats the feature exists for. The cap is 256MB, the message now quotes the size it actually enforces rather than a number from two limits ago, and the reader streams so the file never lands in memory whole.
- **Scrolling back through a compacted chat loads one segment at a time.** It used to answer with everything before the first boundary — 5626 messages at once on that same session, prepended into a view already holding 3553 nodes. Each click now opens the stretch behind the card it was on, and that stretch is headed by the previous boundary's card, so the walk keeps going. On a thread compacted more than once the old answer also skipped the middle stretch entirely, leaving it reachable from nothing at all.
- **Chat search missed most of a long session.** It indexed 179 of one session's 1084 messages, because the walk back through parent links stops at a compaction boundary — correct for the chat view, wrong for a search that is supposed to see the whole history.
- **A folder you expand in the explorer stays where it is.** Expanding a directory that was its parent's only child made the row you had just clicked *disappear*: it was joined onto its parent as one `.claude/agent-memory` line, and everything beneath it shifted a level left. VS Code does join single-child chains, but on the way *in* — you never see the intermediate row, so there is nothing there to vanish. PPM's version only joined once *both* rows were already expanded, so it fired one gesture too late, and the click that should have revealed a folder removed one instead. Every directory now gets its own row at its own depth, so the indentation reads as nesting again.
- **Gitignored files were unreadable in the explorer on the light themes.** The tree dims them, and it did that by fading the whole row to 40% opacity — which reads as one design decision covering both modes and is not one. Fading a near-white name on a dark panel keeps a usable gap; fading a near-black one on white collapses it. Measured against PPM's six built-in themes, a gitignored filename sat at **1.72–1.89:1 against the panel on the three light themes** and 2.07–2.23:1 on the dark ones: the first of those is not low contrast, it is a name that cannot be read, which is why a whole `.claude/` subtree looked blank on light and perfectly fine on dark. The state is now a *colour* rather than a fade — **3.59–5.21:1 across all six**, still clearly dimmer than an ordinary file — and the file icon keeps its own colours, because those glyphs are full-colour artwork with no `currentColor`, so any opacity on them is that same fade to the background.
- **A bug report no longer stalls the server for a third of a second, and anyone could ask for one.** `GET /api/logs/recent` returns the last 30 lines of `~/.ppm/ppm.log` so the login screen can show something useful when things go wrong. It did that by reading the whole file and splitting it: on the 276 MB log this was found on, **264 ms to read plus 92 ms to split — 356 ms of a completely blocked event loop and a 644 MB resident spike, to answer with 30 lines.** The cost grew with the log, and the route is registered *before* the auth middleware, so it could be asked for repeatedly by anyone who could reach the port. It now reads a bounded 64 KB from the end: **0.48 ms** on the same file, and the same on a file ten times the size.
  - It also answers with 30 lines now rather than 29. A file ending in a newline splits to a trailing empty string, which counted against the total and then got trimmed away — the old spelling got away with it only because it always asked for 30.
- **Secrets were being written to `ppm.log` unredacted, by a second path nobody had noticed.** The supervisor spawns the server with `stdio: ["ignore", logFd, logFd]` where `logFd` is `ppm.log` itself, so every `console.log` already reached the log through file descriptor 1 — raw, with no timestamp and, critically, without passing through `redactSecrets()`, which only ever ran on the *appended* copy. The log held 1,395,012 lines of which only 532,792 carried the `[timestamp] [LEVEL]` prefix: the other **862,220 (62%) were the same events arriving unformatted and unredacted**, including lines matching `Token: <value>`. Where the console already reaches the file, the original call is now dropped and only the formatted, redacted line is written — one copy per event, and the safe one. Run from a terminal (`bun dev:server`) nothing changes: stdout is a tty, and both the terminal and the log get their line as before. Which copy is which cannot be worked out on Windows — `fstat` reports an inode of 0 for most handles there, so the two files never compare equal and both writers kept writing — so the supervisor now *declares* it to the child it wired up (`PPM_STDIO_IS_LOG`), and the child drops the variable once it has read it, since it spawns terminals and SDK children with its own environment.
- **`ppm.log` is now bounded.** It had reached 276 MB and was still growing. It is checked once a minute against a 20 MB cap and rotated through three generations, by the supervisor alone — it owns the descriptor every child was handed, and two processes truncating one file would race. Rotation *truncates in place* rather than renaming, which is the only thing that works here: the supervisor and every child hold descriptors opened on that inode with `O_APPEND`, and a rename would leave all of them writing into `ppm.log.1` for the rest of the process's life, so the log would appear to rotate once and then never grow again. Bounded where the truncate is permitted, which is the honest way to say it: a file another process holds open can fail the truncate with EBUSY — the usual case on Windows — and that used to land in a blanket `catch` and leave the log growing with no signal at all. It now warns once, naming the file and the error.
- **Opening a project no longer freezes the whole server for two to four seconds.** Registering a project's file watchers walked the directory tree with `readdirSync` and then called `fs.watch` on every directory it kept — both synchronous, both in one burst. On a 12,000-directory project that held the event loop for **2.95 seconds**: no request served, no WebSocket frame read, no chat token forwarded, for anyone, in any project. It was found by lining a lag sample up against `ppm.log` — a 2.95 s silence ending exactly on the `Started watching: … (12000 dirs)` line — and confirmed on two independent restarts at ratio 1.38, the ratio being over 1 because Bun runs those `readdirSync` calls on its file system thread pool while the main thread walks.
  - The walk now hands the loop back every 64 directories. Measured on a 13,321-directory tree with a 5 ms timer running alongside: before, that timer fired **0 times** in 2.1 seconds; after, **174–189 times**, with the worst single pause down to **35–50 ms**. Wall time went from 2.1 s to 2.2–2.8 s, which is the trade being made on purpose — the walk is slower and the server stays answerable throughout.
  - 64 was picked by sweeping it, not guessed: every 250 directories leaves a 134 ms pause, every 32 gets to 23 ms but costs 1.8 extra seconds of walking. The yield is `setImmediate`, which reaches the same 41 ms worst pause as `setTimeout(…, 0)` for 600 ms less wall time, and it has to be one of those two — `await Promise.resolve()` drains as a microtask and would leave the loop exactly as blocked while looking asynchronous.
  - **What this changes for callers:** `startWatching()` no longer has the tree attached by the time it returns, so a change made in the window right after it is not reported. It returns a promise that resolves when coverage lands, and anything that touches the filesystem immediately afterwards has to await it. The walk also checks whether it has been closed after every pause — closing a project mid-walk used to be impossible and now is not, and a walk carrying on past it would attach watchers nothing will ever release.
- **Session debug info no longer holds the event loop while it counts a transcript.** `GET /chat/sessions/:id/debug` reports how many records a transcript has, and it worked that out by reading the whole file into a string and walking it with `charCodeAt` — 53 ms on a 35 MB transcript, up to ~95 ms at the 64 MB cap, during which nothing else in PPM could run. It now counts newline bytes off a stream. This is **not faster** (also 53 ms), which is the point worth stating: what changed is that the loop gets the thread back nine times during it, worst gap 11.8 ms, where before it got it back zero times. Measured with a 5 ms interval running alongside; awaiting the stream alone was *not* enough, because its chunks resolve as microtasks and a microtask queue drains without ever letting a timer run.
- **The file explorer stuttered when scrolled on a tablet or phone.** The tree was already virtualized, so this was never about how many rows exist — it was that the virtualizer's default mode ends every scroll event in a synchronous React re-render of every row on screen, *inside the scroll handler*. Measured over 1191 rows on a 6x-throttled CPU: 92ms of a 137ms long frame was the scroll listener, while style and layout together came to 4ms. The virtualizer now writes each row's position straight to the DOM and React only renders when the set of visible rows actually changes — the same division of labour VS Code's list has, where scrolling moves one container and leaves the rows alone.
  - Frame time over the same scroll, same throttle: median **38.2ms → ~25ms**, frames missing 30fps **76 of 80 → 1**, long animation frames **2 → 0**. On a desktop it was already 60fps before and still is; this is a fix for the devices that were not.
  - A row is also exactly the height the virtualizer is told it is now. 13px text with the inherited line-height made a 27.5px row against an estimate of 26, so every row scrolling into view corrected the total height underneath the scrollbar.
  - And the row component's memo works: its action handler was rebuilt on every render, so the memo never once hit and rows re-rendered whatever had changed.
  - **One context menu for the whole tree**, the way VS Code's explorer has a single `onContextMenu` rather than a menu per row. Every mounted row was constructing this menu's 39 items on every render, and subscribing to a fifth store purely to feed it; which row the menu belongs to is now resolved from whichever one the click or press landed on. Frame time went the rest of the way: median **~25ms → ~18.5ms**, and no frame in three runs missed 30fps.
  - A bug the first of these shipped, found and fixed: expanding a folder left the rows below it drawn on top of each other, at the offsets they had before the expansion. Writing positions to the DOM means the virtualizer has to find each row's element, and it looks one up by the row's *index* while React tracks it by its *path* — so a row that only moved down the list was never re-registered, and the newly inserted rows took over the slots it had. Both now identify a row the same way.
  - **Clicking a folder no longer throws away the request that was already fetching it.** The tree fetches one directory level at a time and quietly prefetches the level ahead, so the next click renders from memory — but a click arriving while that prefetch was still in the air *aborted* it and asked for the identical thing again, which is the click the prefetch existed to make instant. It waits for the answer already coming now. Nothing else changes: the URL and the response were always the same, so there was never anything to preempt.

## [0.21.0] - 2026-09-17

### Added
- **Env files are highlighted, so a commented-out setting looks like one.** `.env`, `.env.local`, `.env.test.example` and every other variant opened as plain text — one colour for the whole file — which meant a line switched off with a `#` was indistinguishable from a live one. In a file whose entire purpose is "which of these are on", that was the only distinction the editor had to make and it made none. Comments are now dimmed, keys, values, `export` and `${INTERPOLATIONS}` each get their own colour, and `Ctrl+/` comments a line out.
  - Monaco ships 82 languages and none of them is `.env` — VS Code has none either, it comes from an extension — so this is a grammar PPM registers itself, in the editor, the diff viewer and the conflict resolver alike. It takes its colours from whichever theme is applied rather than a palette of its own, so it matches all six built-in themes and any custom one.
  - The awkward lines were checked against real Monaco rather than reasoned about, and four of them were wrong at first: `#KEY=value` with no space, `export KEY=value`, a `#` inside a quoted value (not a comment), and `${VAR}` inside single quotes (literal, so not an interpolation). A fifth was worse — every line after the first assignment was being read as a value, including the commented ones.

- **An attached image can be opened before you send it.** The composer showed a 20px thumbnail and the filename, and clicking it did nothing — so the one attachment you would most want to check, a screenshot that was pasted and then silently downscaled, was the only thing in the composer that could not be looked at. The thumbnail is now a button that opens the same viewer the transcript uses: zoom, pan, rotate, flip, copy, download, and the arrow keys to walk a batch of pasted images without closing and reopening. It is reachable by keyboard, and on a touch screen the tap area is the full 44px while the thumbnail itself stays the size it was, so nothing in the composer moves.

- **Language servers in the editor** — real completions, hover types, go to definition, find references, rename, quick fixes, formatting, document symbols and inlay hints, from the same language server binaries VS Code drives. PPM's server hosts the language server processes and the browser talks a thin bridge to them, which is the seam VS Code puts between its renderer and its extension host. Ships support for TypeScript/JavaScript (including the `.tsx` and `.jsx` variants), Python, Go, Rust, C/C++, JSON, HTML, CSS/SCSS/LESS, YAML, Bash, PHP, Ruby, Lua, Vue and Svelte.
  - Nothing is installed for you. A missing server is reported in the editor toolbar with the one command that installs it, because an editor that fetches and runs a binary because you opened a file is doing something you did not ask for. A project that ships its own server in `node_modules/.bin` is preferred over a global one, the way VS Code's "Use Workspace Version" works.
  - One server process is shared by every tab on the same project root, and a monorepo package with its own `tsconfig.json` gets its own — that is a different root and a different set of types. A released server stays up for five minutes, because closing and reopening a tab is the commonest thing anyone does and a cold rust-analyzer start is expensive.
  - Monaco's built-in TypeScript validation stays off. It sees one file with no `tsconfig.json` and no `node_modules`, so it reports "Cannot find module" for every real import; the diagnostics now come from a server that can actually see the project.
  - **A Problems panel**, in the dock under the editor and opened from the error and warning counts at the left of the status bar — where VS Code puts both. Every diagnostic across the files you have open, grouped by file and ordered by position, with the rule that produced it (`ts(2322)`) and a click to jump to the line. On a phone, where there is no status bar, it opens from the row that already appears above the editor when something is wrong. It lists the files that are open, because that is what a language server has told us about — a file never opened has never been checked, and the empty state says so rather than implying the project is clean.
  - **Semantic highlighting** — a name is coloured by what it *is* rather than by what it looks like, so a class, a type parameter, a parameter and a read-only local are told apart where Monaco's regular expressions see four identifiers. The server's own legend is read from its initialize result and the provider registered against it, because a token is an index into that table: decoding with the wrong one does not fail, it colours the file confidently and wrongly.

- **A GitLens-style hover on the inline blame annotation** — hovering the dimmed "Ada, 3 days ago • fix the parser" opens the whole commit: an initials avatar, both readings of the date ("9 months ago (December 2nd, 2025 4:17 PM)"), the full commit message rather than just its subject, and the diff of *that line* at that commit, coloured. Plus buttons to copy the hash and to open the file's history, its blame or the graph. On a phone, where there is no hover, a tap on the annotation opens the same thing.
  - The line's diff comes from one `git show --unified=0` per commit and line, fetched as the cursor moves rather than when the hover opens, because Monaco reads a hover's content synchronously — fetching lazily would put the answer behind a spinner, which is a mistake this editor has already made once.
  - Monaco ships no `diff` language, so a fenced diff block rendered as plain text: registering one is what makes removals red and additions green.
  - A commit message is not trusted input. Monaco strips `command:` links from untrusted markdown, so a hover needs trust for its own buttons to work — and blanket trust would let anyone who can land a commit put a working button in a hover. The trust is narrowed to this hover's own four commands, and the message is escaped besides.

- **The commit graph, rebuilt to look like one.** Every commit's node is now its author's avatar ringed in that lane's colour, so a run of commits reads as *who* rather than as a column of identical dots — initials drawn as SVG, never a fetched image, because an avatar service would mean handing every committer's email address to a third party. Branches and tags moved into a **Branch / Tag** column of their own, which is what gives every message the same left edge instead of one that jumps by however long the branch name was. Rows are taller and banded and carry a tick of their lane's colour where the eye starts reading, and the selected row is unmistakable rather than a shade apart from the row above it.
  - On a phone the six columns collapse to one: the graph, the subject, and the author, date and hash on a second line under it, in a 44px row. Six columns of fragments on a 390px screen was not a list of commits — and the alternative already in place, scrolling the whole table sideways, is right for a tablet and wrong for a phone.
  - **A Changes column**, added lines in green and removed in red, the way GitLens shows them. It is a second `git log --shortstat` after the commits have already been drawn: asking the first log for it makes git diff every commit in the window (~100ms for 300 commits here, far more on a large repository) and that wait would land before anything appeared at all. A merge commit has no diffstat, so its cell is empty rather than claiming it changed nothing.
  - **Scroll markers** down the right edge — where the checked-out commit, the selected row and every search match are in the whole loaded history, so a match twenty screens down is visible instead of only reachable. Searching also stopped washing the list yellow: a 15% tint over half the rows on screen buried the thing it was annotating, so a match is now a faint tint plus a bar, and the row you clicked looks selected even when it is also a match.
  - **The commit details panel, rebuilt.** It was a stack of labelled lines under a heading, then the message in a bordered monospace box. A commit message is hard-wrapped by whoever wrote it, so on a wide panel that box filled half the width and left the rest of the row empty. Now it reads the commit twice over: a header bar answering who and how long ago, with the hash and each parent as chips that copy the *whole* hash when clicked (and say that they did) — then, in full, the forty-character hash, every parent, both names with their emails and **both dates with their timezone**. Author date and commit date are always shown separately once they disagree, which is exactly what a rebase or an amend does to them. Every one of those values copies on a click too. A forty-character hash is unreadable as one run of hex, so the eight characters you would actually quote are bright and the remaining thirty-two are dimmed behind them; the dates get a column of their own, so the author's and the committer's line up under each other instead of trailing whatever length the two names happen to be. The subject is set apart from the body, and the body is then read a paragraph at a time: one that was hard-wrapped at somebody's 72 columns is reflowed to the pane in the UI font, while a list, a table, a fence or anything indented keeps every break its author typed and stays in mono. Doing either to the whole message is what fails — verbatim leaves the ragged half-filled column this entry started with, and reflowing everything runs the bullet points together into one line. And on a panel with room, the file list moved into the space beside the message instead of below the fold. Each file shows its name before the directory it sits in, so a narrow column truncates the path and not the name. The two panes carry **a scrollbar each**: a message and a file list are two lists of unrelated length, and scrolling the pair as one meant reaching the twentieth file by pushing the message off the screen. Below the breakpoint they go back to stacking and the panel scrolls as a whole — two scrollers inside one short panel is a trap for a thumb.

- **A workspace folder whose *children* are the git repositories now works.** Point PPM at a folder of checkouts — a folder of services, a set of unrelated clones — and Source Control lists the repositories it found and asks which one to work in, instead of reporting "not a git repository" and leaving every git feature dead. The choice sticks per device and a quiet switcher in the panel header changes it; a single repository is chosen without asking, and a project folder that *is* a repository never sees any of this. Everything git-shaped follows the choice: status, staging by file or by hunk or by line, commit, push, pull, fetch, worktrees, the log, the diff viewer, inline blame and its hover, and the Git Graph extension's own panels — graph, blame, file history, compare, interactive rebase and reflog.
  - Discovery walks two levels down, skips `node_modules` and the other well-known caches, and does not descend into a repository once it has found one. A `.git` *file* counts as well as a directory, so a worktree or a submodule is listed rather than missed.
  - The scope is one query parameter resolved in a middleware, so every URL an ordinary single-repository project builds is byte-identical to what it was — the common case cannot regress on this path. It is validated against the project root: a path outside it is refused, never quietly replaced by the project folder, because that would answer with *a* history rather than with an error.
  - Paths cross the boundary in both directions. Git run inside the repository calls the file `src/a.ts`, while the tab that opens it calls the same file `frontend/src/a.ts` — so the file tree's decorations are moved into the project's terms while the panel's own list stays exactly as git reported it, since that list is what stage, unstage, discard and the hunk picker send straight back.
  - The Git Graph panels are opened on the repository, which means the extension can no longer find its project by matching that path exactly: it now resolves the innermost registered project *containing* the panel's root and rebases the file path before opening a tab. Without both halves, a diff opened from the graph named a project that does not exist and pointed at a file one directory too high — a spinner over an empty pane, with nothing to say why.

- **Real file icons, from the `vscode-icons` theme.** Every surface that lists a file — the explorer tree, the tab strip, Source Control, search results, the Problems panel, the command palette, the file picker and the OS file browser — now draws the same glyph VS Code draws for that file, resolved by whole filename first (`package.json`, `Dockerfile`, `bunfig.toml`), then double extension (`.spec.ts`, `.d.ts`), then extension. What it replaces looked deliberate but told you nothing: one lucide `FileCode` glyph tinted a different colour per language, so twenty languages were the same shape in twenty shades. A file icon's whole job is to be recognised before the name is read.
  - The tab strip and the dock, mobile tab switcher and mobile nav all label a file tab with *that file's* icon rather than a per-tab-type one. A strip of eight identical `FileCode` glyphs does not say which tab is which.
  - The artwork is vendored at build time (`bun scripts/gen-file-icons.ts`) rather than resolved at run time, which would mean shipping 1.3 MB of icon bodies and the extension's four lookup tables to draw a tree showing perhaps forty distinct glyphs. 224 glyphs come to 76 KiB brotli in a stylesheet of their own, because these are full-colour drawings with no `currentColor` to inherit and nothing to gain from putting the paths in the DOM — a tree of 500 rows would otherwise carry a few thousand extra nodes for React to reconcile on every expand. It is also how VS Code draws its own icon themes.
  - The theme draws some glyphs twice, and the mapping tables only ever answer with the *light-theme* one. Those are darker: the TOML glyph has no fill at all, so it was black on black on every dark PPM theme. Both drawings ship and the applied theme picks — which costs almost nothing compressed, since the two differ by a colour.

- **Fluent product icons for the app's own chrome.** The rail, toolbars, buttons, menus, status bar and mobile nav now draw Fluent System Icons at 20px Regular — the set `miguelsolorio.fluent-icons` puts over VS Code's product icons — instead of lucide. 207 of the 222 names the app uses have a Fluent equivalent; the other 15 stay on lucide and that is deliberate, because a *wrong* glyph is worse than an inconsistent one: there is no Fluent `git-commit`, no brand mark, and nothing that reads as "match case" or "use regular expression" for the search widget's toggles.
  - The two sets barely share a vocabulary, which is why this is a table and not a rename: lucide's `X` is Fluent's `dismiss`, `Check` is `checkmark`, `Trash2` is `delete`, `Plus` is `add`, `RefreshCw` is `arrow-sync`. Only 72 of the 222 names kebab-case straight across.
  - Icons are imported from `@/lib/icons` now, and a test fails if any file goes back to `lucide-react` — one file that does renders a stroked outline beside a filled one at the same size, which reads as "this button looks slightly off" rather than as an error.
  - The bundle got *smaller*: 953.7 kB → 933.7 kB (gzip 276.5 → 270.4), because 207 per-icon React components collapsed into 173 shared path strings behind one component. Glyphs stay in their native 20px box rather than being re-boxed to lucide's 24, which is what keeps an icon set from looking soft next to its own labels.

### Changed
- **PPM ships its own typefaces: Geist for text, Monaspace for code.** Every stack in the app named fonts and then got none of them. `-apple-system`, `BlinkMacSystemFont` and `Segoe UI` all miss on Linux — the platform PPM is most often self-hosted on — and the generic fallbacks resolve through fontconfig to Liberation Sans, or for a bare `sans-serif` to Liberation *Serif*. So the interface was set in an Arial clone and the editor in whatever `fc-match monospace` happened to answer. `Geist` had been named in the stack since the theme engine landed and was never bundled.
  - **The editor, the diff panes and the conflict resolver are Monaspace Argon at 14px**, with `calt`, `liga` and `ss01`–`ss09` on: the ligatures turn `=>` into an arrow and `!==` into a not-identical sign, and the stylistic sets are where Monaspace's texture healing lives — the part that narrows an `i` beside an `m` so a run like `www.mmm.iii` stops looking like a picket fence.
  - **Inline suggestions are Monaspace Krypton**, a different face at the same metrics. That last part is what makes it safe: Monaco places every character at column times character width, so a ghost-text font with a different advance would slide out of the grid the editor measured with. Monaco has no `inlineSuggest.fontFamily` option, and its own ghost-text rule is loaded *after* the app's stylesheet, so the override has to outweigh it rather than merely match it.
  - **The terminal asks for MesloLGM Nerd Font first** — a shell prompt is full of powerline separators and devicons that only a patched font has — and where that is not installed it now falls back to a bundled set of the icons alone (see *The terminal prompt was a row of boxes on a phone*, below). A terminal that opens during the first paint used to keep whatever fallback was resolved then for the whole session, because xterm bakes the cell size and its glyph atlas from `ctx.font` at `open()`; it now re-measures once the face lands.
  - **The extension panels ask for the same typefaces by name.** A panel is a sandboxed iframe with an opaque origin, so it cannot use the faces the app bundles: a `@font-face` pointing at `/assets/` is a cross-origin fetch the font would need CORS headers to answer, and the file name carries the build's content hash the extension has no way to know. Naming them instead means the git graph and the app match exactly on a host where the fonts are installed, and fall back to the desktop's own UI font where they are not — which is still an improvement on the Arial clone it was getting. One token block, shared by the graph and every panel opened from it.
  - **First paint costs 37 KB for this**: Geist's Latin and Vietnamese ranges are separate files and only the ones a page actually uses are fetched, the code faces wait until an editor or terminal is on screen, and none of them enter the service worker's precache — which stays at 9 entries. The `woff2` files are not re-compressed, because they already are.
- **The language server is off until you ask for it, and a phone never starts one.** It is a real process on the host — one `typescript-language-server` on one project was **854 MB** resident — so it now waits to be asked instead of starting because a file was opened. Turn it on from the chip in the editor's breadcrumb bar, from Settings, or from the command palette; turn it off again from the panel that chip opens. The setting is per device, which is the point: a desktop switching it on must not start a server for your phone.
  - The browser half is behind a dynamic import, so a session that never turns it on never downloads it either — 17.8 KB of client, providers and conversions (5.3 KB compressed) left the chunk that opening a file pulls in. A single static `import` from the editor would merge it back with nothing about the UI looking different, so a test asserts the boundary rather than a comment asking for it.
  - **With the setting off, Monaco's own TypeScript service answers** — completion, hover, signature help — instead of nothing at all. It was unregistered unconditionally, which is right beside a real server (two answers, and the slower one holds the hover widget on "Loading…") and wrong with no server at all: a fresh desktop install and *every* phone had no TypeScript IntelliSense and no setting that could restore it. Its diagnostics stay off, because one file with no `tsconfig.json` and no `node_modules` reports "Cannot find module" for every real import.
  - **A TypeScript server ships with PPM**, so the setting works on a fresh install with nothing else done. A copy in the project's own `node_modules/.bin` still wins, and so does one on `PATH` — the bundled one is the floor, never a preference, or a repository pinned to TypeScript 4 would be analysed by the wrong compiler.
- **Code wraps by default on a phone.** The wrap toggle lived in a toolbar that is hidden below the `md` breakpoint, so a phone could not reach it and the pref defaulted to off — reading any real file meant scrolling sideways line by line. Wrap is now on by default on a phone-sized screen and has a toggle you can reach: in the editor's mobile toolbar, in the diff viewer's toolbar, in Settings and in the command palette. It is a per-device pref, so turning wrap off on a 27-inch monitor does not turn it off on a 6-inch screen.
- **Inline blame is off on a phone.** The annotation on the cursor's line costs a `git blame` for every file opened and a `git show` for every hover, on the device least able to pay for either. It stays available on a tablet and up.
- **A first load of 1 MB instead of 33, and an editor that works offline.** Four things were each undoing the others:
  - The service worker was precaching **488 files / 33.3 MB** on first visit — every language grammar, every theme, and a TypeScript worker most sessions never instantiate. It now precaches the shell it actually needs to boot: **9 files / 1.08 MB**, with everything else cached as it is used.
  - Nothing was compressed. Every `.js`, `.css`, `.html`, `.json`, `.svg` and source map is now built with brotli and gzip siblings and served with the right `Content-Encoding` and `Vary`: **22.4 MB → 4.33 MB brotli, 5.40 MB gzip (81% smaller)**. Both, not just brotli, because browsers only offer `br` on a secure origin and PPM is routinely reached over plain HTTP on a LAN.
  - Monaco was loaded from the jsdelivr CDN, so the editor did not work offline, did not work on an air-gapped machine, and told a third party which files you open. It is now staged into the bundle (13.3 MB of the 14.97 MB on disk — the 14 locale bundles are skipped) and served from PPM itself. The 6.7 MB TypeScript worker is 1.2 MB brotli on the wire and is fetched once, on first use, only by a session with no language server running.
  - Measured after: a cold load of a TypeScript file fetches 23 files / 865 KB, with no failed requests and no fallback to running a worker on the main thread.

### Fixed
- **The Git Graph's commit details panel could not be closed on a touch screen.** Tapping a commit opens a panel over a third of the graph, and the only ways out were the Escape key — which a phone does not have — and tapping the same commit row again, which by then is behind the panel. The two hash chips at the right of its header are now a close button. Nothing is lost by dropping them: the metadata grid two lines below carries the commit and its parents in full and copies either on a click, and the chips were hidden on a phone anyway, where two of them took half the header and left the author's name as "t." with an ellipsis — so that corner of the header now has something in it at the width where closing matters most. Escape still works, and both go through the same dismissal, which also clears the row's highlight and its mark in the scroll bar.
- **The Source Control file tree told you almost nothing about which files had changed.** Names were cut at the *end*, and these names are distinguished by their suffix: `remote-desktop-capture.ts`, `remote-desktop-capture-input.ts` and `remote-desktop-encoder-args.ts` are identical for their first 23 characters, so seven rows in a row read `remote-desktop-…` and the panel could not tell you what it was listing. The names now ellipsize from the *start* — `…p-capture-input.ts`, `…esktop-capture.ts`, `…p-encoder-args.ts` — which is the part that differs, and the full path is still on the row's tooltip.
  - **A chain of directories with one child each is one row**, the way VS Code's explorer folds them: `src` → `services` → `remote-desktop` cost three rows and 36px of the width the filenames needed to convey a single path, and is now `src/services/remote-desktop` on one line with the leading part dimmed so the specific directory stands out. Staging or discarding that row still acts on the deepest directory, not the outermost one.
  - **The tree's connector lines are drawn per level instead of per row.** They had been an elbow positioned by hand inside each row — one offset for a file, another for a folder, against rows of two different heights — so the pieces never met and the result read as scattered dashes rather than as a tree. One continuous rail per level now runs the height of its children.
  - Rows are 44px tall on a touch screen and compact where there is a mouse, and a filename is set at the body text size rather than the size used for labels and metadata.

- **The typing indicator on a streaming chat tab was a smudge, not an animation.** A tab whose reply is still arriving draws three bouncing dots inside its chat-bubble icon, Messenger style. That was written against the old icon set, whose speech bubble is hollow. The bubble PPM ships now draws **two message lines of its own** inside itself — and the dots are laid over the same 16px box in the same colour, so they landed on top of the upper line and the three of them fused into one lumpy bar. At the size a tab actually renders it read as a static blob: the dots were still bouncing, but there was nothing legible left to move.
  - The streaming state now uses the empty bubble from the same icon family — the identical outline with nothing in it — so the dots have the inside of the bubble to themselves. The resting icon is unchanged, and the two are the same shape, so a tab does not appear to swap icons when a reply starts.
  - Checked by freezing the animation at five points across its cycle and rendering both: the old glyph barely changes shape between them, the new one shows three dots plainly rising and falling. A test now asserts the glyph behind the dots contributes nothing but the bubble's outline and its hole, so an icon with its own contents cannot quietly end up back there.

- **Half the shell prompt was invisible on a light theme.** A terminal palette has sixteen colour slots and a background, and two of those slots are *defined* to sit at the extremes — so on a light theme `white` and `brightWhite` land right on top of the background (measured: **1.09:1** and **1.07:1**), and on a dark theme `black` does (**1.10:1**). That is not low contrast, it is nothing at all. oh-my-posh writes its second prompt line in plain ANSI white, which is correct on the dark terminal it was written for, so on a light PPM theme that whole line — the clock, the folder, the path — simply was not on the screen.
  - Recolouring those slots would have been the wrong fix, because the same `white` is *also* the text on a coloured powerline segment, where white is exactly what it should be. The terminal now asks xterm to hold a minimum contrast ratio of 4.5 (WCAG AA, and VS Code's own default), which adjusts the foreground per cell against whatever is actually behind it: every coloured segment renders identically, and only the text that had the bare background behind it moves. Checked by rendering the real prompt in both themes side by side.

- **The Source Control panel's row menus, on a phone.** Long-pressing a changed file opened a desktop dropdown: a small popper anchored to a 20px row, with items sized for a mouse pointer. It is now the same bottom sheet every other long-press in PPM opens — anchored to the bottom of the screen where the thumb is, with a backdrop, 44px rows, and Discard Changes set apart in red below a divider. On a desktop the same menu is on right-click, which the panel did not have at all before.
  - **A folder row could not be expanded on a phone.** Its menu was a plain dropdown whose trigger was the whole row, and a dropdown trigger opens on *tap* — so tapping a folder opened a menu over it instead of expanding it, and nothing else would. Tap now expands and long-press opens the menu, which is the gesture the rest of the app already used.
  - Tapping a file still opens its diff, but the filename is a real button doing it rather than a hand-rolled "was that a tap or a press?" timer — so it is reachable by keyboard, and a press that the browser turned into a scroll can no longer be mistaken for a tap. Both menus are one definition now instead of a desktop copy and a mobile copy.

- **The terminal prompt was a row of boxes on a phone.** A themed prompt — oh-my-posh, powerlevel10k, starship — draws its segment separators, its git status and its language badges from Private Use Area codepoints that only a *patched* font has. PPM named three of those fonts and shipped none, so on any machine without one installed every icon in the prompt was a box or a question mark, while the `↑39 ↓15` sitting between them rendered perfectly — because those two arrows are real Unicode and everything around them was not. Desktops mostly got away with it, since a machine with a Nerd Font installed supplies the glyphs itself; a phone has nothing to fall back to.
  - The icons are now bundled, and only the icons: no letters, no digits, so ordinary text falls straight through to the code face and only the icon codepoints stop at the new one. A fully patched font installed on the host still wins, because it draws the icons *and* the letters in one typeface at metrics fitted together.
  - The whole set is 1.14 MB, which is why it ships as **fourteen** files split along the icon-set boundaries — Powerline, Codicons, Devicons, Font Awesome, Material Design and so on — each declaring the exact range of characters it covers. A browser fetches one only when it actually lays out a character inside it, so a powerline prompt costs **7 KiB**, a prompt with git and language segments about 210 KiB, and the 492 KiB of Material Design icons is downloaded by whoever draws one and by nobody else. Nothing enters the service worker's precache, and the boot shell in fact got 9 KiB *smaller*: the bundler had been quietly base64-ing the four smallest faces into the one file that is precached, which turned the rarest icon sets into an unconditional download for everybody.
  - A face arriving late had to be made to draw. The fetch does not start until something renders one of those characters, which for a prompt is long after the page has settled — and measured in a real terminal, the tofu it drew first is *permanent*: the renderer bakes glyphs into a texture atlas, and nothing repaints it, so the prompt stays wrong for the rest of the session with the correct font sitting loaded in the page. The atlas is now discarded and the screen redrawn whenever a font finishes loading.
  - The font is vendored by a script that pins the upstream version and checks the file against a digest before subsetting it, because a moved tag or a replaced release asset would shift every glyph in the terminal with nothing to point at.

- **Context menus that opened by themselves while you were scrolling on a phone.** Scroll the list of changed files, the tab switcher, or the project list, and a menu would appear over it — nothing you did asked for one, and the list was still moving under your finger. A press that opens a menu is a timer started when the finger lands and cancelled when it moves or lifts, which reads as complete and is not: once the browser decides the gesture belongs to a scroll it *cancels* the touch and stops reporting it, so the timer was never told and finished on its own. It is now cancelled on that event too, in all seven places that hold a press open — the file rows, the shared context menu, the file explorer's rows, the tab strip's drag, the drawer tab bar, the tab switcher and the project sheet. The press is also dropped if what you pressed disappears first, which the git panel does on every file save.

- **The occasional white screen.** Sometimes a page — a file you opened, a session you came back to — rendered nothing at all: no message, nothing to click, just the background. It was always the same thing underneath. PPM's frontend is split into content-hashed files, an upgrade replaces every one of them, and a tab that was open across the upgrade goes on asking for the names it was built with. Four separate faults turned that into a blank page instead of a hiccup.
  - **The server answered a missing script with the app's own HTML.** Any path it could not find fell back to `index.html`, which is right for a page address and wrong for a file the running app is fetching: the browser refuses to run HTML as a module, so the load failed with a message about MIME types that named nothing recognisable. Missing files now come back as a plain 404. The test cannot be the file extension — PPM's addresses contain file paths, so `/project/x/editor/src/main.js` is a page and not a script — so it is the browser's own statement of what the request is for, with the two build-output directories as a backstop for the connections where that statement is not sent.
  - **One failure took the whole app down with it.** A tab type that will not load throws while React is rendering it, and with nothing above it to catch that, React unmounts everything — which is exactly a blank page. There is now a boundary at the root, so the same failure reads "PPM has been updated" with a Reload button, and one attempt at recovering silently happens first: this app's caches are dropped and the page reloads itself once, which in practice fixes it before you notice. Once, not repeatedly — a page that reloads forever is worse than one that explains itself.
  - **Some failures happen before any of PPM's code runs.** The app's startup depends on around forty of those hashed files, and if one is missing the browser never executes any of it — so no boundary, no handler and no message is possible, because nothing that could show one has loaded. That case is now caught by a few lines built into the page itself, which say what happened and offer the same Reload. It stands down the moment the app starts normally, so a slow phone never sees it.
  - **The service worker made all of it permanent.** It had cached that HTML response under the script's own address, and since these files are treated as never-changing, it kept serving it: putting the file back on the server changed nothing, and the tab stayed broken until its storage was cleared by hand. It now refuses to store — or to keep serving — a page where a script belongs, drops superseded caches instead of accumulating them, and an updated PPM takes effect on the next load rather than waiting for every tab to close, which is what had let a tab run last week's code for a week.
  - Separately, a mistyped or truncated address with a stray `%` in it crashed the app on load instead of simply not opening anything.

- **Chat search could not find a session by the name you gave it, and never looked inside the turns that only used tools.** Two unrelated faults behind one symptom: searching for a session's own title returned nothing, and searching for something a tool had done returned nothing either.
  - Only the 50 most recent sessions were listed under their real name. PPM asked the SDK for a single page of sessions, and everything past it fell through to the recovery scan meant for transcripts the SDK cannot parse — which can only rebuild a title by scraping the first 512 bytes of the file. So 165 of 228 sessions in one workspace were listed under their opening prompt ("/recap") instead of the name they had been given, and a search for that name could not match them. A project-scoped listing with no explicit limit now pages the SDK until it is exhausted, leaving the scan the exception path it was written to be; the paginated session list is untouched.
  - A turn that only used tools was dropped from the index entirely. Tool calls and their results are carried separately from a message's prose, and the indexer read the prose alone — so the turns that commit and open a pull request, the most tool-heavy there are, were the least searchable part of a session rather than the most. Two sessions measured here went from 33 and 17 indexed messages to 122 and 76. Tool names, their arguments, their output and nested agent events are all indexed now, capped per event because a single file read can be hundreds of KB. The model's thinking stays out: bulky, and it reads as noise in a result snippet.
  - Neither fix would have reached a transcript already indexed. Staleness was the transcript's modification time and nothing else, so every session was stamped as fresh and a better indexer would never have been asked to re-read one. The index now records which indexer wrote each session and treats a change of indexer as stale, which re-reads all 256 already on this machine.
  - Still missing, and not PPM's to fix: the Claude Agent SDK returns only part of a long transcript, so a session's earliest messages remain unsearchable — one here spans 02/09 11:16 to 03/09 11:03 in the file and is answered from 03/09 05:09 onwards.
- **A light theme no longer shows dark extension panels.** A webview is a sandboxed iframe with its own document, so it inherits none of the app's CSS variables and cannot see which theme is on — the only question it could ask was `prefers-color-scheme`, which is the *operating system's* setting. So the git graph, blame, file history, compare and rebase panels all rendered dark inside a light app on any machine whose desktop was dark. PPM now hands each panel the theme it has actually applied, both as a mode and as its own token values, so a panel matches the app rather than the desktop — including the imported VS Code themes and the mobile overrides, because the values are read from the live document rather than mapped a second time.
  - The panels' own palette is still there for the case where nothing is injected, and its dark half moved off near-black onto a charcoal, so the toolbar, the list and the banded rows read as three surfaces instead of one slab. Rows also band harder in dark than in light: the same percentage is not equally visible in the two directions, and a 3.5% lift of near-white over a near-black row is not.
  - A theme change is posted into the panel rather than rewritten into its HTML, because replacing the HTML reloads it — a graph would refetch every commit and lose its scroll position because you switched to light.
- **Commit messages in the graph are no longer rewritten by their own issue links.** The default rule links `#123`, and it was applied *after* the message had been escaped for HTML — so an apostrophe, which escapes to `&#39;`, had its `39` turned into an issue link, and the row rendered a literal `&#39;` with `#39` in link blue. Every message containing an apostrophe was affected, which was most of them. Patterns now match the raw message and escaping happens as the answer is emitted, so an entity can never be formed and then matched; a URL is also claimed before anything inside it can be linked separately and split it in half.
- **Inlay hints were switched on and never appeared.** tsserver returns hints per *kind*, each off unless asked for, so the editor requested them, the server answered "none", and a feature that looked enabled produced nothing — measured as 0 hints across a 2233-line file, now 462. Parameter names only, which is what makes a bare `true` or a positional index readable at a call site; the type hints VS Code also ships off stay off, because they restate what the line already says.
- **The editor was not using a font that exists.** All three Monaco surfaces asked for `Menlo, Monaco, Consolas` — none of which is present on Linux — so they fell through to whatever generic `monospace` resolves to. The terminal already carried a platform-complete stack; all four now share one, so they cannot drift apart again and render in different fonts on the same machine.
- **A hover in a TypeScript file sat on "Loading…" for seconds** after showing the right answer. Monaco's hover widget merges every registered provider and waits for the slowest; PPM had silenced the bundled TypeScript worker's diagnostics but left its other twelve providers registered, and that worker cannot answer anything before fetching the whole TypeScript compiler. So the language server's answer arrived in milliseconds and then waited behind a download. Monaco's TypeScript service is now unregistered **while a language server is running** — which is what VS Code's renderer does, having no TypeScript worker in it at all — so completions in `.ts` files stop being two merged lists, one of which only ever knew the current file. With no server running it is the only answer there is, so it stays registered, with its diagnostics off: one file with no `tsconfig.json` reports "Cannot find module" for every real import.

## [0.20.10] - 2026-09-17

### Fixed
- **"Set up named tunnel" no longer falls back to the button after a spinner** — on an install that had dismissed the first-run popup, the status refresh following an already-valid Cloudflare sign-in closed the flow before the zone step could open it.
- **A failed setup now offers "Sign in again"** — retrying reuses the existing certificate, so a certificate whose zone no longer exists could only ever repeat the same error.

## [0.20.9] - 2026-09-16

### Added
- **Daily guard for weekly-only Codex accounts** — paces usage across the remaining weekly window, warns and pauses new turns after the daily cap, and can be switched off any time.

### Fixed
- **Codex browser sign-in follows its loopback success redirect** after a pasted callback, completing remote and tunnel-based login instead of waiting at the intermediate redirect.
- **Codex web-search cards and subscription labels are readable** — search results now render their titles, links and snippets, while internal plan names show as ChatGPT plan labels.

## [0.20.8] - 2026-09-16

### Fixed
- **Windows file links in chat now open in PPM** — Markdown links such as `D:/Projects/app/report.md` retain their path instead of being cleared as an unsafe URL scheme.

## [0.20.7] - 2026-09-15

### Fixed
- **Reconnecting overlay clears while chat streams** after the provider assigns a new session ID or reconnects before any events are buffered.
- **Selected model survives the first turn and reload** — model, effort and thinking settings follow the provider's new session ID.

## [0.20.6] - 2026-09-15

### Added
- **Codex context settings with presets** — choose a context window and auto-compaction threshold, enter a custom value, or keep Codex defaults.
- **Shared native provider memory** — Claude and Codex can share provider memory with bounded session context.

### Fixed
- **Chat recovers from stalled realtime connections** — reconnects silent sockets, restores missing completed replies, and applies replay before live events without duplicating history or discarding healthy completion metadata.
- **Session usage follows the selected account** — the toolbar no longer combines one account's name with another account's quota after switching accounts.

## [0.20.5] - 2026-09-15

### Fixed
- **Codex shell cards now show their exit code** ? PowerShell can emit useful table output while still returning a nonzero status for a hidden non-terminating error. PPM preserves and displays that code so a red status is explainable.

## [0.20.4] - 2026-09-15

### Fixed
- **Codex session titles can now be renamed** — renaming no longer sends a Codex session through the Claude SDK; PPM's saved title is used directly.
- **Codex subagent work now stays inside its Agent card while it streams** — each event is linked to the thread that owns it, including nested subagents, so tools no longer spill into the parent transcript or remain stuck loading after completion.
- **Codex Thinking, effort and model changes now carry into every turn** — PPM sends the app-server's reasoning effort and summary settings, displays reasoning summaries, and applies a selected model to follow-up turns as well as the first message.
- **Codex token/cache history and transcript debugging now work** — per-turn token and cache splits are saved for Debug, and managed-account rollouts are found for transcript and image inspection.

## [0.20.3] - 2026-09-15

### Fixed
- **An existing Codex conversation no longer silently starts over when its transcript cannot be found** — resuming or rotating accounts now reports the missing history instead of creating a replacement thread and redirecting the original session to it. New chats still start normally, and a failed initial connection can be retried.

## [0.20.2] - 2026-09-15

### Added
- **Sign in to Codex through the browser** — paste the `localhost` callback URL after signing in and PPM completes the login, so you no longer need device-code login enabled on the ChatGPT account. Works from a phone or another machine, where the callback could never reach this host on its own.

### Fixed
- **Codex switches account by itself when one hits its usage limit** — the exhausted account is parked until its quota returns, the conversation moves to one with room, and the same turn is sent again instead of stopping in front of you.
- **Switching a Codex account by hand now takes effect** — a live app-server keeps serving the account it was spawned on, so the choice used to do nothing until something else happened to kill it.
- **Continuing a Codex chat on another account no longer loses the conversation** — codex resolves a thread only inside its own account directory, so the chat silently started over as an empty one. Its transcript is now carried across first.
- **A ChatGPT Business account no longer shows a phantom "5-Hour" limit** — that plan has a weekly quota and no shorter one, and its weekly figure was being labelled and counted as the 5-hour one, complete with a reset nearly seven days out.
- **Codex's usage panel is the same panel as Claude's** — accounts sit in a sideways strip with a fullscreen grid for comparing them, instead of stacked so that seeing the second meant scrolling past the first, and both now draw the same account cards.
- **The usage chip updates as soon as you switch account** — it used to sit at `--%` for up to two minutes beside a panel already showing the chosen account's quota.
- **Spawned Codex subagents no longer appear as sessions of their own** — each one was listed as a top-level chat that opened with no prompt and never ended; their transcripts now fold into the parent's Agent card, and a session is titled by its opening prompt.
- **A tooltip works wherever it is rendered** — Radix throws rather than warns without a provider above it, which made any component that gained a tooltip in 0.20.0 unrenderable outside the app shell.

## [0.20.1] - 2026-09-15

### Fixed
- **A streaming chat no longer rebuilds every diff line and code block on each tick** — React 19 re-parses `innerHTML` whenever the markup object is recreated, even when the markup is identical (about 1,600 rebuilds per turn, 82% of them no-ops). The objects are now memoised, which cuts the DOM churn of a turn roughly eightfold and most of the CPU a streaming tab burned.

## [0.20.0] - 2026-09-15

### Added
- **Pick the account a chat runs on, before you send anything** — a new chat tab claims an account when it opens and names it in the toolbar, instead of leaving you to send a message to find out. Any other account can be chosen from the usage panel, before or during a conversation.
- **Quick account on/off in the chat panel** — switch an account out of rotation without opening Settings. Codex accounts can now be switched off at all; only Claude accounts could before.
- **Exact reset times on hover** — the relative "resets in 2h 10m" beside each usage bar now carries the precise date and time in your own timezone.
- **Blame** (`@ppm/ext-git-graph` 0.3.0, `Mod+Shift+B`) — who last touched each line of a file, with an age heatmap down the gutter, an author card per commit, "blame before this commit" to walk back through the file's past, and a jump to that commit's diff. It is a panel of its own rather than annotations inside the editor: PPM's extension API exposes no editor, so an extension cannot draw in the gutter. Reachable from the command palette or by right-clicking a file in the graph's commit details.
- **File history** — every commit that touched one file, following it through renames (`--follow`), or the history of just a line range (`-L`). Click a commit for its diff of that file, or blame the file as it stood at that commit.
- **Compare refs** — pick two branches, tags or remotes and see the commits between them beside the files that differ, with ahead/behind counts. Defaults to comparing against the merge base ("since divergence"), which is what a review wants; a direct ref-to-ref diff is one dropdown away.
- **Interactive rebase** — drag commits to reorder them, then reword, edit, squash, fixup or drop, and run it. Reachable from a commit's context menu ("Interactive rebase from here…"). Reword asks for the new message up front, in the panel: git's own `reword` opens an editor mid-rebase and blocks, which the extension API cannot answer, so the message is applied by an `exec git commit --amend` that reads it from the environment — nothing about the message can be re-read as a shell command.
- **Inline blame in the code editor** — the line the cursor is on gets a dimmed "Ada, 3 days ago • fix the parser" after its text, the way GitLens does it. Toggle it from the editor toolbar or with `Alt+B`. The whole file is blamed once and indexed by line rather than re-run per keystroke; because that mapping goes stale the moment you type, the annotation hides itself until the file is saved rather than confidently naming the wrong commit.
- **Stage, unstage and discard individual hunks and lines** — the Source Control panel's file rows gain a "Stage lines…" action that opens the file's diff with a checkbox per changed line. The patch is rebuilt server-side with the `@@` counts recomputed and unselected deletions demoted to context, so `git apply` accepts it; untracked files work too, through a throwaway index that leaves the real one alone. Each hunk is identified by a hash of its own content, so if the file changed since the hunks were listed the selection is refused instead of being resolved against a different diff. A file that is not UTF-8 — or a diff bigger than git hands over in one go — is staged byte for byte rather than mangled.
- **Reflog** — everywhere HEAD has been, and the way back from a bad rebase, a mistaken reset or a deleted branch. Filter by action, then create a branch at any entry (the safe recovery, offered first), check it out, or reset to it. `reset --hard` needs the short hash typed to confirm *and* refuses to run at all on a dirty worktree — there is no reflog for uncommitted work.
- **Submodules** — a dropdown in the graph toolbar, shown only when the repository has any, listing each submodule with whether it is checked out, has drifted from the recorded commit, or is conflicted. Update one or all of them, or open one as its own PPM project.
- **Commit search across the whole history** — the graph's find bar previously matched only the rows already loaded, so a match older than the current page simply did not appear. It can now search messages, authors, code changes (`git log -S`) or a file's history in git itself.
- **Author avatars and hover cards in the graph** — initials-based, coloured deterministically from the email. Nothing is sent anywhere; a real avatar service would mean handing every committer's email to a third party.
- **Merge and rebase by dragging a branch badge onto a commit** in the graph, with a confirmation naming exactly what will happen.

### Fixed
- **Git Graph's integration tests no longer depend on your git config** — they spawn git with a replacing environment, which drops `HOME`, so git never read `init.defaultBranch` and created `master` while every assertion named `main`. The test repository now asks for `main` explicitly.
- **Conflict detection worked nowhere** — the git-graph extension detected an in-progress merge, rebase or cherry-pick by spawning `test` and `cat`, but extensions may only spawn git, node, bun, npx and sqlite3, so the call threw. The caller's `catch` then discarded the whole uncommitted-changes payload, so a repository with conflicts showed no staged or unstaged files at all — the one case where the panel mattered most. The markers are now read through the workspace filesystem API.
- **`ppm upgrade` right after a release no longer fails with "No version matching … (but package exists)"** — bun resolved the new version against a cached package manifest that predated it; the upgrade install now bypasses that cache.
- **A sign-in that Anthropic has revoked is now visible and stops being retried** — the deadline is recorded per sign-in and shown on the card, and a rejected grant is no longer polled every few minutes nor routed to.
- **A schema upgrade skipped its own migration** — the v46 block sat inside the v45 block, so it ran only for a database coming from 44 or below. Every install already at 45 silently skipped it and then read columns that were never created.
- **An account at its 5-hour or weekly cap can no longer be picked** — the cap test now matches the whole-percent figure the usage bars display, so a card reading 100% and a button that accepts the choice can no longer disagree.
- **A chat keeps its account when the session id changes** — the binding was left behind under the old id and the conversation was silently re-routed, which costs a full prompt-cache write.
- **Codex follow-ups typed mid-turn are no longer dropped** — Codex serves one turn per thread and discarded the second without erroring; they are queued and sent when the running turn finishes, and "now" interrupts as the input promises.
- **A teammate's window follows their session live** — it read the transcript once on mount, so a teammate that kept working appeared frozen until you pressed refresh.

## [0.19.12] - 2026-09-14

### Fixed
- **Codex usage reload fetches fresh quota** — the refresh control in the chat usage panel now bypasses the five-minute cache and waits for Codex to return the latest limits.

## [0.19.11] - 2026-09-14

### Fixed
- **Codex quota reset times appear in the chat panel** — the usage panel beside the chat input now shows when both the five-hour and weekly limits reset, matching Settings.

## [0.19.10] - 2026-09-14

### Fixed
- **Newly installed Codex skills appear in the chat picker** — the browser skill cache now expires after one minute and is checked when reopening the picker. Refresh also clears the Codex provider cache, so installing AgentKit no longer leaves the picker stuck on the old list.

## [0.19.9] - 2026-09-14

### Fixed
- **"Screen awake" turns itself off again** — once it came on it stayed on, because a session that went idle while the connection was down, or one whose id the provider re-keyed, was left marked as running with nothing able to clear it. Also stops the tab spinner lingering for the same reason.

## [0.19.8] - 2026-09-13

### Changed
- **Codex chats now use a balanced model by default** — PPM asked for no particular model, so Codex fell back to its most capable and most expensive one for every chat. Settings → AI Provider and the chat's model picker still override it, and "Auto (default)" hands the choice back to Codex.

## [0.19.7] - 2026-09-12

### Added
- **The screen stays on while a turn runs** — a propped-up tablet no longer dims mid-answer, including while the agent waits on a question or an approval. On by default, with a switch in Settings → General and an on-screen marker while it is holding. Needs an HTTPS address; over a plain-HTTP LAN address the browser withholds the API and the switch says so.

### Fixed
- **Ad-hoc scripts can no longer open the production database** — importing a service from a throwaway script was enough to reach live state, and one such script blanked the auth token and deleted every project. Only the CLI, server, supervisor and edge forwarder may now open it; anything else needs `PPM_HOME` set.

## [0.19.6] - 2026-09-12

### Fixed
- **Codex accounts show when each quota window resets** — the card drew two bare percentages while the Claude card beside it counted down; the reset times were already being fetched.
- **The proxy Test dialog follows the provider you picked** — testing a codex connection still called the Claude endpoint, so the reply came back from the wrong engine, and the model list only offered Claude names.

## [0.19.5] - 2026-09-12

### Added
- **Any provider's agent as an API** — point an OpenAI or Anthropic SDK at `/proxy/<provider>` (e.g. `/proxy/codex`) and that provider's agent answers, with `/v1/messages`, `/v1/chat/completions` (streaming included) and `/v1/models` under it. `/proxy/v1/*` keeps serving Claude as before.
- **Image generation and editing over the API** — `POST /v1/images/generations` and `/v1/images/edits` in OpenAI's shape, returning base64. Requires the codex provider; other providers say so instead of hanging.
- **Chat accepts pictures** — send an `image_url` block holding a `data:` URL and the agent looks at it. Remote URLs are refused rather than fetched.

### Fixed
- **Codex no longer strands a process per session** — a session addressed by the id it was created with was neither reused nor shut down, so each one left a ~90 MB codex process running.
- **Token counts appear for codex turns** — usage was reported as zero because the counts arrive on their own notification and were being discarded.

## [0.19.4] - 2026-09-11

### Fixed
- **Accounts sit side by side again instead of stacked** — the usage panel in chat and both Accounts sub-tabs scroll sideways, so several accounts can be compared without scrolling past the one above, and the fullscreen grid view is back.

## [0.19.3] - 2026-09-11

### Added
- **Codex skills show up in the slash picker** — picking one sends it the way codex activates it, so it no longer arrives as plain text that does nothing.
- **Images codex generates appear as pictures in the chat** — with the prompt above them, instead of a file path.

### Changed
- **Settings opens as its own window instead of squeezing into the sidebar** — a category list on the left, the settings themselves on the right, so panes have room to grow. On a phone it opens as a tab you drill into, and the duplicate gear icon in the sidebar rail is gone (there was one in the tab list and one in the footer).
- **Settings categories are grouped** — General and Appearance up top, then AI & Accounts, Integrations and Advanced, instead of one flat list with loose toggles above it.
- **Claude accounts are managed in Settings → Accounts** — adding, removing, enabling, exporting, importing and rotation settings moved out of the popup behind the chat usage chip, which had to fit an account list and four dialogs into a 350px strip. The chip still shows usage and links across. Adding or removing an account now happens in one place rather than two that could disagree.
- **Both account tabs now look the same** — the Codex pane was a different design from the Claude one: raw buttons instead of the shared ones, forms sitting inline down the page instead of dialogs, usage printed as text rather than drawn as bars, and its own colours for the same messages. Switching sub-tabs looked like switching apps. Adding, exporting, importing and rotation are now the same four buttons with the same dialogs on both sides, and both draw accounts as the same card with the same usage bars.
- **Codex sign-ins moved next to the Claude ones** — Settings → Accounts now has a sub-tab per configured provider instead of hiding Codex accounts inside AI Provider’s Codex tab. That tab keeps the provider settings and links across. A provider’s sub-tab only appears once you have configured it.
- **A settings tab can no longer be detached into a second window** — it has a window of its own, so detaching only produced a duplicate with its own remembered position.

### Fixed
- **Codex conversations open with their contents again** — reopening one showed an empty chat while the transcript sat on disk. Existing conversations are relinked on upgrade.
- **Codex usage shows next to Claude's** — quota polling was Claude-only, so the Codex chip stayed blank.
- **The chat toolbar names the Codex account before the first message** — it was blank until a turn started, wherever that account is knowable in advance.
- **Signing in to Codex survives a dropped connection** — the browser could see an error for an account that had in fact been created, and retrying said there was no sign-in to finish.
- **A database connection that fails on a cold network now retries** — connecting over a VPN could fail once and report the database as unreachable.
- **The mobile menu button is now labelled for screen readers** — it was an icon with no accessible name.

## [0.19.2] - 2026-09-10

### Fixed
- **A `▷ Run` button in a `.sql` file now runs one statement, not everything after it** — a comment trailing the semicolon used to leave the statement open, so one Run could fire an `UPDATE` and the rollback written below it in a single go. Semicolons inside strings, comments and `$$` blocks no longer split a statement early either.
- **Editing a cell in a SQL query result saves** — the Save button did nothing and the "pending edits" bar never cleared. Results that can't be traced back to a single table, or tables with no primary key, are now read-only instead of collecting edits that could never be saved.
- **Your custom domain comes back on its own after the machine wakes up** — the connector used to start before Wi-Fi was ready, time out, and fall back to a temporary URL until PPM was restarted, leaving the domain dead. PPM now waits for the network first and retries the domain on its own.
- **`ppm upgrade` right after a release no longer fails with "No version matching … (but package exists)"** — bun resolved the new version against a cached package manifest that predated it; the upgrade install now bypasses that cache.

## [0.19.1] - 2026-09-09

### Fixed
- **Remote Desktop no longer claims ffmpeg is missing on a Mac that has it** — a PPM started by launchd inherits a bare `PATH` without `/opt/homebrew/bin`; ffmpeg is now also looked for in the usual Homebrew / winget / chocolatey / apt locations, and a "not installed" answer is re-checked instead of being cached until restart, so the checklist really does update once `brew install ffmpeg` finishes.
- **"Session not found" when opening a terminal from outside a project** — the remote-desktop checklist's install button opened a shell with no project; such a terminal now starts in your home directory.

## [0.19.0] - 2026-09-08

### Added
- **Remote Desktop works on macOS hosts** — the screen is captured with avfoundation and encoded by VideoToolbox, mouse and keyboard are injected through CoreGraphics (no helper binary to install or sign). Typing from a phone's soft keyboard now goes through as text — Android keyboards send no key codes, so until now nothing arrived — and accented or CJK characters land intact on both macOS (CoreGraphics Unicode events) and Windows (`KEYEVENTF_UNICODE`).
- **Remote Desktop can switch between the host's displays** — a dropdown in the window (top-right, next to the stats toggle) and a Monitor button in the mobile toolbar cycle through them; mouse and touch land on the chosen screen even when it sits at negative coordinates. macOS only for now; Windows keeps streaming the whole virtual desktop.
- **Remote Desktop tells you what the host is missing** instead of hiding the entry or showing a black screen: a checklist before connecting covers ffmpeg (one tap types `brew install ffmpeg` / `winget install …` into a PPM terminal) and, on macOS, the Screen Recording and Accessibility permissions (buttons open the right System Settings pane on the host). Missing input permission still lets you watch in view-only mode.

### Fixed
- **A screen-capture ffmpeg no longer outlives its session on macOS** — the process ignores SIGTERM there and would have leaked one per connection.

## [0.18.16] - 2026-09-08

### Changed
- **Remote Desktop is on by default** — the nav entry now shows on any host with ffmpeg, and opening it first shows a warning (whole screen + input, anyone signed in can use it, beta limits) with a "don't show again" option. Set `REMOTE_DESKTOP_ENABLED=0` to remove the feature from a host entirely.

### Fixed
- **A second PPM on the same machine can no longer hijack your domain** — a dev instance under its own `PPM_HOME` derived the same tunnel name, joined the production tunnel, and the hostname then answered from whichever instance Cloudflare picked. Names now include the PPM_HOME, and setup refuses a tunnel another instance is already serving.

## [0.18.15] - 2026-09-08

### Added
- **Remote Desktop (experimental, opt-in)** — stream and control this machine's desktop from any browser or phone: a floating window on desktop, a full-screen view on mobile with touch and trackpad-style mouse modes, pinch-zoom, two-finger scroll, and an on-screen keyboard with function/combo keys. Off by default; turn it on with the `REMOTE_DESKTOP_ENABLED` env var and PPM auth enabled. Still hardening — not for a public tunnel yet.
- **Verified database backups** — hourly `VACUUM INTO` snapshots of the config DB with grandfather-father-son retention, plus `ppm backup` / `ppm restore`.

### Fixed
- **Named tunnel setup is in English** like the rest of the interface — the first-run popup and Tunnel Manager section shipped in Vietnamese by mistake.
- **Nested subagent activity shows on the Agent card** instead of the card freezing on the forking step while a sub-subagent runs.
- **Picture-in-picture keeps a question card's custom input focused**, so you can keep typing an answer after popping the tab out.
- **Tab favicon and title stay scoped to their own window's project** instead of following whichever project was focused last.
- **A disabled account stays disabled** across token refresh, re-add and import; a parked account's token is proven before it re-enters the rotation.

### Changed
- **A clientless AI session holds its subprocess for the real prompt-cache lifetime**, so the next prompt reuses the warm cache instead of paying a cold start.

## [0.18.14] - 2026-09-07

### Added
- **Send a tab straight to picture-in-picture** — right-click a tab (chat, terminal, editor…) and pick "Open in picture-in-picture" for an always-on-top window in one step; closing it puts the tab back in its strip, with no floating window left behind. Chrome/Edge, desktop.

## [0.18.13] - 2026-09-07

### Added
- **Stable public URL on your own domain** — a named tunnel via Cloudflare login pins PPM to `https://<prefix>.<zone>`, no more rotating URL on restart or hibernate; quick tunnel stays the default and the fallback.
- **Quick-tunnel fallback warning** — if a named tunnel fails to start, or its hostname stops resolving, PPM falls back to (or stays on) the quick tunnel and shows why.
- **Temporary link alongside your domain** — the share card can add a throwaway trycloudflare link without touching the permanent one, for sharing once without handing out your hostname.
- **Early notice when the domain stops answering** — a warning appears after about a minute instead of five, and the cloud heartbeat now reports the real state instead of always saying "online".

### Changed
- **Named tunnel setup requires `auth.enabled`** — the popup stays hidden and every mutating tunnel endpoint 403s while PPM auth is off.
- **`~/.cloudflared` is now refused by the file browser API**, the same protection the PPM config directory already had, covering read/copy/move/upload.
- **`ppm stop`/`ppm down` on Windows only kill this PPM's own cloudflared** — the old image-wide `taskkill` also took down every other cloudflared on the machine (another PPM instance, your own tunnels), rotating their URLs.
- **Tunnel and auth secrets are masked wherever config is echoed back** — `ppm config get`, the extension RPC, and `ppm status` never print a raw token, even when an ancestor object (`tunnel`, `auth`) is requested.

### Fixed
- **Share card showed a retired URL** — it kept the first link it ever saw, so it still offered a temporary URL minutes after a permanent one went live; the cloud heartbeat had the same stale value.
- **The offline screen no longer tells you to hunt for a new link** when you arrive through your own domain — that address never changes; it now offers your local-network address instead.
- **Auto-start status works on machines with no service manager** instead of failing outright.
- **File watching on Linux** attaches per-directory handles rather than delegating subtrees, with a larger per-project budget.
- **Notification "Clear all"** now reaches rows that were never created, so unread counts cannot get stuck.
- **Chat toolbar controls stay reachable in a narrow chat pane.**

## [0.18.12] - 2026-09-05

### Fixed
- **npm package no longer includes local investigation scripts** — the 0.18.11 tarball shipped a `.spike/` scratch folder by mistake; it is now excluded.

## [0.18.11] - 2026-09-05

### Added
- **Open any tab in a floating window** — right-click a tab → "Open in window". The tab moves, it does not reload: terminal scrollback, editor undo history and a streaming chat all carry over. Closing the window puts the tab back where it came from; the window is restored on reload. Desktop only.
- **Picture-in-picture for every window** — a titlebar button (Chrome/Edge) sends a floating window — Explorer, System Monitor or a popped-out tab — into an always-on-top window that stays over other apps; menus and dialogs open inside it. Close it or press "Bring back" to return.

### Changed
- **All floating windows share one titlebar** — the macOS/Windows skin chosen for Explorer now applies to every window, so they look alike.

### Fixed
- Chat pickers, the file picker and slash-command list close and navigate correctly when their tab lives in another window.
- Closing a window with a caption button no longer logs an error from the abandoned titlebar drag.

## [0.18.10] - 2026-09-05

### Added
- **End a whole app from System Monitor** — the × on a group row ends the app and all its helper processes in one confirm; groups holding a PPM or system process stay disabled.
- **Resizable process columns** — drag a header's right edge to resize CPU/RAM/Disk/GPU/Net, double-click to reset; widths are remembered per device.

### Changed
- **Trend/Age column removed** from the process table — it starved the process name; uptime now shows in the name tooltip.

### Fixed
- **Aurora Light surfaces are opaque again** — dropdowns, bottom sheets and stacked windows no longer let content bleed through; the pre-theme first paint matches too.

## [0.18.9] - 2026-09-04

### Added
- **System Monitor is now a Task Manager for the whole machine** — CPU per core, RAM, disk, network and NVIDIA GPU charts, plus every process grouped by app with live CPU%, RAM, disk I/O and GPU usage; sort by any column, search, filter to PPM's own processes. Opens as a floating window on desktop and a tab on mobile. Works on Windows, where the old monitor showed nothing.
- **End a process from the monitor** — with a confirm dialog and an optional "end child processes" switch. PPM itself, its tunnel and OS-critical processes are refused.

### Fixed
- **Enabling autostart on Windows no longer fails with "Access is denied"** for standard accounts; the logon task is registered from a task definition, and the 72-hour run limit schtasks applied by default is lifted.

## [0.18.8] - 2026-09-04

### Fixed
- **Images the assistant opens show in the transcript again** — attachments live in the PPM directory, which is shielded to keep the credentials database off the file routes, so every attachment preview, editor open and download answered 403.
- **Seeking an AVI over a tunnel no longer sticks on "Transcoding failed"** — each seek left an ffmpeg job running to the end of the file until the slots ran out.
- **The video player keeps volume, mute and speed across loads**, and rapid seeks no longer stall at 0:00.

## [0.18.7] - 2026-09-04

### Fixed
- **Uploading into Desktop, Documents or Downloads on a Windows host no longer claims the file already exists** — those folders carry Windows' ReadOnly flag, which the upload path misread as a name collision; Replace then failed on a file that was never there.

## [0.18.6] - 2026-09-04

### Added
- **Working teammates show under the conversation** — a bar lists whoever is still running, with the step they are on and how long they have been at it; tap one to open its session. A teammate only produced a card when it was first spawned, so later rounds of work were invisible unless you opened the team panel.

### Fixed
- **Opening a team member works on mobile** — the tap did nothing, because the window it opened is desktop-only; it now opens a full-screen sheet.

## [0.18.5] - 2026-09-04

### Added
- **Upload progress panel in the file explorer** — every file shows its own progress, state and error, with Cancel per file and Cancel all; on mobile it lives in a bottom sheet.
- **"Apply to all" on the name-collision prompt** for uploads and copy/move.

### Fixed
- **Uploading several files that already exist no longer hangs at 100%** — concurrent collision prompts overwrote each other, leaving one file waiting forever. Prompts now queue one at a time.
- **Replace during upload moves the old file to the Trash first**, as the prompt promised and as copy/move already did.
- **The Upload… picker reliably delivers the chosen files** on Chromium.

## [0.18.4] - 2026-09-04

### Changed
- **Team members stand out from one-off agents in chat** — a named teammate now leads its card with its handle and gets its own icon, so it is no longer mistaken for a scout that answers once.

## [0.18.3] - 2026-09-04

### Added
- **Agent team panel shows who is working and how far along** — each member's live status, current step, model and elapsed time, split into Members and Messages tabs.
- **Click a team member to replay its whole work session** in a floating window.
- **Team conversation now shows both directions** — teammates' replies were only ever recorded in their own session, so the panel used to show tasks going out and nothing coming back.
- **Upload files into the File Explorer** — toolbar button on desktop, mobile picker, and drag files from your OS straight onto a folder.
- **Video player with rotate/flip, playback speed, volume and keyboard shortcuts**; unsupported formats are transcoded on the fly and video seeks properly on slow connections.
- **Open a folder in a dock terminal** from the explorer or the project tree.
- **Send a code block from chat to a terminal, and terminal output back to chat.**

### Fixed
- **Agent teams appear again** — the current AI engine no longer announces team creation the way PPM listened for, so the Team button never showed even with a team running.
- **Team messages are readable** — a task assignment rendered as a wall of raw JSON instead of its subject and description.
- **A backgrounded agent card stays running** until the agent reports back, instead of going idle while it is still working.
- **The session token is now required on every WebSocket connection.**

## [0.18.2] - 2026-09-03

### Fixed
- **Aurora Dark panels are opaque** — dropdowns, bottom sheets and stacked windows no longer show the content behind them through the glass tint.

## [0.18.1] - 2026-09-03

### Added
- **"New" tag on the File Explorer button** (desktop rail and mobile drawer) so the 0.18.0 feature is easy to spot.

### Changed
- **New/beta feature tags come from one list** — the "beta" pill on Teams and the new tag share a single registry, so adding or retiring a tag is a one-line change.

## [0.18.0] - 2026-09-03

### Added
- **OS File Explorer window** — a floating, resizable, multi-instance window that browses your whole computer, not just registered projects.
- **Windows / macOS chrome, matching your OS** — Linux gets the macOS look; a Settings override lets you pick either regardless of platform.
- **List, Icons (with thumbnails) and Column (Finder-style) views**, remembered per preference, with keyboard navigation in every view.
- **Sidebar with drives, known folders (Desktop/Documents/Downloads/…) and your OS's pinned folders** (Quick Access, Finder Favorites, GTK/KDE bookmarks), plus PPM's own pins.
- **Double-click opens the right thing** — code/markdown/images/PDF/CSV/video open in PPM's existing tabs; an external `.db`/`.sqlite` file opens in the same table/query viewer projects use.
- **Full OS-style file actions**: Cut/Copy/Paste (including between explorer windows and the project tree), Rename, Move to Trash (with a "Delete permanently" fallback where there's no trash), New file/folder, Copy path, Download, Properties.
- **Drag and drop entries** between explorer windows, onto sidebar places, and onto the project tree — hold Ctrl to copy instead of move.
- **Mobile**: the same explorer opens as a full-screen sheet with long-press actions, multi-select, and a single-column Finder view.
- **Sort by name, size, date or kind** from the toolbar or the right-click menu, in every view.

### Changed
- **Long-press opens context menus after 400 ms** (was 500 ms) everywhere in the app.

## [0.17.57] - 2026-09-03

### Fixed
- **Agent cards keep their tool calls after leaving and reopening a session** — newer AI engines store each agent's activity in a separate transcript file, so reopening showed empty Agent cards and stray agent tool calls in the main chat; the separate transcripts are now merged back into their cards, and an agent event that can't find its card is no longer shown loose.

## [0.17.56] - 2026-09-03

### Fixed
- **A finished chat no longer keeps showing as streaming** — the AI subprocess stays alive between turns, and its stray notifications (skills changing on disk, for one) flipped the session back to "running" with nothing behind them to end it. The tab spinner then ran forever and a page reload did not clear it.
- **The tab spinner clears itself after a dropped connection** — a turn that ended while the app was offline left the indicator on until a full reload. Indicators are now re-checked against the server on every reconnect and project switch.
- **PPM no longer dies when you close the Terminal window you started it from (macOS)** — Terminal.app terminates every process that originated from a window when the window closes, even ones that detached from it, and `ppm start` had been spawning the supervisor directly from your shell. It was meant to hand off to launchd but a status check made that path unreachable, so the "Auto-restart enabled" message was never true. `ppm start` now runs the supervisor under launchd on macOS, which Terminal cannot reach and which restarts it after a crash; the job inherits your shell's `PATH` so chat tools still find `bun`, `node` and Homebrew binaries. If launchd refuses, it says so instead of claiming auto-restart. An instance started by an older version stays terminal-owned until you `ppm stop && ppm start` once.

## [0.17.55] - 2026-09-02

### Fixed
- **A new release can be installed the moment it is announced** — opening the version chip now asks the registry directly instead of reusing an answer up to five minutes old, and a version named in the release notes is enough to offer the update. The panel used to list a new version while refusing to install it.
- **An update found by the background check is no longer withheld** — the two version checks ran on separate clocks and the fresher of the pair could be ignored.

## [0.17.54] - 2026-09-02

### Added
- **Light or dark can be chosen on the login screen** — the saved theme sits behind the password, so a new browser or a fresh share link had no way to reach light mode before signing in.

### Changed
- **A client that has never picked a theme follows the system appearance** — it used to come up dark whatever the OS was set to. An existing choice is untouched.

### Fixed
- **The login screen's dotted backdrop shows up in light mode** — the dots were a hard-coded white, so they disappeared against a pale background.

## [0.17.53] - 2026-09-02

### Fixed
- **Starting the dev server no longer takes over the public URL** — since 0.17.50 the shared link is served by a small forwarder that looks up the running server's port in a file, and `bun dev:server` wrote its own port there, so the public URL quietly served the dev instance instead. Only the server the supervisor started publishes that now, and the supervisor puts it back if anything else overwrites it.
- **A background task finishing no longer ends your turn** — the notification was treated as the turn's result, so the assistant stopped mid-work.

## [0.17.52] - 2026-09-02

### Added
- **Claude Fable 5.1 is selectable** — Anthropic's new flagship model (`claude-fable-5-1`), released 1 September, is now in the model picker, `ppm init` and the proxy test dialog.

## [0.17.51] - 2026-09-01

### Fixed
- **File changes are reported again after a directory is deleted and recreated (Linux)** — switching git branches, or any `rm -rf x && mkdir x`, left everything under that directory silently unwatched until a restart. The runtime cannot revive a watch on such a path, so PPM now falls back to polling just those directories.
- **The resource panel and tunnel list no longer come back empty on slim Linux images** — both read the process table through `ps`, which minimal containers do not ship, and treated the missing command as "no processes". They read the kernel directly now.

## [0.17.50] - 2026-09-01

### Fixed
- **The public share URL survives an upgrade** — it rotated whenever a leftover background process from a chat kept the old server port open, because the tunnel is tied to one port and had to be recreated when the server moved. A small forwarder now owns the public port and passes traffic to the server wherever it lands, so upgrades, restarts and crashed servers no longer change the link you shared. A dead `cloudflared`, a reboot or resuming from sleep still can.
- **The port stops creeping upward** — each time this happened the server took the next port (3212 → 3213 → 3214) and never went back. It no longer needs a fixed port at all.

## [0.17.49] - 2026-09-01

### Fixed
- **Subagent tool activity no longer spills into the main chat** — since the SDK upgrade a background agent keeps running after the turn ends, and its tool calls rendered as loose top-level entries; they now stay nested under the Agent card, both live and after reload.

## [0.17.48] - 2026-09-01

### Fixed
- **AgentKit skills work again** — `/ak:debug` and the rest stopped resolving after Claude Code changed how it names a plugin's skills, and every one of them was listed twice in the picker. PPM now uses the name the runtime actually registers (`ak-engineer:ak-debug`) and converts the old one for you, so what you already type keeps working.

### Added
- **A message sent from another device now appears** — with the same chat open on a phone and a laptop, a turn started on one showed only the reply on the other.

## [0.17.47] - 2026-08-31

### Fixed
- **A chat no longer dies for good on an image the API will not accept** — the bundled Claude Code SDK was 105 releases behind, and on that build a single oversized image in the history failed every later message, plain text ones included. Updating it clears the whole class of failure.
- **A chat that still hits a refused image now repairs itself** — the offending image is dropped from the history and the message retried, instead of repeating "Invalid request sent to the API" with no way out from inside PPM.
- **The update button appears as soon as you open the app** — the check only replayed what the background service last recorded, and that lands five minutes after startup, so a window opened before then offered no update while the release notes beside it already listed the newer version.

### Changed
- **Image cleanup now works on the chats that need it** — the session debug panel refused any history over 64MB, which was exactly the ones worth cleaning. It streams the file instead, and counts images you attached separately from ones a tool read, since only the first have no copy elsewhere.

## [0.17.46] - 2026-08-31

### Fixed
- **Continuing a long chat no longer costs several times more than it should** — a chat's whole history is re-sent to Claude on every message, and that is only cheap while it still matches a cached copy, which is held per account and expires after five minutes. Refreshing a tab, switching apps on a phone or letting a laptop sleep ended the chat's process, and the next message went to whichever account came next in the rotation — paying full price for the entire history again. A chat now stays on one account and keeps its process across a reconnect.
- **A chat no longer hops between accounts when they are all near their 5-hour limit** — it used to swap accounts on every message in exactly the situation where swapping costs the most, since each swap re-sends the history uncached. It now stays put unless another account genuinely has room.
- **A chat no longer stays stuck on an account whose weekly limit is spent** — the check only looked at the 5-hour window, so an account with nothing left for the week kept serving as soon as that window reset.
- **The chat header shows the account serving *this* chat** — with two chats open on two accounts it named whichever one ran most recently, so at least one of them was wrong.
- **Usage for a newly added account appears right away** — it used to stay blank until the next scheduled refresh.

### Added
- **A chat now tells you when a message cost more than it had to** — a note under the reply explains how much of the history was re-sent uncached, roughly how many times more that made the message cost, and what restarted the chat.
- **Per-message token and cache history** — the session debug panel (bug icon) lists recent messages with how much of the history came from cache, what it cost and which account served it, so an expensive chat can be compared against its own cheaper messages.

### Changed
- **An idle chat releases its process once its cached history expires** — timed from its last message rather than from when the tab closed, so a process is never held alive protecting a cache that has already lapsed.
- **At most five idle chats keep a process warm** — beyond that the longest-idle one is released first, which bounds memory when chats are left open across several devices.
- **The account is no longer repeated under every reply** — it appears once in the header, for the chat it belongs to.

## [0.17.45] - 2026-08-31

### Fixed
- **Updating no longer leaves a second copy of PPM running** — each update started a replacement that the system service manager could not see, so it started one of its own as well. The abandoned copy kept its server, its chat agents and its own public tunnel alive, and the copies piled up with every release until the machine ran out of memory. Updates now hand back to the service manager, so exactly one copy survives.
- **Chat agents are shut down with the server that owns them** — on macOS and Linux they were only reachable through a shortcut that never actually applied, so they outlived their server by days, holding memory and keeping its port occupied. They are now found and stopped properly.
- **A port that is already taken is reported instead of quietly worked around** — PPM used to slide onto the next free port and keep running there as an extra instance. It now clears out its own leftovers and otherwise says what is holding the port.

## [0.17.44] - 2026-08-31

### Fixed
- **Background command logs open again on macOS** — the output panel showed "Access denied" because newer SDK builds write logs to `/tmp/claude-<uid>/…` and the server only allowed the old folder name.

## [0.17.43] - 2026-08-31

### Changed
- **Reloading on mobile no longer re-downloads the whole app** — app files are cached by the browser (~7MB → ~0 per reload) and API responses are gzip-compressed (~5-8× smaller), cutting a reload on 4G from ~9.5MB to ~130KB.
- **Opening a chat no longer downloads its transcript twice** — the redundant refresh right after connecting is skipped when nothing changed, which also stops transcript images re-downloading.

## [0.17.42] - 2026-08-31

### Changed
- **The file explorer no longer freezes on huge folders** — opening a 700-entry folder like `node_modules` used to lock the page for half a second; only the rows on screen are drawn now, so it opens in a blink at any size.
- **Folders open instantly when browsing remotely** — the explorer loads one level ahead of your clicks in the background, and a 4-level dive over a tunnel dropped from ~1.2s to ~0.2s by fetching the levels in one request.
- **The explorer remembers which folders you had open** — reopening a project restores them in a single request instead of starting collapsed.

## [0.17.41] - 2026-08-30

### Fixed
- **Upgrading no longer changes the public tunnel URL when a leftover dev server is holding the port** — processes started from chat (like `bun run dev:web`) could keep the dead server's port reserved, forcing the new server onto another port and rotating the tunnel address. They are now cleaned up during startup.

## [0.17.40] - 2026-08-30

### Fixed
- **A stalled connection could leave the usage readout and the chat transcript loading forever** — both waited on a request with no time limit, so on a connection that never answered they stayed stuck until a reload, the same way the message box did in 0.17.37. Requests that share an answer between components now stop sharing one that has gone quiet, so a single stalled connection can no longer hold back everything asking for the same thing.

## [0.17.39] - 2026-08-29

### Added
- **A login started in the terminal can be finished from your phone** — `aws sso login` and friends listen on a port of the machine, so signing in on another device leaves them waiting forever. The link list now says which port a login returns to, and takes the address the sign-in landed on so the machine can deliver it.

### Fixed
- **The terminal lurched every time the mobile keyboard opened** — the dock measured itself against a viewport that ignores the keyboard, then jumped and left the terminal a few rows tall. It now takes the whole visible area while you type, keeps the toolbar directly above the keyboard, and tells the shell about the new size once instead of on every frame of the animation.
- **A see-through band sat under the mobile terminal toolbar** — the sheet was being lifted off the bottom of the screen, and its background went with it. The sheet stays put now and only its contents move.
- **Dropped the stray divider between the dock's drag handle and its tab bar.**

## [0.17.38] - 2026-08-29

### Added
- **The terminal can be selected and copied on a phone** — a Select button turns a one-finger drag into a real selection. Copy falls back to the last command's output when nothing is selected, and now says what it copied.
- **Links printed by the terminal are tappable** — a Links button lists the URLs in the scrollback to open or copy, so an `aws sso login` code no longer has to be read off a screenshot.

### Fixed
- **Every button in a mobile dock tab did nothing** — the terminal toolbar, its keys and its clipboard actions were all inert because the tab's DOM sat outside the container React delivers events to. Typing still worked, which made it look like only the buttons were broken.
- **The mobile terminal toolbar was cut off by the browser chrome** — the dock sheet handed its content the full sheet height while the drag handle sat above it, pushing the bottom row into the home-indicator band. The last two keys were also stranded off-screen with no hint the row scrolled.
- **A toast covered the toolbar that raised it** — toasts sat bottom-left, over the mobile dock's key row, and ate the next tap. They now appear at the top on phones.

## [0.17.37] - 2026-08-29

### Fixed
- **A new chat tab could open with no message box until you reloaded** — the input waited on the draft request, which on a stalled connection never answered and never failed. That one stalled request also held back every chat tab opened after it. Requests now give up after 30 seconds without a reply, and the input appears within 3 seconds either way.

## [0.17.36] - 2026-08-29

### Fixed
- **The whole app went blank at a plain address whenever the Teams tab was the open one** — the group dialog asked for a random id that browsers only hand out over `https://` or `localhost`, and it asked on every render rather than when the dialog opened, so the failure took the entire page down instead of just the dialog.
- **A split panel could be left blank with no way to close it** — a panel holding only a tab belonging to a project that no longer exists showed no tabs, no empty state and no close button. Affected layouts are now repaired on load, and an empty panel can be closed from a button or a middle-click.

## [0.17.35] - 2026-08-28

### Added
- **The image viewer zooms, pans, rotates and flips** — pinch on a trackpad or touch screen, wheel or drag with a mouse, plus fit, actual size, a zoom readout, download, copy, and arrows to walk the other images in the same conversation.
- **Session debug can clear the images out of a transcript** — a conversation re-sends every image it holds each time it resumes. The dialog now counts them and removes either the oversized ones or all of them, warning when an image is past the 2000-pixel limit the API rejects anyway.

## [0.17.34] - 2026-08-28

### Added
- **Images the assistant reads now appear in the chat** — a `Read` on an image file shows the picture beside its dimensions, size and path, with actions to open it in the editor, copy the path, or view it full size. The card used to print the image's raw base64 instead, sending roughly 1.4MB of text per megabyte of image to the browser with nothing truncating it.

## [0.17.33] - 2026-08-27

### Added
- **Claude's own slash commands now show in the picker** — `/context`, `/init`, `/usage`, `/goal`, `/review` and the rest live inside the Claude CLI with no file on disk, so the picker never found them. They are now fetched from the SDK once per project.
- **`/clear` opens a new chat tab** — the SDK treats it as a no-op because session lifecycle belongs to the app. Any text after it becomes the tab title, and the chat it was cleared from is recorded.

### Fixed
- **Searching the slash picker ignored what you use most** — the unfiltered list was ordered by recent use, but typing reordered it alphabetically. Recent commands now stay on top, promoted just enough to beat an equally relevant match.
- **A terminal tab could not be closed from the editor grid** — closing it moved the terminal into the dock and pulled the dock open. Parking a live session is now only the explicit "Move to Dock" action.
- **The dock covered the whole screen on mobile after a reload** — a dock left open on desktop synced across and reopened as a full-height sheet. Restored dock state now starts collapsed on mobile.

## [0.17.32] - 2026-08-27

### Fixed
- **A forked chat and the chat it was forked from could not both appear in the history list** — the list showed one of the two and hid the other, and which one it hid kept changing: refresh after working in the fork and the original was gone, refresh after working in the original and the fork was gone. Pinning one of them brought both back, which was the only reliable way to reach either. Forking a chat and editing one of your earlier messages both create a new chat behind the scenes, and the history list deliberately folds the versions of an edited message into a single row, so that revising one message five times does not leave five near-identical rows behind. The two kinds were not being told apart, so a fork — a separate conversation you opened in its own tab on purpose — was folded in as though it were just another version of an edited message, and only whichever of the pair had been written to most recently survived the fold. A fork is now recorded as a conversation in its own right and always keeps its own row, whichever side you last used. Edited messages still collapse into one row, with the other versions reachable from the arrows on the message itself. Forks and edits made before this release can no longer be told apart, so all of them are now treated as forks and will each keep a row — a message you had revised several times may therefore show more rows in the list than it used to.

## [0.17.31] - 2026-08-27

### Added
- **A finished reply now tells you which of your files it changed** — at the end of every reply that touched a file, the row of buttons underneath it gains a small summary reading something like "4 files +312 −41". Opening it lists the files that reply changed: what happened to each one — created, overwritten, edited — how many times it was touched, and how many lines went in and out. Opening one of those files lists that file's individual edits with their diffs. Every row is also a jump: clicking one scrolls the conversation back to the exact tool card that made that change and flashes it, so the summary acts as an index into a long reply rather than as a second copy of it. On a phone it opens as a sheet from the bottom of the screen; on a desktop it opens beside the reply as a two-pane panel you can move through with `j` and `k` and jump from with `enter`. It appears only on replies that actually changed a file. Two things worth knowing: the separate edits to one file are shown one by one rather than merged into a single before-and-after, because each edit describes only its own fragment of the file and those fragments cannot be stitched back together; and edits made by a sub-agent appear while the reply is still running but are gone from the summary after a reload, because a sub-agent's steps are never written to disk, so after the fact there is nothing left to list.
- **A share link that survives a restart** — the share link PPM hands out changes every time it restarts, so a link you sent to your phone has usually stopped working by the next day. A permanent address that always points at your machine was already available, but nothing in the interface said so: the only way in was an unlabelled icon in the side rail. The share popover now explains the rotation while you are signed out, offers to set a permanent address up, and shows that address once it is linked; if it cannot read your current one it now says so rather than looking as though you have none, which previously risked quietly replacing a link already in use. It is reachable from the command palette on both desktop and phone, and the startup banner mentions it when you are sharing without one. Claiming an address no longer requires the command line.

### Fixed
- **Notebook edits showed a blank file path** — the card for an edit to a notebook displayed no path at all, because it looked for the field the other file tools use rather than the one notebooks are passed under.

### Changed
- Two claims that were not true have been dropped from the documentation: browser notifications do not currently arrive at all — only Telegram does — and the cloud stores an account email alongside machine names and share addresses.

## [0.17.30] - 2026-08-26

### Fixed
- **Every copy button did nothing when PPM was opened at a plain address** — reaching PPM over `http://` rather than `https://`, which is what happens with a Tailscale machine name or a bare LAN address, left every Copy in the interface inert: copying a chat message, a code block, a file path, a project path, a share link, a proxy setting, a set of database rows. Worse, most of them still reported success — the button flipped to a tick, the toast said "URL copied" — while nothing had reached the clipboard. Browsers only hand out the clipboard interface to pages served over a secure connection, of which `localhost` counts as one and a plain address does not, so on those addresses the interface was simply absent; PPM asked for it anyway and quietly discarded the resulting error. Copies now go through one shared routine that falls back to the older selection-based method, which browsers still allow on plain addresses, so the same buttons work at whatever address you happen to be using. The ones that report an outcome now report the real one, and the two account-backup buttons still fall back to downloading a file. Pasting *from* the clipboard is a separate permission that plain addresses genuinely cannot be granted, so terminal paste and importing database connections from the clipboard still need a secure address; the mobile editor's paste button already offers a long-press box for that case.

## [0.17.29] - 2026-08-25

### Fixed
- **PPM said it had started but nothing answered** — `ppm start` printed the local address and a share link, yet neither localhost nor the link ever responded, and the status file kept insisting everything was running while every process it referred to was already dead. Two things went wrong in sequence, both on Windows. First, before starting the server, PPM briefly listens on the port itself to make sure it is free; starting the share tunnel at the same moment made Windows hand the tunnel a copy of that short-lived listening socket — a copy the tunnel never closes — so the port stayed occupied and the real server could never take it, timing out after ten seconds on every attempt. Second, the supervisor then went looking for whichever process was hogging the port so it could clear it out, and the answer came back as the supervisor itself — which it dutifully killed, taking the server, the tunnel and its own status reporting down with it. That is why the status file still said "running": nothing was left alive to correct it. The port check and the starting of child processes now take turns instead of overlapping, so the socket can no longer leak into a child; and if the port ever does show up as held by the supervisor itself, it restarts the tunnel — the only thing that can actually be holding the leaked copy — rather than killing itself.
- **PPM's reserved memory could grow without limit on Windows** — the supervisor takes a periodic inventory of the helper processes the server has started, so that after a crash it knows exactly what to clean up. Each inventory launches a PowerShell and builds a list of every process on the machine, which is fine on its own — but on a busy machine one inventory could still be running when the next fired, and every simultaneous run permanently reserved a chunk of memory that was never returned to the system. Left long enough this ratcheted up to an observed 19GB of reserved memory against 1GB actually in use. Inventories now run one at a time — a tick that finds the previous one still running simply skips its turn — and a PowerShell that gets stuck is cut off after twenty seconds instead of lingering forever.

## [0.17.28] - 2026-08-21

### Added
- **Press the up arrow to bring back what you typed before** — the composer now keeps the messages you sent in this chat, the way a terminal keeps your command history. From an empty composer the up arrow steps back through them one at a time and the down arrow comes forward again; start typing and whatever you recalled turns back into an ordinary draft. Anything the composer added on the way out is stripped back off, so you get what you actually typed, and if the message was addressed to a particular agent that comes back as a chip rather than as text you have to delete by hand. The arrows only do this while the composer is empty, so they still move the cursor around inside a draft you are in the middle of writing.

### Fixed
- **PPM was quietly using up the machine's file-watching capacity** — watching a single project could consume hundreds of thousands of the system's file-watch slots, and on Linux those slots are shared with everything else running, so editors, language servers and dev servers could start missing file changes or fail to watch anything at all. On one machine PPM alone held 359,058 of the 524,288 available, with the system at 91.6% overall. Asking to watch a folder and everything beneath it looks like one request, but the operating system charges for it one folder at a time, and PPM was asking for the entire project — dependency folders included — then discarding the notifications it did not want after having paid for them. In this repository that meant 18,731 folders watched in order to usefully follow about 200. PPM now decides what to watch before asking instead of filtering afterwards, leaving dependency, build and cache folders out from the start, which brings the same repository down to 198. There are also limits per project and across all of them so no single project can run away with the machine's capacity, and a folder that cannot be watched is now reported rather than silently going quiet over that part of the project. Separately, a project that never stopped changing — a build running, a large branch switch — could stop reporting changes to the editor and file tree entirely, because every new change pushed the notification further out; they now go out on a steady beat.

## [0.17.27] - 2026-08-19

### Added
- **The message navigation no longer sits on top of the conversation** — the two round arrows anchored to the bottom-right corner of a chat floated above the transcript rather than beside it, so on longer messages they covered the last line or two of your own text and clipped the right edge of whatever tool result happened to be underneath them. They are replaced by a single dim dot about a third of the size, which stays out of the way until you click it. It then opens into the same up and down arrows, a counter showing which of your messages you are currently level with, and a new button that jumps straight to the end of the conversation; it folds back into the dot a few seconds after you stop using it. Two shortcuts were added for the same jumps — Alt with the up or down arrow — and they keep working while you are typing in the message box, since that is where the cursor sits for most of a conversation. Both appear under Settings as "Previous Chat Message" and "Next Chat Message" and can be changed there.

### Fixed
- **Dictation started in every open chat at once** — with more than one chat open, the voice input shortcut switched the microphone on in all of them instead of the one you were working in, so turning it back off meant pressing the shortcut once per chat. Chats stay loaded in the background once opened, so that switching between them is instant, and the shortcut was reaching every one of them equally. It now applies only to the chat you are actually in, whether it comes from the keyboard or from the command palette.

## [0.17.26] - 2026-08-18

### Fixed
- **PPM could go silently dead right after an upgrade** — once the upgrade finished, neither the local address nor the share link answered any more; the page simply spun forever instead of failing. `ppm status` insisted everything was running, and `ppm restart` changed nothing, so the only way back was `ppm stop --kill` followed by `ppm start`. Before starting the server, PPM checks that the port is free by briefly listening on it itself. That check is a real listening socket, so the browser tabs, extensions and chat windows all reconnecting after the upgrade could connect to it — and a socket with a connection open never finishes closing, so the check never returned an answer and the server was never started at all. Everything around it stayed healthy, which is why nothing reported a problem: the supervisor was alive, the share tunnel was alive, and the port was open and accepting connections — just never replying. The check now refuses connections and gives up after two seconds, and three further gaps that let this go unnoticed are closed: the health check now starts a server that was never started rather than only watching one that already exists, `ppm restart` now starts a server when there is none to restart, and `ppm status` now asks the server itself instead of trusting its own notes.
- **Upgrading dropped the share link and started over** — every upgrade was supposed to hand the running tunnel to the new version so the public address stays the same, and it did, but on macOS the replacement was killed a second later and a cold one started in its place, with a new address. The upgrade works by starting the new version and stepping aside, and macOS was treating the replacement as part of the outgoing version and shutting it down along with it. The replacement now runs in its own right, so the handover survives.

## [0.17.25] - 2026-08-17

### Fixed
- **The database sidebar forgot which connections and tables you had opened** — expanding a connection and a few of its tables lasted only until the page was reloaded, and even switching to another sidebar panel and back was enough to collapse the whole tree, leaving you to click your way down to the same table again and again. The open state was held only in the browser's memory for as long as that panel stayed on screen, and nothing ever wrote it down. It is now kept alongside your other interface preferences, which live on the PPM server rather than in the browser alone, so it also survives opening PPM at a different address or from another device. Restoring the tree fetches what it needs again: the table list for each connection that was open, and the columns of each table that was expanded. Connections you delete are removed from the record, so it cannot fill up with entries for things that no longer exist.

## [0.17.24] - 2026-08-17

### Fixed
- **Accounts kept expiring and had to be signed in again** — an account could stop working overnight and show as expired, with no way back other than signing in again. PPM is meant to renew each account an hour before its access runs out, but an internal check disagreed with that: it refused any renewal while more than a minute of access remained, so the early renewal never actually happened and accounts were only ever renewed *after* they had already stopped working. That left a window of a few minutes in which PPM had to reach Anthropic successfully. Access runs out eight hours after the previous renewal, so that window drifts and regularly lands in the middle of the night — precisely when the machine is likely to be asleep or the network briefly unavailable. Anthropic's permission to renew lapses shortly after access itself does, so a single missed window lost the account permanently. Renewal now begins a full hour early as intended, which gives around twelve attempts before anything is at risk, and a renewal that fails because of a network error or a temporary server error is retried immediately instead of waiting for the next attempt. A renewal rejected outright is still reported rather than retried.
- **Sharing produced a link that answered every request with "not found"** — if you also use cloudflared yourself, turning on sharing gave a link that connected but served nothing, and PPM would discard it and generate a replacement over and over without ever settling. cloudflared automatically reads its own configuration file at `~/.cloudflared/config.yml`, including for the temporary tunnels PPM creates. Anyone running their own named tunnel has routing rules in that file, and those rules were being applied to PPM's tunnel too — among them the customary catch-all that answers everything with "not found" before the request can reach PPM. PPM now points cloudflared at its own empty configuration file, so your setup no longer leaks into it. Cleaning up leftover tunnel processes was also looking for the old command line and quietly missing them, which could leave orphaned tunnels running; it now matches them correctly.

## [0.17.23] - 2026-08-15

### Fixed
- **Skills installed as Claude Code plugins never showed up** — PPM looked for skills, commands and agents only in `~/.claude/skills`, `~/.claude/commands` and `~/.claude/agents`. Anything delivered as a Claude Code plugin lives elsewhere, under `~/.claude/plugins`, so none of it was listed: typing `/` showed a menu with the plugin's skills missing entirely. This stayed hidden while most toolkits wrote their files straight into `~/.claude`, but one that ships as a plugin would leave the menu nearly empty. PPM now reads the plugin install registry and picks up the skills, commands and agents each installed plugin provides. Plugins you have turned off in your Claude Code settings are left out; a plugin your settings never mention still shows, since being installed is what decides that it exists. Skills you wrote yourself in `~/.claude/skills` continue to take precedence over a plugin's skill of the same name.

## [0.17.22] - 2026-08-14

### Fixed
- **Deleting or editing a row failed silently** — removing a row that other rows referenced appeared to do nothing at all: no error, no message, the row simply stayed. The request was being rejected by the database and the reason travelled all the way back to the browser, but no part of the viewer ever displayed it. Failures from deleting, bulk-deleting, editing a cell and inserting a row now surface as a message showing what the database actually said, such as a foreign key violation or a connection being in read-only mode.
- **SQLite ignored foreign keys, so the viewer could orphan rows** — SQLite only enforces foreign keys when each connection asks it to, and PPM never did. A delete that other tools correctly refuse would go through here, quietly leaving behind rows pointing at something that no longer existed. Foreign keys are now enforced on every SQLite connection PPM opens. Existing data is untouched — only new writes are checked — but a delete that was silently accepted before will now be refused with a clear reason. Scripts that relied on the old behaviour can opt out per script with `PRAGMA foreign_keys = OFF;`.

### Added
- **Query audit log** — every statement you run is now recorded: what was run, when, against which connection, how long it took, how many rows it touched, and a sample of the result (first and last few rows). This covers SQL you type in the editor, edits made through the data grid, column filters, and the `ppm db` command line. Failed and refused attempts are recorded too, so a rejected write leaves a trace instead of disappearing. The log lives in its own file, separate from your settings and chat history, and is never allowed to interfere with a query — if recording fails, the query still runs and PPM tells you the log is broken rather than staying quiet about it.
- **Audit log limits under Settings → Query Audit Log** — the log is pruned automatically by age and by size, whichever comes first, defaulting to 30 days or 500 MB. Both are adjustable, the current size and entry count are shown, and the whole log can be cleared in one action.

## [0.17.21] - 2026-08-07

### Fixed
- **Slow first load when many chat tabs are open** — reloading the page took tens of seconds to show the chat you were looking at, on both desktop and mobile. Every tab saved in the workspace was being loaded at once, not just the visible one, so a workspace with 18 chat tabs fired **515 requests and 36.7 MB** on a single reload and the tab you actually wanted queued behind tabs you could not see. Tabs now load when you first open them and stay loaded afterwards, so switching back to a tab you have already visited is still instant. Measured on that same workspace: no failed requests (was 169), and the slowest request dropped from 16.3s to 0.55s.
- **Version info was requested once per chat message** — every message in a conversation made its own request to check whether it had edited versions, and 96% of those came back as errors (169 requests, 165 errors, on one reload). The `‹ 1/9 ›` version switcher now receives everything it needs together with the message history, in a single request.
- **Chat images were re-downloaded every time a tab opened** — uploaded images had no caching headers, so a single 1.4 MB screenshot was fetched again on every mount: 2.8 MB of a 3.1 MB tab-open. Uploads are now cached permanently by the browser (they are write-once), so an image downloads once and never again.
- **Opening a chat tab fired several duplicate requests** — different parts of the UI asked for the same project data at the same moment (the model list was requested four times, the session list four times). Requests that are already in flight are now shared, so each is made once. This shares only in-flight requests, so nothing is ever served stale.
- **Skill suggestions were slow the first time you typed `/` in a new tab** — the command list (23 KB, identical for every tab) was re-fetched on each tab open, and the suggestion popup stays hidden until it arrives. It is now fetched once per project.
- **Chat images could disappear from old conversations** — uploads were written to the operating system's temporary folder, which the OS is free to clear on cleanup or reboot, breaking images in past chats. They now live under `~/.ppm/uploads`; images already uploaded to the old location still load.
- **Development journals were being published to npm** — an ignore rule targeted `docs/journal/` but the folder is `docs/journals/`, so 17 internal notes shipped in the package.

### Added
- **Recently used chat tabs are warmed in the background on desktop** — once the page settles, up to three recently used chat tabs load quietly so switching to them feels instant. They load one at a time and stop for anything you click, and this is skipped entirely on mobile so it never spends cellular data on tabs you may not open.

### Internal
- File watching and app-wide events (editor live-reload, file-tree refresh, cross-device unread sync) moved onto a dedicated `/ws/global` connection. They previously rode on the chat WebSocket, which only existed while a chat tab happened to be mounted — with tabs now loading lazily, that would have silently disabled them.

## [0.17.20] - 2026-08-05

### Fixed
- **Table header smearing after a sort** — sorting a table left the column headers looking doubled and blurry, as if the grid were lagging. The grid draws its header on a canvas but was filling it with a see-through surface colour, so each repaint painted the new header on top of the old one instead of replacing it. Surface colours are now resolved against the page background before they reach the grid — this affects the Aurora themes, where the panel colour is translucent.
- **Columns resizing themselves on every sort or page change** — column widths were estimated from whichever rows happened to be loaded, so changing sort or turning the page reshuffled the whole layout. Widths are now measured once per table and stay put; resizing a column by hand still overrides them, and opening a different table re-measures.

## [0.17.19] - 2026-08-05

### Fixed
- **Thinking blocks missing from chat** — reasoning stopped appearing in the transcript because the CLI now streams thinking frames with an empty body (token estimates only), leaving nothing to render. PPM now asks for summarized reasoning so the content comes through again. Thinking is also carried through the SDK's own config instead of the deprecated token budget, and a session's thinking state keeps its three values (inherit / on / off) — previously a session that had never opted out was reported as "off" and saved back as an explicit disable.
- **Database preview panel showing stale data** — opening the JSON/cell viewer on a record and then reloading the table left the panel displaying the record's old value. The viewer now reads from the current rows, so a reload refreshes it in place; it tracks the record by primary key, so reloads that reorder rows still follow the same row, and closes itself if that row is gone.

## [0.17.18] - 2026-08-01

### Fixed
- **Cloud & Share unreachable on mobile** — the button to sign in to PPM Cloud, link the device, and start sharing lived only in the desktop sidebar rail, which is hidden on phones — so there was no way to link a device from mobile. A **Cloud & Share** entry now sits in the mobile drawer footer (next to Report Bug) and opens the same panel as a bottom sheet.

## [0.17.17] - 2026-08-01

### Added
- **Teams group chat, reimagined as a real conversation (beta)** — the Teams group chat now behaves like a natural group chat instead of a task swarm. You message the group and the right agents reply on their own (no more waiting for @mentions), continuing the thread with whoever you were just talking to. A lightweight router picks 1–N responders based on the recent conversation, runs independent replies in parallel, and lets the leader wrap up with a summary after delegating; the group can also stay quiet when there's nothing to add. Each of your messages always gets at least one reply. Agents now **remember the conversation** across messages (their sessions are kept alive), and teammates see each other's **full replies**, not clipped snippets.
- **Member management for a group** — add, edit (name / persona / model), remove members, and reassign the leader after a group is created.
- **Per-team reply cap** — set how many AI turns a single message can trigger (1–50), configurable per group.
- **Beta badge on the Teams tab** — the Teams entry now shows a small "beta" marker in both the desktop rail and the mobile drawer.
- **Rich transcript viewer** — "view full transcript" now renders like the live chat (assistant text, collapsible thinking, tool calls with inputs/outputs, and the session's input config) instead of raw JSONL, and works on a member's live (unarchived) session. The entry point is a subtle top-right icon (hover on desktop, long-press menu on mobile).

### Fixed
- **Group chat reliability** — your first message on a brand-new group now shows immediately (no tab reopen), messages no longer go missing across consecutive replies, a member's per-message model is respected (was always using the provider default), timestamps render correctly, and group turns no longer request the 1M-context beta that some subscriptions reject.
- **Mobile group chat** — the members panel opens as a dismissable bottom sheet (tap backdrop / swipe down) instead of an overlay you couldn't close.
- **In-app self-upgrade** — a server restart mid-upgrade is no longer surfaced as an error (e.g. a transient 502 through a tunnel); the app waits for the new version and reloads automatically.

## [0.17.16] - 2026-07-28

### Added
- **Unified model + thinking picker on the chat input** — the model chip is now a single picker that also sets the reasoning **effort** (Low / Medium / High / Extra / Max) and toggles **Thinking** on/off, both per session and remembered across turns (and restored on reconnect). New models **Claude Opus 5** and **Claude Sonnet 5** are selectable. The popup is two columns — models on the left, effort + thinking on the right — and becomes a bottom sheet on mobile. Effort/thinking still fall back to the global AI Settings when a session hasn't overridden them.

### Fixed
- **Attachment-only chat messages now render** — user messages containing only attachments (no text) were previously blank; they now display, and links inside messages are clickable.
- **Disabled or rotated OAuth tokens stay usable** — accounts whose OAuth token had been disabled or rotated were dropped, forcing avoidable re-authentication; they are now kept alive.

## [0.17.15] - 2026-07-27

### Fixed
- **Windows upgrade broken by illegal filename in the npm package** — upgrading on Windows failed with `error: ENOENT extracting tarball` because a stray absolute host path (`C:/Users/.../AppData/Local/Temp/ppmbuild/index.js`) had leaked into the published package. A drive-letter colon is an illegal Windows filename, so extraction aborted before any file was written, silently blocking the in-app upgrade (Linux/macOS were unaffected — a colon is a legal filename there). The stray path is removed and `.npmignore` now excludes `Users/`, `AppData/`, and `ppmbuild/` so build-tool path leaks can't reach the tarball again. Windows installs on 0.17.13–0.17.14 can upgrade to this version normally.

## [0.17.14] - 2026-07-27

### Fixed
- **Mobile tab switcher "Recent" order** — with multiple split panels, the mobile tab-switcher's "Recent" sort concatenated each panel's history, so the tab you were actually on could sit below older tabs from an earlier panel. It now ranks by a true global most-recently-active order across all panels (and persists across reload): the current tab is always on top, and selecting a tab moves it to the top.

## [0.17.13] - 2026-07-27

### Added
- **Teams group chat (beta)** — a new "Teams" sidebar section lets you assemble a group of AI agents (a leader plus members, each with its own persona and model) and hand them a task. They split the work, discuss in a shared channel using @mentions, and converge to a final answer — rendered as a live team chat: each speaker has their own color across avatar, name, left accent bar, and highlighted @mentions; the message you send shows as "You"; the leader's closing message is boxed as the final. Includes a member roster with live typing/status, per-message summaries you can expand to the full archived transcript, and Stop/Resume (Resume re-spawns fresh agent sessions and continues from the durable message history). Marked **beta**.
- **Customizable sidebar tabs** — sidebar/drawer tab order is now user-arranged via drag-and-drop and syncs across devices (desktop rail: mouse drag; mobile drawer: long-press drag). One shared order drives both platforms.
- **Mobile drawer tab overflow** — the mobile bottom tab bar now uses fixed-width slots with a responsive visible count and a "More" sheet for the rest, so it never overflows regardless of how many tabs (built-in + Jira + extensions) exist. Selecting an overflow tab surfaces it in the last slot without shifting the row.
- **Extension views on mobile** — extension-contributed sidebar views now appear in the mobile drawer (previously desktop-only).

## [0.17.12] - 2026-07-25

### Fixed
- **AI chat works on binary installs** — chat failed on GitHub-release binaries with "Native CLI binary for … not found". The Claude Agent SDK looks for its own bundled CLI (not a system `claude`), which a compiled binary doesn't carry. PPM now resolves a CLI: an explicit `PPM_CLAUDE_CLI` override, then a system `claude` (PATH or common install locations), then a version-matched `claude` now bundled in each release archive. Source (bun/npm) installs are unaffected.

## [0.17.11] - 2026-07-24

### Fixed
- **Binary installs can start again** — `ppm start` from a GitHub-release binary exited immediately with `error: unknown command '__supervise__'`. The compiled binary re-invokes itself to launch its supervisor and server daemons, but the entry point routed those internal commands to the CLI parser instead of the daemons. They're now dispatched correctly. (Source installs via bun/npm were unaffected.)

## [0.17.10] - 2026-07-24

### Added
- **Binary installs now self-upgrade in-app** — PPM installed from a GitHub release binary (not just bun/npm) can upgrade from the UI Upgrade button and `ppm upgrade`, on Linux, macOS, and Windows. It downloads the matching release archive, verifies its SHA-256 against a published `SHA256SUMS` manifest before touching anything, then atomically swaps the binary and its `web/` assets and restarts. A mismatched or missing checksum aborts the upgrade and leaves the running install untouched. Windows renames the locked `.exe` aside and cleans up the leftover on the next start.

### Changed
- **Release now publishes `SHA256SUMS`** — `scripts/release.sh` generates a checksum manifest covering every archive and uploads it to the GitHub release, required by the binary self-upgrade integrity check. Note: upgrading *from* a pre-checksum binary release requires a one-time manual reinstall.

## [0.17.9] - 2026-07-24

### Added
- **Cloudflare Tunnels moved to a sidebar tab** — the Tunnels panel now lives as a sidebar tool tab (desktop rail + mobile drawer) instead of the bottom dock, redesigned for the narrow column with an initial-load spinner and a manual refresh button that bypasses the 2s server cache. Saved 0.17.8 layouts migrate automatically.
- **Richer mobile tab switcher** — chat rows now show the session tag color as a left accent bar, typing dots while the session is streaming, and an unread dot when a background chat has activity. Added a Default/Recent sort toggle (persisted) and a Rename action for chat tabs.

### Fixed
- **Chat history no longer opens duplicate tabs** — clicking a session in the sidebar (or history bar) now focuses the already-open tab for that session instead of spawning a second copy, including sessions that began as "New Chat".
- **Chat search prioritizes titles** — sidebar search now surfaces title matches first (they're no longer starved out by a flood of message-content matches) and ranks them above content matches.
- **Mobile bottom sheet scrolling** — scrolling back up from the bottom of a sheet's list no longer dismisses it; the swipe-to-dismiss gesture only engages when the list is already at the top.
- **Mobile bottom sheet stays above the keyboard** — sheets now track the visual viewport so they ride above the on-screen keyboard instead of hiding behind it.
- **Mobile current-tab button** — the switcher button shows the active grid tab even when the dock is focused, instead of falling back to "New Tab".
- **Terminal keyboard on tap (mobile)** — tapping the terminal reliably opens the on-screen keyboard (focus now fires on a real touch gesture that xterm doesn't swallow).

## [0.17.8] - 2026-07-23

### Added
- **Cloudflare Tunnels panel** — a new dock panel (Ctrl/Cmd+K → "Cloudflare Tunnels") lists every `cloudflared` tunnel running on the machine: PPM-started tunnels, the app share tunnel, and external ones started elsewhere — each with live status and its public `trycloudflare.com` URL (recovered best-effort via cloudflared's metrics endpoint, shown as "unknown" when unavailable). Forward any localhost port to a public URL, and stop tunnels from the panel — external ones ask for confirmation, and the app/supervisor share tunnel is shown locked and can't be stopped from here. Replaces the old per-port "Port Forwarding" tab.

### Fixed
- **Tunnels panel no longer flickers to empty** — a transient Windows process-enumeration timeout previously blanked the whole list; it now serves the last known tunnels on such a hiccup and caches each tunnel's recovered URL per process, removing the repeated system calls that triggered the stall.

## [0.17.7] - 2026-07-23

### Fixed
- **First project switch no longer crashes** — switching to a project for the first time could blank the screen with a React "maximum update depth" error, caused by an unstable store snapshot in the panel layout while the project's workspace was still loading. The layout now returns a stable value during that window, and only the active project's layout recovers a genuinely empty grid.
- **Smoother terminal typing on iOS** — the terminal skips the WebGL renderer on touch devices (it throttled a small canvas and caused per-keystroke lag) and tapping the terminal now reliably opens the on-screen keyboard.
- **Database filter clearing** — clearing column filters resets the grid back to the base table view, and the reload button re-runs whatever view is showing (custom query, filtered, or base table).

### Added
- **Close button on mobile dock tabs** — dock tabs can be closed directly from the mobile dock header.

## [0.17.6] - 2026-07-23

### Fixed
- **Tunnel no longer leaks orphaned cloudflared processes on regeneration** — `restartTunnel()` nulls the mutable global `tunnelChild` before spawning a fresh loop, but a concurrent `spawnTunnel` loop still awaited `tunnelChild.exited` on that global. When it was nulled mid-await the loop threw `TypeError: null is not an object (evaluating 'tunnelChild.exited')` and died **without reaping the cloudflared child it spawned** — leaving an orphaned process (PID 1) that retried forever. Over weeks dozens accumulated (observed 62 such crashes in one deployment). `spawnTunnel` now owns its child via a local reference for the whole loop and only touches the global while it still points at that child, so a regeneration can never crash the previous loop or orphan its process.
- **Tunnel regeneration no longer trips Cloudflare's per-IP rate limit** — the resume-from-sleep detector regenerated the quick tunnel on *every* wall-clock gap >90s. A laptop that sleeps/wakes frequently rotated the tunnel hundreds of times/day (observed ~325 in 3 weeks), each spawning a new `cloudflared` → trycloudflare rate-limited the source IP and **no new tunnel could register** (`control stream encountered a failure while serving`, retrying forever). Regeneration is now throttled to at most once per 5 minutes; the existing tunnel probe still heals a genuinely-zombied URL, and cloudflared self-heals transient QUIC drops on its own.

## [0.17.5] - 2026-07-16

### Fixed
- **Tunnel no longer resets repeatedly / leaks cloudflared processes** — the supervisor's `spawnTunnel` loop could run multiple times concurrently (a restart or zombie-regeneration started a new loop while the old one respawned itself after its child was killed), spawning duplicate `cloudflared` processes that were never reaped. Over time dozens of orphans accumulated, saturating the network and false-triggering zombie regeneration, which rotated the public trycloudflare URL. A monotonic generation token now guarantees only the newest tunnel loop survives, and a startup sweep reaps orphaned `cloudflared` processes (POSIX).

## [0.17.4] - 2026-07-15

### Added
- **Agents in the slash picker** — typing `/` now lists your subagents (with a Bot icon) next to skills and commands, reversing the earlier decision to hide them. Selecting an agent adds a removable chip to the composer instead of raw text; when you send, the message is composed as "Use the *agent* agent to …" so the model delegates through the Task tool, and your message bubble shows the agent back as a chip.

### Fixed
- **Slash picker no longer overflows horizontally** — long agent descriptions and command names are now clamped/wrapped so the dropdown stays within the composer width.

## [0.17.3] - 2026-07-15

### Changed
- **Sidebar rail tabs now toggle collapse** — clicking the active section's rail icon collapses the sidebar, and clicking any icon while collapsed re-opens it, so the rail behaves as a proper toggle.

### Fixed
- **Chat History unread badge is now per-project** — the rail badge counts unread sessions for the currently open project only, instead of across all projects (the bottom notification bell keeps the global count).

## [0.17.2] - 2026-07-14

### Changed
- **License changed from MIT to Elastic License 2.0** — PPM is now source-available under ELv2. You may use, copy, modify, and self-host it, but may not offer it to third parties as a hosted or managed service. Versions published earlier under MIT keep their original terms.

### Fixed
- **Zombie-port reaper handles Git bash path indirection** — the Windows supervisor now resolves indirect bash paths when reaping stale ports.

## [0.17.1] - 2026-07-14

### Added
- **AI Resources sidebar panel** — a new ✨ section (rail + mobile drawer) to browse and manage your skills, agents, and commands in one place, across Project, User, and bundled scopes. Each row shows its scope and flags override/shadow relationships (which same-named resource wins and which is inactive), so the multi-root precedence is finally visible. Search, type filters (Skills / Agents / Commands / MCP), and a context menu (Open, Duplicate, Delete — long-press on mobile) round it out.
- **AI resource editor** — opening a resource launches an editor tab with raw markdown editing, Save/Revert, and Ctrl/⌘+S. Bundled resources are read-only with a "duplicate to edit" path; a banner warns when the resource is shadowed by a higher-priority one. Create new skills/agents/commands from templates into a chosen scope, or duplicate an existing one under a new name.
- **Agent discovery** — subagents under `agents/` (`.claude`, `.ppm`, …) are now discovered and parsed (model + tools). They surface in the AI Resources panel but are intentionally kept out of the slash-command picker (agents are not slash-invokable).
- **Session history sidebar with full-text chat search** — a new Chat History panel lists prior sessions and searches across transcripts, backed by a dedicated search index.

### Changed
- **MCP servers moved from Settings into the AI Resources panel** — manage (add / edit / delete / import from Claude Code) MCP servers from the same place as your other AI resources instead of the Settings tab. The MCP server dialog is unchanged.
- **Shared sidebar panel header** — explorer, git, database, and jira panels now use a common header component for consistency.

## [0.16.10] - 2026-07-14

### Changed
- **The status-bar version chip now always opens the release-notes popover** — previously it only reacted when an update was available. Clicking it with no update pending shows your recent releases (via a new "recent changelog" fetch); when an update is available it behaves as before (upgrade action + "Later").

### Fixed
- **Newest release notes no longer go missing right after a release** — the CHANGELOG fetch is now cache-busted with a timestamp query, so GitHub's raw CDN can't serve a stale copy that lags the npm version signal.

## [0.16.9] - 2026-07-14

### Changed
- **Chat transcript is no longer virtualized** — replaced the TanStack virtualizer and its hand-rolled scroll physics (size estimates, banked scroll corrections, pin/interact guards) with plain DOM rendering plus `use-stick-to-bottom`. Content growing below the viewport now physically cannot move your scroll position (native browser behavior), which root-causes both long-standing scroll bugs. Measured on a 200-message session: p95 frame time 31ms → 19ms, 6× fewer layout passes, scroll CPU unchanged, at the cost of ~50MB extra heap.

### Fixed
- **Scrolling up to read during streaming no longer keeps yanking you back down** — follow-to-bottom now releases on any upward scroll and only re-engages when you return to the bottom yourself.
- **Returning to a chat tab mid-stream no longer jumps to the bottom** — hidden tabs are 0-height (display:none), which made the stick-to-bottom lock silently re-engage while you were away; the follow intent is now captured only while the panel is visible and re-asserted on reshow, so the spot you were reading is kept.

### Added
- **Session debug popup with weight metrics** — the bug icon in the chat toolbar now opens a dialog (bottom sheet on mobile) instead of copying immediately, with a Copy button. Besides session IDs and the JSONL path it now reports how heavy the session is: JSONL size + record count, rendered message count, transcript DOM nodes, transcript height, and JS heap.

## [0.16.8] - 2026-07-14

### Fixed
- **"Buy me a coffee" dialog now points to a working payment destination** — the Wise link used a placeholder Wisetag and the VietQR image was a placeholder. The dialog now links to the real Wise payment link and shows the actual Techcombank VietQR with the account holder name (LE HONG HIEN) below it so supporters can confirm the recipient.

## [0.16.7] - 2026-07-14

### Fixed
- **Git graph no longer hijacks another project's panel across browser tabs** — opening the git graph for a second project in a new tab disposed and took over the first project's panel. The extension host now keeps one panel per project (keyed by project path), `webview:create` carries the project path/name, and clients only rebind tabs on a project match (ignoring broadcast creates they didn't request).

### Changed
- **Default cloud domain moved to the `cloud.ppm.sh` subdomain** (root `ppm.sh` reserved for marketing).

## [0.16.6] - 2026-07-13

### Fixed
- **Reloading after an upgrade no longer locks you out** — the "Reload" button fired an immediate page reload while the supervisor was still restarting the server, so the browser landed on a dead server and its native error page (no JS left to auto-recover), leaving you stuck until a manual reload once the server finished booting. The button now polls `/api/health` until the upgraded server responds (60s cap) and shows a "Waiting for server…" spinner before reloading.

### Changed
- **Default cloud domain updated to `ppm.sh`.**

## [0.16.5] - 2026-07-13

### Added
- **Redesigned login screen** — accent glow backdrop, password visibility toggle, live tunnel status chip (via a new read-only `tunnel_active` field on `/api/info`), and footer links: GitHub repo, bug report, and a "Buy me a coffee" support dialog (VietQR bank transfer + Wise international link; bottom sheet on mobile).

### Fixed
- **Scrolling up through a long conversation no longer flashes/jerks** — rows measured above the viewport made the virtualizer compensate `scrollTop` one frame before their new offsets committed, so content visibly shoved down and snapped back on every row entry. The compensation is now banked and applied in the same pre-paint frame as the new offsets (atomic, invisible). Also removed the repeatable reflow sources that triggered it constantly: message images are cached (blob + rendered size) across virtualization remounts instead of refetching and regrowing every time, code blocks highlight synchronously from a warm Shiki cache so they render at final height on first paint, and the Edit-diff chunk preloads at startup instead of on the first Edit card.

## [0.16.4] - 2026-07-13

### Fixed
- **Streaming no longer stops following the bottom after a wheel/touch at the end of the transcript** — a gesture made while already scrolled to the bottom produces no scroll event, so the "interacting" guard never cleared and the pin-to-bottom snap stayed suppressed (new streamed content grew below the fold). The guard now self-clears once the gesture goes quiet.
- **Sending a message while a question/approval was pending no longer hangs the turn** — the pending AskUserQuestion/approval is now auto-resolved as skipped first, unblocking the tool generator so the follow-up message flows through and persists instead of being lost.
- **Switching to a project whose workspace lived only in the DB no longer restores an empty tab list** — project switch read localStorage only; it now fetches and merges the server workspace before switching when no local copy exists (projects opened on another device/tunnel, or after a cache wipe).

## [0.16.3] - 2026-07-12

### Added
- **Upgrade button in the status bar** shows the latest version ("New version · vX.Y.Z") and opens a popover that loads the actual release notes (CHANGELOG entries between the installed and latest version). Also mirrored in the mobile drawer footer.

### Fixed
- **Upgrade prompt no longer shows a reversed/downgrade** — the button only appears when the reported version is strictly newer than the installed one.
- **Release notes wrap long tokens** and no longer produce a horizontal scrollbar.
- **All floating dropdowns/popovers are now fully opaque** on glass themes (Aurora) — the translucent popover surface is composited over a solid base instead of reading as see-through (project switcher, model/provider/mode selectors, session picker, team activity, DB column menu, path suggestions, and shadcn menus).

## [0.16.2] - 2026-07-12

### Fixed
- **AskUserQuestion rendered as two cards per question** — the interactive `approval_request` card and the SDK's real `tool_use`/`tool_result` both rendered. The SDK pair is now suppressed on the client; the approval card (which carries the selected answers) is the single representation.
- **Answering a question on one device didn't dismiss it on others** — the server now broadcasts `approval_resolved` on every approval response; all connected clients clear the live prompt and converge to the answered card (previously only the answering client cleared, and late answers were silent no-ops).
- **Reloading a session mid-turn duplicated the active turn** — REST history (JSONL persists the turn incrementally) and the `turn_events` replay both delivered the unfinished turn. The replay is now authoritative: it strips the history copy of the active turn, and the initial history merge trims it when a replay already owns it.
- **Duplicate events from overlapping reconnect replays** (same session in two tabs / reconnect churn) — a new `turn_events` replay cancels the previous replay's rAF chunking, and id-bearing events (`approval_request` by requestId, `tool_use`/`tool_result` by toolUseId) upsert in place instead of appending duplicates.

### Changed
- **Mobile drawer footer** now hosts the upgrade/version button (same popover as desktop status bar, left-aligned) instead of a static version label.

## [0.16.1] - 2026-07-11

### Changed
- **Edit/MultiEdit diff preview** now shows a Monaco-style inline diff: unchanged context lines render neutral, changed lines are interleaved (removed above added), and only the exact changed words/characters are highlighted on top of syntax colors — instead of tinting the whole old and new blocks. Uses jsdiff line/word diffing merged with highlight.js output.

## [0.16.0] - 2026-07-11

### Added
- **VSCode-style theme engine** — themes are data objects applied as CSS variables at runtime, so switching is instant with no reload. Ships 6 built-ins (Aurora / Slate / Precision × dark/light) selectable via a status-bar palette picker and a 2-column theme grid in Settings; `system` mode follows the OS. Aurora is a glass/gradient default.
- **Surface adapters** — Monaco, xterm, and the Glide data grid recolor from the active theme; chat code blocks now use **Shiki** (streaming-safe, theme-aware) in place of highlight.js.
- **Import VSCode themes** — paste JSON, a raw URL, or a Marketplace `.vsix` and it converts to a PPM theme that lights up chrome + editor + terminal + code blocks. Server-side import is hardened against SSRF, zip-slip, zip-bombs, and CSS-injection; imported themes are managed (apply/rename/delete) in Settings.
- **Status-bar git** — branch · ahead/behind · synced indicators for the active project.

### Changed
- **Full desktop restyle** to the new design language: gradient app backdrop, glass sidebar/rail, 41px chrome rhythm (tab bar aligns with the sidebar header), top-accent active tabs with dividers, redesigned chat composer (chip row + inline input), token-driven Explorer tree, and a 26px mono status bar scoped to the working area.
- **Theme persistence** moved to a `{style, mode}` model; legacy `light|dark|system` values migrate automatically on load.
- **Upgrade prompt** moved from the top banner into a status-bar button with an update popover (Update now / Release notes / Later).

## [0.15.1] - 2026-07-10

### Changed
- **`Mod+'` now toggles the terminal panel** (opens/closes the dock, auto-opening a terminal when empty) instead of creating a terminal tab. "Open Terminal Tab" keeps no default shortcut and remains available via the command palette.

### Fixed
- **Dock resize lost its grip on the first drag** — `onResize` fed the live dock height into the Panel's mount-only `defaultSize`, so react-resizable-panels re-baselined the panel mid-drag (2nd drag worked). `defaultSize` is now frozen per layout key and refreshes only on maximize/restore/position change.
- **Toggling the terminal panel jumped scrolled chat tabs to the top** — the toggle switched the whole layout between a bare grid and a wrapped group, remounting the grid and reparenting its tabs via TabPool. The Group is now always rendered with the grid Panel at a fixed child slot; only the dock Panel + handle are added/removed, so the grid never remounts.
- **Mobile tab-switcher sheet couldn't scroll** — the tab list is a flex child; without `min-h-0` it wouldn't shrink below its content, so `overflow-y-auto` never engaged. Added `min-h-0` (+ `overscroll-contain`).

## [0.15.0] - 2026-07-10

### Added
- **Mobile bottom nav v2** — the horizontal scrolling tab strip is replaced by a single **current-tab button** that opens a searchable **tab-switcher bottom sheet** grouped by split panel (per-row activate/close, long-press for the full tab action menu). The `+` opens the command palette; a dedicated **Terminal button** (green dot when sessions are running) toggles the dock sheet with expand/collapse (60%↔92%).
- **Generalized panel dock** — the former "terminal dock" is now a position-configurable panel that can sit **left / bottom / right** (VS Code style) via a header dropdown (persisted per user). New header: pill strip (icon per tab type, `+N` overflow on vertical layouts), position dropdown, maximize/restore, hide, and per-pill close. The dock **never shows an empty state**: opening an empty dock auto-opens a terminal, and closing the last terminal auto-hides the dock.
- **Desktop status bar** — a 22px bottom bar (previously defined but never mounted) now hosts the **only** panel toggle (`PanelBottom` + open-tab count, primary tint when open), plus CPU/MEM (moved from the sidebar) and the app version.

### Changed
- Sidebar drops the version line under the wordmark and the CPU/MEM resource strip; the nav rail and tab bar drop their terminal-dock toggles — the status bar owns the sole toggle.

### Fixed
- **Re-dock into an empty dock got stuck** — closing the last terminal *from the dock* deleted the reserved `__dock__` panel (the empty-panel auto-close was missing a `!== DOCK_PANEL_ID` guard). A later grid-terminal close then re-docked into a missing panel: the terminal stayed stuck in the editor while an empty dock opened. The dock panel is now never deleted.
- **Dock position change could remount/kill the terminal** — desktop dock maximize/position changes now re-apply size via a keyed group remount (react-resizable-panels `defaultSize` is mount-only); the live xterm lives in the tab pool and is reparented, so the PTY survives.

## [0.14.26] - 2026-07-08

### Fixed
- **Janky mobile scroll + dead nav buttons in chat** — the app-owned stick-to-bottom snapped `scrollTop = scrollHeight` from a ResizeObserver on every content-height change, including while the user was mid-swipe (the virtualizer re-measures rows as they scroll in), so touch scrolling fought the finger — jerky, sluggish, and the ▲/▼ jump buttons got yanked back. The snap now runs only when the user is not interacting (an `interacting` flag spanning touch/wheel until scrolling settles ~200ms), pin state is derived from observed scroll position + gesture direction instead of forced, and the container gets `overscroll-behavior: contain` + momentum scrolling.

## [0.14.25] - 2026-07-08

### Added
- **Terminal dock panel** — a collapsible bottom dock (toggle with `Ctrl+\``, VSCode parity) that holds terminal and system-monitor tabs separately from the editor grid. Closing a terminal from a grid panel now re-docks (parks) it instead of killing the session, and dock state + tabs persist across reloads and are kept alive by the tab pool. Stored layouts without a dock field migrate to sane defaults.
- **Editor language picker + New DB Query** — new/open files gain a language dropdown to override the Monaco language (JavaScript, TypeScript, SQL, JSON, XML, HTML, CSS, Python, Markdown, YAML, Shell). Choosing SQL activates the existing connection picker, autocomplete, inline `▷ Run`/`Ctrl+Enter`, and results panel — no `.sql` file required. A new **New DB Query** command in the palette opens a blank SQL scratchpad.

### Fixed
- **Terminal idle timeout counted while connected** — the idle timer ran even with a live WebSocket attached, risking premature session kills. The timer now upholds a strict invariant (armed iff `ws === null`): paused on connect, re-armed on disconnect, and never re-armed by activity while connected.
- **Supervisor tunnel/health check used the stale startup port** — after a zombie-port fallback moved the server, tunnel respawns and the server health check still targeted the original config port, split-braining the tunnel and killing a healthy server every cycle. Both now follow the server's live port (`_opts.port`).

## [0.14.24] - 2026-07-07

### Fixed
- **Tunnel URL rotated on every upgrade (Windows)** — tunnel adoption across upgrade worked, but daemonized chat-tool debris (agent-browser + its headless-chrome tree, msys coreutils from bash tools) inherited the server's listening-socket handle and escaped both `taskkill /T` and the tracked-descendant snapshot (their parent link broke before any snapshot ran). The port stayed in zombie LISTENING state owned by a dead PID, forcing a port fallback → tunnel restart → new random trycloudflare URL. The supervisor now: (1) hunts orphaned debris holding the zombie port — dead-parent processes matching a narrow whitelist, killed by exact PID, cloudflared always protected — before falling back to another port; (2) persists the tunnel's origin port (`tunnelPort` in status.json) and binds the server to the **adopted tunnel's port** instead of the configured one, restarting the tunnel only on a real origin mismatch; (3) adopts the tunnel before spawning the server so port selection sees adoption state.

## [0.14.23] - 2026-07-07

### Fixed
- **Chat tab crash: `scrollToEnd is not a function`** — the virtualized message list called `@tanstack/react-virtual` APIs that don't exist in any published release (`scrollToEnd()`, and the `anchorTo`/`followOnAppend`/`scrollEndThreshold` options — latest published is 3.14.5, not the assumed 3.16/3.17). `scrollToEnd()` threw on render and blanked the chat tab; the options were silently ignored. Scroll-to-bottom now uses the component's own pin-to-bottom invariant (`scrollTop = scrollHeight`), which already handled sticking, streaming follow, and jump-to-newest. Removed the dead options and the guarded `isAtEnd()` dead branch.

## [0.14.22] - 2026-07-07

### Fixed
- **Disabled accounts silently expired** — disabling an account stopped both its token auto-refresh and its usage-limit polling. With no refresh, the access token lapsed and the rotating OAuth refresh token eventually went stale server-side, so the account became a dead "temporary" account that could no longer be re-enabled. Disable now only removes an account from the chat rotation: background token refresh and usage polling keep running (neither consumes quota), so the account stays alive and re-enabling always works.

## [0.14.21] - 2026-07-07

### Fixed
- **Virtualized chat list scroll follow-ups (0.14.20 regressions)** — three fixes to the new virtualized message list:
  - *Thinking/processing indicator hidden during streaming* — the indicator + approval card now ride as a trailing virtual row whose key embeds the message count; virtual-core only fires `followOnAppend` when the last item's key changes, so the previous constant key suppressed scroll-to-end for every mid-turn append.
  - *Fresh load landed short of the bottom* — Suspense skeletons for the lazy markdown renderer resolved after mount and grew each message, pushing the transcript tail out of view. The markdown chunk is now prefetched at module load, and an app-owned stick-to-bottom (ResizeObserver snap to real `scrollHeight` while pinned) absorbs any late growth. The pin releases only on user intent (wheel up / touch drag / scrollbar drag), never on the virtualizer's own programmatic adjustments.
  - *Bottom-pin listeners never attached* — the scroll container mounts after the "Loading messages…" early return, so mount-time effects saw a null ref; a callback ref now re-attaches them when the list actually appears.

## [0.14.20] - 2026-07-07

### Fixed
- **Chat tab memory bloat on long sessions** — a busy session tab held ~17K DOM nodes and ~1GB of renderer memory. Windowing only capped the *initial* render; scrolling up or expanding compact history grew the list unbounded and every rendered bubble stayed mounted, so hundreds of markdown + syntax-highlighted code blocks kept their layout/paint trees alive (invisible to `performance.memory`, which read only ~183MB JS heap). The message list is now virtualized with `@tanstack/react-virtual` (`anchorTo: 'end'` + `followOnAppend`, upgraded to pull virtual-core 3.17), so only on-screen bubbles live in the DOM. This replaces the `use-stick-to-bottom` wrapper while preserving stick-to-bottom, streaming pin, history-prepend anchoring, and the ▲/▼ message navigation.

## [0.14.19] - 2026-07-01

### Fixed
- **Repeated "Token refreshed — retrying" on shared accounts** — Anthropic revokes the previous access token on every OAuth refresh, and each chat session freezes its token into a long-lived SDK subprocess. When one account was shared across concurrent sessions/instances, each session's 401-recovery refresh revoked the token the others held, bouncing the 401 back and looping token refreshes (observed twice in 8 minutes on a token with hours of life left). 401 recovery now adopts a token already refreshed in the DB by another session instead of forcing a redundant refresh, breaking the cascade.

## [0.14.18] - 2026-07-01

### Fixed
- **External-file breadcrumb browsing** — the editor breadcrumb dropdown now works for files opened outside the project root. Previously it queried the project-scoped file API with paths that live outside the project, so every request 404'd and the dropdown spun on "Loading…" forever. External files now browse the real filesystem via `/api/fs/browse` (handles POSIX and Windows paths).
- **Terminal survives suspend/sleep** — a slept/suspended WebSocket keeps reporting `OPEN` while actually dead, silently dropping input. The terminal now runs a PING/PONG heartbeat and forces a reconnect when the socket goes silent (zombie-socket detection), also re-checking on tab focus.

### Added
- **Mobile tab long-press menu** — the mobile tab menu gains **Select for Compare** / **Compare with Selected**, **Mark as unread** and **Set Tag** (for chat sessions), and **Close Others** / **Close to the Right**, matching the desktop tab bar.

## [0.14.17] - 2026-06-29

### Fixed
- **Supervisor self-heals after hibernate/resume** — on resume a previous server's orphaned child can hold the listening socket via an inherited handle Windows won't release ("zombie port"), making the server crash-loop on `EADDRINUSE` until it hit the restart cap and paused. The supervisor now resolves a bindable port before each spawn (reaping orphans, reclaiming a stale PPM holder, and falling back to a nearby free port) and re-points the tunnel at the new origin, so the backend stays up instead of pausing.

### Added
- **Resume-from-sleep detection** — the supervisor detects the wall-clock gap left by hibernate/sleep and resets the server/tunnel restart budgets, unpauses if needed, and regenerates the cloudflared quick tunnel (its QUIC link and `*.trycloudflare.com` DNS record die on resume → `ERR_NAME_NOT_RESOLVED`), self-healing to a working URL instead of staying dark.

## [0.14.16] - 2026-06-26

### Fixed
- **Terminal session persistence across browser backgrounding** — WS disconnect grace extended from 2min to 30min so PTY survives macOS tab discarding/Safari throttling; output buffer increased from 200KB to 1MB; idle timer now resets on PTY output (running processes keep session alive); xterm scrollback increased from 1K to 50K lines; reconnect clears terminal before buffer replay to prevent duplicates; resize observer skips hidden tabs to avoid PTY resize to 0×0

### Added
- **Editor manual reload** — toolbar refresh button re-fetches file content from disk when filesystem watch misses a change
- **Codex edit session reuse** — fork/edit reuses the source session's live app-server instead of cold-spawning a new one (~10s faster)

## [0.14.15] - 2026-06-26

### Fixed
- **Intermittent 401 auth errors on chat** — background OAuth auto-refresh timer could revoke the token between the pre-flight freshness check and subprocess launch, causing a race where the subprocess was given an already-revoked token. Token is now re-read from DB immediately before launch, closing the race window.

## [0.14.14] - 2026-06-25

### Added
- **Background command bar + viewable `.output`** — SDK background commands (Bash `run_in_background`) now surface in a bar pinned at the top of the chat showing each running command with a live indicator, a **View output** button (opens a panel that tails the command's `.output` file, polling while it runs), and a **Stop** button (asks the agent to call `KillShell`). The bar clears automatically when a command finishes (driven by the SDK `task_notification`/`task_updated` completion events) or is stopped. Clicking a command's `.output` pill in chat now opens the same panel instead of failing — `.output` is recognized as a viewable file and resolved to its absolute path served via `/api/fs/read`. Claude provider only.
- **Manual "mark as unread" on chat sessions** — chat sessions can be flagged unread from the session list.

### Fixed
- **Edit-message versioning, timestamps, and titles** — editing a message now versions correctly, preserves timestamps, and keeps the session title.

### Changed
- **Edit shows a "Creating edited version…" overlay** — editing a message now shows a working overlay during the fork + reconnect instead of an optimistic message echo (which could render in the wrong place); the real message appears once the forked session loads.
- **Dev tooling** — added tunnel scripts and made the Vite dev proxy target env-overridable (`PPM_DEV_API`).

## [0.14.13] - 2026-06-24

### Fixed
- **Mermaid preview no longer leaks "Syntax error" bombs** — when a Mermaid code block had invalid syntax (e.g. incomplete diagrams during AI streaming), `mermaid.render()` injected an error "bomb" SVG into the DOM and threw; the swallowed error left those orphaned error graphics stacked at the bottom of the page. The renderer now validates with `mermaid.parse(..., { suppressErrors: true })` before rendering (parse never touches the DOM) and defensively removes any orphaned render node, so invalid diagrams cleanly fall back to a plain code block.
- **Fork/edit no longer resets chat title to "Forked Chat"** — forking a chat or editing a message overrode the SDK-inherited summary and dropped any user-set title. The fork now inherits the source's title.

## [0.14.12] - 2026-06-23

### Fixed
- **Account rotation on rate limit no longer hangs** — when an account hit a rate limit, the provider could keep retrying the *same* exhausted account with an escalating 15s→30s→60s backoff (≈105s of dead waiting) whenever the other account was unavailable, and ping-pong between two already-limited accounts until the shared retry budget burned out. Rate limits now **switch to a genuinely different account** (tracked per-turn so each account is tried at most once) and retry immediately with no backoff; if no alternate account is available it **fails fast** with a clear "All accounts are rate limited" message instead of looping. `server_error` (5xx) is split out to keep its same-account backoff retry. Applied to both the assistant-error and result-level 429 paths.

### Added
- **Cooldown parking is now optional (default off)** — failing accounts (rate limit / usage limit / auth error / preflight refresh fail) are no longer parked in a cooldown by default; account rotation still proactively skips accounts at ≥95% of their 5-hour limit (based on real usage), and per-turn exclusion prevents re-hammering a failing account within a request, so the artificial cooldown lockout mostly just blocked otherwise-usable accounts. A new **Cooldown** toggle in the chat "Rotation & Retry" dialog and Settings → Accounts (config key `account_cooldown_enabled`, `PUT /api/accounts/settings`) restores the parking behavior when enabled.

## [0.14.11] - 2026-06-21

### Changed
- **Upgrade tunnel diagnostics** — the supervisor now logs the tunnel hand-off and adoption decision around a self-replace upgrade, so a Windows-only case where the public `trycloudflare` URL changes after upgrade can be traced from `ppm.log` on the next occurrence. New lines: the tunnel pid/url handed to the new supervisor, whether the kept-alive tunnel was still alive pre-upgrade, the new supervisor's startup `isUpgrade`/`prevState`/preserved pid+url, and an explicit adopted (URL preserved) vs FRESH tunnel (URL will change) decision. No behavior change.

## [0.14.10] - 2026-06-21

### Changed
- **Mobile project switcher reaches desktop parity** — the mobile project bottom sheet gains the features that previously only existed in the desktop flyout: a **search** field (filter by name/path), a **sort selector** (Recent / Priority / Name, sharing the server-synced `projectSortMode`), per-row **recent open-time** labels, and **Open in New Tab** + **Copy Path** actions in the long-press action sheet. Move Up/Down reorder is now scoped to Priority mode with no active search (matching desktop drag rules). Sort logic (`applySort` + `SORT_OPTIONS`) is extracted into a shared `project-sort.ts` used by both the desktop and mobile switchers.

## [0.14.9] - 2026-06-21

### Added
- **Custom project avatars** — set any project's avatar to an image uploaded from the client. Right-click a project in the switcher (or long-press in the mobile bottom-sheet) → **Change Image**; the picked file is center-cropped to a square and downscaled to a 128×128 webp in the browser, then uploaded. Images are stored content-addressed at `~/.ppm/avatars/<sha256>.webp` and served via `GET /api/projects/:name/image` with an immutable cache header. A custom image overrides the initials+color circle everywhere (switcher, mobile-nav, bottom-sheet) via a new shared `ProjectAvatar` component; **Remove Image** reverts to color+initials. Avatar files are cleaned up on project delete, deduped on upload, and preserved across rename. New `avatar-storage.service.ts`, `resize-image.ts`, store actions `setProjectImage`/`removeProjectImage`, and 9 route tests.

### Fixed
- **Rename no longer wipes project color/avatar** — `projectService.update()` rebuilt the entry as `{path,name}` only, silently dropping `color` (and now `image`) on rename/path change; it now preserves all existing fields.

## [0.14.8] - 2026-06-20

### Changed
- **Project switcher prefs sync across devices/tunnels** — the sort mode and the recently-opened timestamps are now persisted server-side (in the shared UI-prefs blob) instead of localStorage-only. On startup `hydrateUiPrefs()` pulls the server copy and rebuilds the local recent-order cache, so opening PPM on a fresh browser/device/tunnel reflects your last sort choice and recent-open history. New `projectSortMode` + `recentOpen` UI-pref validators (`settings.ts`); writes go to `PUT /api/settings/ui-prefs` on selection.
- **Larger project switcher flyout** — widened to 340px and raised the max height to 680px for easier scanning of longer project lists.

## [0.14.7] - 2026-06-20

### Added
- **Codex account portability (encrypted export/import)** — back up and move Codex logins between machines (parity with Claude accounts backup). The portable unit per account is its `CODEX_HOME/auth.json` plus any stored apiKey creds, bundled and encrypted with a user password (PBKDF2 + AES, shared `encryptWithPassword` scheme). New `codex-account-portability.ts` with `exportCodexEncrypted` / `importCodexEncrypted` (import skips ids that already exist — no clobber), exposed via `POST /api/codex-accounts/export` (downloads an encrypted blob) and `POST /api/codex-accounts/import`, with export/import controls in the Codex usage panel and Settings → Codex Accounts.
- **Project switcher sort modes** — the project dropdown can now sort by **Recent** (most-recently-opened, now tracked on selection), **Priority** (manual drag order), or **Name** (alphabetical); the choice persists across sessions. Drag-to-reorder is scoped to Priority mode.
- **Open project in new browser tab** — each row in the project switcher has an open-in-new-tab action (also in the right-click menu) that opens `/project/{name}` in a new tab.
- **Keyboard navigation in project search** — ↑/↓ move the highlight, Enter opens the highlighted project (defaults to the first match), Ctrl/Cmd+Enter opens it in a new tab, Esc closes.

## [0.14.6] - 2026-06-20

### Added
- **Codex (OpenAI) chat provider** — PPM's 3rd chat provider, implementing `AIProvider` directly against `codex app-server` over newline-delimited JSON-RPC (stdio). Delivers token-by-token streaming, multi-turn in one live session (`pushMessage` → `turn/start` multiplexed over a single notification stream), subprocess lifecycle (abort SIGTERM→SIGKILL + Windows `killProcessTree`, `cleanupAll` on shutdown), resume + sidebar history (rollout JSONL parser with a fail-closed cwd filter so cross-project transcripts never leak), and a model picker (`model/list`, paginated, TTL-cached). Approval mode reuses PPM's existing `permissionMode` (mapped to codex `{sandbox, approvalPolicy}`); the inbound approval / ask-user-input bridge is protocol-correct but dormant under the default `bypassPermissions` (Full access). Registers only when the scoped `@openai/codex` binary resolves (`codex login` required); PPM never manages Codex auth. New code under `src/providers/codex-app-server/`; removed the unused `@openai/codex-sdk` devDependency.
- **Codex multi-account** — manage multiple Codex logins (parity with Claude accounts). Each account owns its own `CODEX_HOME` dir (`~/.ppm/codex-accounts/<id>`, 0700) where the app-server writes `auth.json`; PPM spawns the app-server with the resolved home per session rather than holding tokens itself. Headless add via OpenAI API key (instant) or ChatGPT device-code (long-poll). Per-session account selection — sticky `codex_account_id` on session metadata → strategy (round-robin / fill-first / lowest-usage) → default `~/.codex`. Stored credentials are encrypted with the shared `~/.ppm/account.key` scheme. New `codex-account.service.ts`, `codex-account-login.ts`, `/api/codex-accounts` routes, and a Settings → Codex Accounts panel.
- **Codex quota / usage** — per-account 5-hour and weekly utilization via `account/rateLimits/read` (`parseCodexUsage`), surfaced through the provider's `getUsage()`.
- **Codex usage badge in chat toolbar** — Codex sessions now show the `5h:%·Wk:%` badge like Claude; clicking it opens a Codex accounts panel (per-account usage, add/remove, selection strategy) directly in the chat.

### Changed
- **Codex tool rendering** — exhaustive tool-call mapping so no Codex tool invocation is hidden; file edits render as Edit/Write and persist across history reloads.

## [0.14.5] - 2026-06-19

### Fixed
- **`ppm restart` self-heals an orphaned daemon after sleep/crash**: on Windows the Bun supervisor (and its job-object server child) can die on resume from hibernate while the detached cloudflared tunnel survives, leaving a half-alive daemon that `status.json` still names. `ppm restart` previously dead-ended with "Supervisor not running. Use 'ppm stop && ppm start'", forcing a manual two-step recovery. It now detects the dead supervisor, tears down the orphan tunnel + stale state (`stopServer({ kill: true })`), and starts a fresh daemon on the same port (`restart.ts`).

## [0.14.4] - 2026-06-18

### Added
- **Editor tab bar styles (Default / Boxed / Pill)**: new `editorTabStyle` UI preference (persisted + synced) selectable in Settings → Tab Style. Boxed and Pill render each tab as an independent bordered/filled shape so wrapped rows (Wrap Tabs) stay clean. Shared className recipes live in `tab-bar-style.ts`; `draggable-tab.tsx` and `tab-bar.tsx` read the chosen style (`settings-store.ts`, `settings.ts`).
- **Git panel split commit button**: VSCode-style primary `Commit (N)` + caret dropdown (Commit & Push, Commit & Sync, Amend Last Commit, Push, Pull, Fetch). Amend support added to the commit service/route (`git.service.ts`, `git.ts`).

### Changed
- **Unified navigation rail (sidebar redesign)**: the standalone project bar and the horizontal section tab strip merge into one left region — a top bar with the PPM wordmark + project switcher flyout (search, select, add, plus rename/color/delete/reorder via context menu) over a vertical section rail (Explorer/Search/Git/Database/Settings + conditional Jira/extensions) with footer utilities. Collapses to an icon-only rail (`sidebar.tsx`, `project-switcher.tsx`, `nav-section-rail.tsx`; removes `project-bar.tsx`).
- **Git panel commit-on-top**: on desktop the commit block sits directly under the branch header (above worktrees and the file list); mobile keeps it at the bottom. The standalone Push/Pull row is removed (now in the split-button dropdown).
- **Git panel history button opens Git Graph**: the header history button now launches the Git Graph extension (`git-graph.view`), falling back to the built-in Git Log tab when the extension is disabled.

### Fixed
- **Git panel header divider color**: the branch-header `border-b` had no border color (Tailwind v4 defaults to `currentColor`, rendering near-black); now uses `border-border`.

## [0.14.3] - 2026-06-17

### Fixed
- **In-app upgrade failed with "Executable not found in $PATH: bun"**: when PPM is launched via autostart (launchd/systemd), the spawned process does not inherit the shell `$PATH`, so the upgrade installer's bare `bun`/`npm` command could not be resolved. The installer now uses the absolute path of the running runtime (`process.execPath`) for the bun case, and resolves `npm` next to the runtime's bin dir (falling back to the bare name) for the npm case (`upgrade.service.ts`).

### Changed
- **Drop unused `action` prop from `FileActions`**: the component only ever handles delete, so the redundant `action: "delete"` prop was removed from all call sites; `adaptive-context-menu` `useRef` initialized explicitly to satisfy strict typings (`file-actions.tsx`, `file-tree.tsx`, `mobile-nav.tsx`, `tab-bar.tsx`, `adaptive-context-menu.tsx`).

## [0.14.2] - 2026-06-17

### Fixed
- **Claude SDK subprocess crash on OAuth/subscription accounts with 1M context**: when `context_1m` was enabled the provider always sent the `betas: ["context-1m-2025-08-07"]` header. Beta headers are honored only for API-key auth; OAuth/subscription sessions reject them ("Custom betas are only available for API key users. Ignoring provided betas.") and the subprocess crashed. The header is now sent only when authenticating with an API key (`ANTHROPIC_API_KEY` present); entitled OAuth accounts still get 1M context via the `[1m]` model suffix (`claude-agent-sdk.ts`).
- **Windows port reclamation on restart and self-replace**: a crashed supervisor could leave an orphaned server holding the inherited listening socket, blocking the new server from binding. Startup now tree-kills the tracked supervisor/server/tunnel PIDs from a stale `status.json` before the port check, and when the port is still held it resolves the real listener via `netstat -ano` (`findPortListenerPid`) — an alive stale-PPM holder (`isPpmProcess`) is reclaimed by tree-kill, while a dead-process zombie socket auto-falls back to a nearby free port. The supervisor self-replace handoff applies the same netstat-based holder resolution before spawning its successor (`windows-process-tree.ts`, `index.ts`, `supervisor.ts`).

## [0.14.1] - 2026-06-15

### Added
- **Inherit MCP servers from Claude Code**: PPM now auto-loads MCP servers configured in Claude Code's `~/.claude.json` (global top-level servers + project-scoped servers matching the session's cwd), so MCP installed via `claude mcp add` works in PPM without re-adding it. Read fresh per query and merged with PPM's own MCP registry, where PPM DB entries override inherited ones on name conflict. Toggle via the new `inherit_claude_mcp` provider flag (default on) exposed as "Inherit Claude Code MCP" in Settings → AI (`claude-code-mcp.service.ts`, `claude-agent-sdk.ts`).

## [0.14.0] - 2026-06-15

### Added
- **Scheduled Agents (cron scheduler)**: PPM can now periodically wake a Claude session to work on a project unattended. SQLite v31 adds `schedules` + `schedule_runs` (per-job cron expression, project, prompt, permission mode, `max_turns`/`timeout_ms` budgets, snapshot `provider_id`). The in-process scheduler (`scheduler-core.ts`) ticks every 60s with a refcounted concurrency guard that records `skipped` runs when a prior run is still active; `scheduler-runner.ts` keeps one persistent session per job (resume-or-create), drains output into a 32KB head+tail buffer, enforces a wall-clock timeout via `abortQuery`, rotates to a fresh session past 80% context, and sends a Telegram summary through `notificationService.broadcast` (offline-gated). Boot-time hygiene orphans stale `running` rows (>2h) and prunes runs older than 30 days (`scheduler-db.service.ts`).
- **CLI `ppm schedule`**: `add | list | rm | enable | disable | run-now | runs`. `run-now` bypasses the concurrency guard with a `wasRunning` warning.
- **REST `/api/schedules`**: full CRUD + `:id/run-now` + `:id/runs`, with cron and numeric-budget validation.
- **Settings → Scheduled Agents UI**: mobile-first section (bottom-sheet form on mobile, dialog on desktop, long-press adaptive context menu, 44px touch targets), 10s visibility-gated polling, and per-schedule run history with status pills (`src/web/components/settings/schedules/*`).

### Changed
- **Claude SDK provider**: the `done` event now carries `costUsd` (from `total_cost_usd`) and `SendMessageOpts` accepts a per-query `maxTurns` override (falls back to the global provider default). Both additive — existing chat flows are unaffected (`chat.ts`, `claude-agent-sdk.ts`).

## [0.13.113] - 2026-06-15

### Fixed
- **Windows auto-start now uses Task Scheduler (at-logon)**: the HKCU `Run` key did not reliably launch PPM at logon and is swept by third-party startup-cleaner utilities. `ppm autostart enable` now registers an at-logon scheduled task via `schtasks` (no admin required) that runs the existing hidden VBS launcher, and removes the legacy `Run` key so older installs don't double-launch. `autostart status` reports the Task Scheduler state (`autostart-generator.ts`, `autostart-register.ts`).

## [0.13.112] - 2026-06-15

### Added
- **Live task tracker in chat**: Claude's `TaskCreate`/`TaskUpdate`/`TaskStop` calls are now tracked and shown in a pinned, collapsible tracker above the chat scroll area (collapsed by default; auto-hides once every task is completed/stopped; ✓/▶/○ status rows with `N/M done`). Task state is rebuilt on the backend from the full session JSONL via a new endpoint `GET /chat/sessions/:id/tasks` and a pure `aggregateTasks()` fold, so tasks resolve correctly even when the create scrolled out of the frontend's paginated window (`task-status-aggregator.ts`, `chat.ts`, `task-tracker.tsx`, `use-tasks.ts`).
- **Readable inline Task cards**: `TaskCreate`/`TaskUpdate`/`TaskStop` tool cards now render subject + status badge instead of raw JSON (`tool-cards.tsx`).

### Fixed
- **Windows session-transcript resolution**: `resolveSessionJsonlPath` now replaces all path separators (`/ \ :`) and falls back to scanning `~/.claude/projects/*` for the session transcript, fixing drive-letter/casing mismatches that returned no data on Windows. `validateJsonlPath` now compares paths separator-insensitively, fixing a false "path traversal detected" on Windows that also affected the expand-compact (`/pre-compact-messages`) endpoint (`chat.ts`, `jsonl-transcript-parser.ts`).

## [0.13.111] - 2026-06-12

### Added
- **ScheduleWakeup tool card**: chat now renders a dedicated card for the SDK's `ScheduleWakeup` tool — summary row shows a clock icon with the human-readable delay (`30m`, `1m 30s`) and truncated reason; expanded view shows delay, reason, and the prompt that fires on wake (`tool-cards.tsx`).

### Fixed
- **UI prefs/theme now restore after login on a fresh origin**: `fetchServerInfo()` only ran once at mount — before auth — so on a brand-new origin (e.g. a new tunnel URL with empty localStorage) the auth-gated `/settings/theme` and `/settings/ui-prefs` requests got 401 and the 0.13.106 server-side prefs were never pulled. Server info is now re-fetched when auth state flips to authenticated, restoring Wrap Tabs & friends right after login (`app.tsx`).
- **Version switcher visible on deep fork leaves**: `resolveVersionGroup` now walks up the ancestor chain while the queried message lies in the inherited pre-fork prefix, so a grandchild session still shows the `‹ n/m ›` switcher at an ancestor's branch point instead of losing it after two levels of edits (`session-branch.service.ts`).

## [0.13.110] - 2026-06-12

### Fixed
- **Scannable, seamless QR codes in the web terminal**: `ppm status` QR codes were unscannable in the web terminal. The xterm DOM renderer drew block-element glyphs from the brand UI font (Geist Mono), leaving sub-pixel gaps between rows that broke the QR pattern. The terminal now uses a terminal-grade font stack (Consolas/Cascadia/Menlo) whose block glyphs fill the full cell, plus the WebGL renderer which draws block/box-drawing glyphs geometrically (gap-free, like a native terminal) with `onContextLoss` + `try/catch` fallback to the DOM renderer. QR output also uses full-block mode for robustness in plain OS terminals (`use-terminal.ts`, `status.ts`).
- **Failed Edit cards no longer show a stale diff**: Edit/MultiEdit chat cards auto-expand to show the inline diff, but stayed expanded even when the tool result was an error (the diff was never applied). They now skip auto-expand on error and collapse once if the error arrives after expanding (`tool-cards.tsx`).
- **Lost chat sends after same-tab session swap**: `isConnected` is now scoped to the current session, so an edit/fork or version switch can't leak a stale `connected=true` and flush a queued send into a still-CONNECTING socket. Error events also attach to the in-progress assistant message and dedupe identical consecutive errors instead of re-materializing duplicates (`use-chat.ts`).

### Changed
- **xterm upgraded to the 6.1 beta line**: `@xterm/xterm` `6.0.0` → `6.1.0-beta.285` (with matching `addon-fit`/`addon-web-links` betas and `addon-webgl` `0.20.0-beta`), required because WebGL renderer support for xterm 6 currently ships only on the beta line.

## [0.13.109] - 2026-06-12

### Fixed
- **Windows: `ppm restart` timed out and re-zombied the port**: All restart paths (`ppm restart` command file, cloud command, SIGUSR2) killed only the server PID, instantly orphaning SDK grandchildren that hold the inherited listening-socket handle — the respawned server could never bind and restart timed out. Restart now goes through the tree-kill + orphan-reap shutdown path, and `spawnServer` additionally reaps tracked orphans before **every** bind, so crash loops self-heal instead of pausing at max_restarts (`supervisor.ts`).

### Known limitation
- Detached daemons spawned from chat sessions whose parent exits immediately (e.g. `agent-browser`) are undiscoverable by the descendant snapshot (the parent chain breaks before the first 30s sample) and can still pin a port if they outlive the server. `ppm start` falls back to auto-selecting a nearby free port in that case.

## [0.13.108] - 2026-06-12

### Added
- **Clickable `file:line` refs in chat**: Inline-code references like `utils.ts:6215` (and ranges `utils.ts:6215-6230`) in assistant messages are now clickable — they open the file in the editor scrolled to the line, with the range selected/highlighted. Parsing uses a non-greedy `path:line[-end]` regex anchored to the last `:digits` so Windows absolute paths (`C:\proj\utils.ts:6215`) resolve correctly. A `revealAt` nonce in tab metadata makes an already-open file (or a re-click of the same ref) re-jump, since editor reveal previously only ran on mount and tab dedup ignores the line. This also fixes the search panel's jump-to-line for files that are already open (`markdown-code-block.tsx`, `markdown-renderer.tsx`, `markdown-context.ts`, `code-editor.tsx`).

## [0.13.107] - 2026-06-12

### Fixed
- **Windows: zombie port after upgrade/restart (524 + crash loop)**: The server's listening socket handle is inheritable on Windows, so Claude SDK grandchildren (and any long-running scripts they spawn) keep the port in a zombie `LISTENING` state owned by a dead PID when they outlive the server. `taskkill /T` can't reach descendants whose parent chain already broke, so after an upgrade the new server failed to bind (`exit 1` → supervisor `PAUSED — max_restarts`), the tunnel returned **524** (zombie socket completes the TCP handshake but never accepts), and `ppm stop --kill` couldn't free the port. The supervisor now snapshots the server's descendant PIDs (+ creation time, guarding against PID reuse) every 30s into `~/.ppm/tracked-descendants.json` and reaps survivors on server shutdown, supervisor startup, `ppm stop`, and when `ppm start` finds the port in use — so a stuck port self-heals (`windows-process-tree.ts`, `supervisor.ts`, `stop.ts`, `server/index.ts`).
- **Tunnel URL no longer rotates while the server is down**: The tunnel probe treated a dead origin as a zombie tunnel and regenerated the trycloudflare URL every ~5 minutes during a server crash loop or paused state. It now skips the URL health probe unless the server is actually running (`supervisor.ts`).

## [0.13.106] - 2026-06-12

### Fixed
- **UI settings survive tunnel/origin changes**: View preferences (Wrap Tabs, Word Wrap, sidebar collapsed/width, git status view mode, active sidebar tab, Jira toggle) are now persisted server-side and restored on load, mirroring how `theme` already worked. Previously these lived only in `localStorage`, which is origin-scoped — switching the tunnel URL gave a fresh empty store, so the settings appeared to reset. New `GET`/`PUT /settings/ui-prefs` endpoints store them as a `ui_prefs` blob in the config table; the frontend pushes changes (debounced) and pulls them back via `fetchServerInfo` (`settings.ts`, `settings-store.ts`).

## [0.13.105] - 2026-06-11

### Added
- **Cancel an edit**: Editing a message now shows an "Editing message — your next send replaces it" bar above the input with a **✕ Cancel** button. Cancel disarms the pending fork, clears the prefilled input, and the next send goes out as a normal new message. Previously the armed edit state was invisible and could not be abandoned — clearing the input and typing something new would still fork at the old anchor (`chat-tab.tsx`, `message-input.tsx`).
- **Editing highlight**: The user message being edited is highlighted (primary ring + stronger tint) in the transcript so it's clear which message the edit targets — including the first message of a session (`message-list.tsx`, `chat-tab.tsx`).
- **Real-time command output on Windows**: PowerShell (and Bash) tool output now streams live into tool cards on native Windows. Without `pgrep`/`/proc`/`lsof`, the spy discovers the SDK's `.output` file by scanning `%LOCALAPPDATA%/Temp/claude/{project-slug}/*/tasks/` for the newest file born after the tool call started; previously Windows was a no-op and output only appeared when the tool finished (`bash-output-spy.ts`, `ws/chat.ts`).

### Changed
- **Flash-free version switching**: Swapping between edit versions (`‹ n/m ›` or sending an edit) no longer flashes the full-screen "Loading messages…" state — the old transcript stays on screen while the sibling loads, and since versions share an identical prefix only the divergent tail visibly changes (`message-list.tsx`, `chat-tab.tsx`).
- **Input stays mounted across session swaps**: The message input no longer unmounts/remounts (flash + lost text) while the per-session draft reloads on a same-tab session swap; it now waits only for the first draft load, then stays mounted. Typed text survives version switches; a saved draft of the target session still replaces the input content when present (`chat-tab.tsx`).
- **"View Diff" inline with the file path**: On Edit tool cards the View Diff link now sits on the same row as the file name (right beside the open-file button) instead of on its own line; long paths still wrap without pushing the link around (`tool-cards.tsx`).
- **Lazy diff preview**: `EditDiffPreview` extracted from `tool-cards.tsx` into its own lazily-loaded module so the diff renderer loads on demand (`edit-diff-preview.tsx`, `tool-cards.tsx`).

### Fixed
- **WebSockets behind https tunnels**: When the dev UI is served over https (e.g. a Cloudflare tunnel), chat and terminal WebSockets no longer try to connect directly to `ws://host:8081` — which isn't reachable and is blocked as mixed content — and instead use the same-origin `wss://` proxy (`ws-client.ts`, `use-terminal.ts`).

## [0.13.104] - 2026-06-11

### Added
- **Inline diff preview on Edit/MultiEdit tool cards**: Edit (and MultiEdit, per edit) cards now auto-expand and render a compact inline diff — old lines tinted red, new lines green — directly in the card, so changes are visible without clicking through. Each side caps at 8 lines with a `… +N more lines` indicator; the full Monaco "View Diff" tab is still one click away (`tool-cards.tsx`).
- **Scrollable subagent step list**: The nested step list under Agent/Task cards is now height-capped (`max-h-64` mobile / `max-h-96` desktop) with internal scroll and guarded auto-scroll — it follows the newest step while streaming but pauses if you scroll up to read (`tool-cards.tsx`).

### Changed
- **Diff colors match the Monaco editor**: Inline tool-card diffs now use Monaco-style line tints (new `--color-diff-added` / `--color-diff-removed` tokens, light + dark) with neutral foreground text instead of saturated red/green text (`globals.css`, `tool-cards.tsx`).
- **"View Diff" moved up**: The View Diff link now sits directly under the file name, above the inline diff (`tool-cards.tsx`).
- **Suppressed edit success boilerplate**: Edit/Write/MultiEdit/NotebookEdit cards no longer show the SDK's "The file … has been updated successfully" result line — the inline diff/content already conveys the change. Error results are still shown (`tool-cards.tsx`).

## [0.13.103] - 2026-06-11

### Added
- **Claude Fable 5 model**: Added `claude-fable-5` (Anthropic flagship) to the model picker and `ppm init`. The model list is now sorted by power (strongest first): Fable 5 → Opus 4.8 → Opus 4.7 → Opus 4.6 → Sonnet 4.6 → Haiku 4.5 (`claude-agent-sdk.ts`, `config.ts`, `init.ts`).
- **Edit a chat message and continue in the same tab (global branch tree)**: A new **Edit** button (pencil) on user messages sits beside the existing Fork button. Editing prefills the message into the input; on send it forks the session at that point (SDK `forkSession` — there is no in-place rewind, so each edit mints a new session) and **swaps the current tab to the forked session** instead of opening a new tab (the Fork button still opens a new tab). Edits are linked into a **global branch tree** persisted in a new `session_branches` table (`child_id`, `parent_id`, `fork_msg_id`, `fork_ordinal`, `root_id`) — schema migrations v29/v30 — enabling a future whole-tree overview. A `‹ n/m ›` **version switcher** appears on any message that has edited siblings; prev/next swaps the tab to the sibling session. The version group is anchored on the divergent message's **user-message ordinal** (stable across forks — `forkSession` reassigns message UUIDs, so a UUID anchor breaks on the child). The session history list **collapses each tree to a single row** (its most recently active node); pinned sessions are never collapsed. Deleting a session is **leaf-only** (409 if it still has edited children). New endpoint `GET /chat/sessions/:id/versions?ordinal=` returns the ordered version group. (`session-branch.service.ts`, `chat.ts`, `db.service.ts`, `chat-tab.tsx`, `message-list.tsx`, `version-switcher.tsx`)

### Changed
- **Default model is now Claude Opus 4.8** (was Sonnet 4.6) for new configs and `ppm init`. Note: Opus has a higher per-token cost than Sonnet; switch per-session in the model picker if you prefer the cheaper default (`config.ts`, `init.ts`).

## [0.13.102] - 2026-06-08

### Fixed
- **Operators in tool cards looked struck through**: The ligature fix in 0.13.93 only scoped `.markdown-content` code, but Bash tool-card command/output render in plain `<pre class="font-mono">` outside that scope, so Geist Mono still joined `--`, `===`, `=>` into bar glyphs that read as strikethrough. Replaced the scoped rules with one global rule disabling ligatures on `pre`/`code`/`kbd`/`samp`/`.font-mono`, covering tool cards, Grep/Glob details, and markdown code blocks (`globals.css`).

## [0.13.101] - 2026-06-08

### Fixed
- **Windows: tunnel URL now survives upgrade + no blank console windows pop up**: After an in-place upgrade on Windows, two blank terminal windows (`bun.exe` server child + `cloudflared`) appeared and the public tunnel got a brand-new trycloudflare URL every time. Two root causes, both in the self-replace upgrade path. (1) **Tunnel killed on supervisor swap**: cloudflared was launched with `Bun.spawn`, which puts children in the supervisor's Windows job object — so the instant the old supervisor exited at the end of self-replace, the job object closed and killed the tunnel. The new supervisor's `adoptTunnel()` then found a dead PID and spawned a fresh tunnel with a new URL. The tunnel is now launched via `node:child_process` with `detached: true` + `unref()`, escaping the job object so cloudflared outlives the supervisor swap and the new supervisor adopts it by PID — the macOS/Linux orphaning behaviour achieved explicitly. (2) **Pop-up windows**: the new supervisor is itself spawned consoleless (`detached`), so its `Bun.spawn` console children each allocated a fresh visible console window. Added `windowsHide: true` to the server-child spawn, the detached tunnel spawn, and the `taskkill` tree-kill — children (and the Claude SDK grandchildren they spawn) are now windowless regardless of the parent's console state (`supervisor.ts`). Note: the very first upgrade onto this version still rotates the URL once (the still-running old supervisor predates the fix); every upgrade after that preserves it.

## [0.13.100] - 2026-06-08

### Fixed
- **IDE "opened file" context no longer rendered as raw text in chat**: The `<ide_opened_file>` context tag injected by IDE extensions (reporting the file the user has open) was not parsed by the chat renderer, so the full `<ide_opened_file>The user opened the file …</ide_opened_file>` string leaked into the user message bubble as plain inline text. `UserBubble` now extracts the tag, pulls out the file path, and renders it as a clickable "Opened in IDE" chip (reusing `FilePathChip`) above the clean message text (`message-list.tsx`).

## [0.13.99] - 2026-06-08

### Fixed
- **Chat session now reloads MCP/config when all tabs close**: PPM keeps a persistent streaming query per session, and it reads MCP servers only once at creation — so MCP servers added after a session started never took effect for follow-up messages (no in-app equivalent of terminal `Ctrl+C` + `claude --resume`). When the last listening client disconnects and Claude is idle (turn finished, no pending approval), PPM now tears down the streaming query. The next message recreates it via the resume path, reloading fresh MCP/config while preserving context from JSONL, and frees the idle subprocess. Reuses the existing `set_model` abort-when-idle flow (`server/ws/chat.ts`).
- **Grid panel focus after closing the last tab in a split**: Closing the last tab in a split panel now focuses an adjacent grid panel instead of leaving focus orphaned (`tab-store.ts`).

## [0.13.98] - 2026-06-07

### Fixed
- **Windows: PPM no longer dies after upgrade (zombie-port root fix)**: On Windows the supervisor only killed the direct server-child PID. The server spawns Claude SDK grandchildren that are node-spawned (so they live outside Bun's job object); a single-PID kill orphaned them, and they kept the inherited listening socket open — leaving the port in a zombie `LISTENING` state owned by a dead PID. The previous workaround then shifted the server to a different port (`port+1..+20`), splitting the brain: the tunnel and supervisor still targeted the original port, so the app became unreachable after every restart/upgrade. The supervisor now tree-kills on Windows (`taskkill /PID <pid> /T /F` — the `/T` reaps grandchildren, the Windows analog of POSIX process-group kill) across all three kill paths (health-restart, self-replace/upgrade, shutdown), releasing the socket cleanly. The server child no longer shifts ports: it waits up to 10s for the original port to free and otherwise fails loud so the supervisor respawns on the same port (`supervisor.ts`, `server/index.ts`). macOS/Linux were never affected and their behavior is unchanged (and incidentally hardened to process-group kill).

## [0.13.97] - 2026-06-07

### Fixed
- **Public tunnel no longer disappears after a network blip**: The supervisor's tunnel watchdog had two flaws that left users with no share URL. (1) After 10 quick regenerations it entered a **10-minute cooldown with `shareUrl=null`** — a multi-minute dark window. Removed: the tunnel now retries forever at a capped 60s backoff (+ jitter), so it's never dark longer than ~60s. (2) The health probe killed and **regenerated a brand-new URL after just ~90s** of public-URL unreachability, even though cloudflared self-heals transient QUIC drops on its own — churning URLs and burning the restart budget. The probe now only regenerates a truly-zombied URL (process alive but edge dropped) after ~5min (`TUNNEL_ZOMBIE_THRESHOLD`); real process death still respawns instantly (`supervisor.ts`).
- **Tunnel now always starts with the daemon**: The supervisor still gated the tunnel on the deprecated `--share` flag, so a daemon launched at boot without it (e.g. a stale launchd plist) came up with no tunnel. The supervisor is now unconditional (`share = true`), matching the already-shipping "tunnel always enabled" behavior at `ppm start` (`supervisor.ts`).

## [0.13.96] - 2026-06-06

### Added
- **Proxy request logging to SQLite**: Every proxy request (success, error, rate_limited) is logged to a new `proxy_requests` table (migration v28) with metadata: endpoint, model, account ID/label, caller IP/UA, status, duration. Message content and tokens are not stored — metadata only.
- **GET /proxy/stats endpoint**: New `GET /proxy/stats` endpoint (behind proxy auth) returns request statistics for the last hour, last 24 hours, and all-time totals, grouped by model, account label, and caller IP. Helps diagnose which caller/model/account is consuming quota.
- **Auto-cleanup of proxy request logs**: 30-day retention on `proxy_requests` table — runs on server startup and daily thereafter, automatically purging older requests.
- **Dismiss & clear chat error messages**: Each error/system bubble (rate limit, usage limit, auth failure) now has an X to dismiss it, and a sticky "Clear all errors" pill appears when more than one is present (`use-chat.ts`, `chat-tab.tsx`, `message-list.tsx`).

### Changed
- **Usage/session limit no longer retries futilely**: Hard usage limits (5-hour/weekly caps that carry a reset time) were lumped into transient `rate_limit` handling, so PPM kept retrying the same exhausted account with backoff and resurfacing the same error repeatedly. They are now classified separately — the exhausted account is cooled down until its real reset time (`onUsageLimit`) and the query rotates through fresh accounts once each, stopping with a single clear error when none remain (`claude-agent-sdk.ts`, `account-selector.service.ts`).

### Fixed
- **Windows graceful shutdown via shutdown file**: On Windows, `SIGTERM` maps to `TerminateProcess`, so the server child's graceful handlers never fired and could leave zombie sockets. The supervisor now writes a `.server-shutdown` file that the server child polls for (200ms), releasing the listening socket cleanly before exit. Auto-selected fallback ports are now persisted to `status.json` so supervisor health checks and the tunnel proxy follow the actual port (`server/index.ts`, `supervisor.ts`).
- **Zombie socket auto-recovery on Windows**: When a `Bun.serve()` process crashes, Windows can keep the listening socket bound to the dead PID. PPM now detects zombie sockets via a `netstat` PID-liveness check and auto-selects a nearby free port (port+1..port+20) instead of failing with "Port in use".
- **Upgrade signal failure now shows error details**: When the supervisor signal fails during `POST /api/upgrade/apply`, the response now includes the specific error reason instead of a generic "Restart manually" message.
## [0.13.95] - 2026-06-06

### Fixed
- **1M context toggle now actually enables 1M**: The 0.13.94 toggle only forwarded the `context-1m-2025-08-07` beta header, which the current CLI ignores for newer models — `/context` still showed 200k on Opus 4.8. Two changes make it work: (1) the bundled `@anthropic-ai/claude-agent-sdk` is now synced to the pinned `0.3.146` (its CLI v2.1.146 recognizes `opus-4-8`; node_modules had drifted to `0.2.81`); (2) when the toggle is on, PPM appends a `[1m]` suffix to the model name — the CLI's GA mechanism for a 1M window — which it strips before the API call. Verified end-to-end: `contextWindow=1000000` on an entitled Team account (`claude-agent-sdk.ts`). Requires a Max/Team/Enterprise account and a supported model; others will error.

## [0.13.94] - 2026-06-06

### Added
- **1M context window toggle**: New AI-settings switch to enable the `context-1m-2025-08-07` beta header. Requires an entitled account (Max/Team/Enterprise) and an Opus 4 / Sonnet 4 model; other accounts will error (`config.ts`, `ai-settings-section.tsx`, `claude-agent-sdk.ts`).

### Fixed
- **529 Overloaded errors repeated in chat**: A single 529 (server overloaded) turn rendered the same "API Error: 529 Overloaded…" block multiple times, plus duplicate user bubbles and a stray "No response requested." This came from three sources, now fixed: (1) the provider only detected 401/quota errors in raw assistant text, so 529 text fell through to normal rendering — now `API Error: 5xx` text is detected and routed into the existing retry branch (`claude-agent-sdk.ts`); (2) each retry attempt yielded its own `error` event that accumulated — retries now emit a single replaceable `status_update` ("Đang thử lại (N/M)...") and surface only one final error when retries are exhausted; (3) on reload, the persisted "No response requested." no-op assistant turn now gets filtered (`jsonl-transcript-parser.ts`). Added a frontend safety-net that replaces (not appends) consecutive identical error events (`use-chat.ts`).

### Docs
- **README demo**: Added desktop + mobile demo GIFs (with full-quality MP4 links) to the README.

### Fixed
- **Operators in code blocks looked struck through**: Geist Mono's contextual ligatures joined `===`, `!==`, `=>` etc. into a single connected bar glyph, which read like a strikethrough line cutting through adjacent code. Disabled `font-variant-ligatures` on markdown `pre`/`code` so each operator character renders distinctly (`globals.css`).

## [0.13.92] - 2026-06-02

### Fixed
- **Markdown wrongly rendered text as math (KaTeX)**: `remark-math` defaults to `singleDollarTextMath: true`, so any text with paired single `$` — bash variables (`$repo`, `$dir`), prices, regex — was parsed as inline math and rendered by KaTeX, mangling quotes/spacing and turning `===` into operator bars that looked like struck-through text. Disabled `singleDollarTextMath` so only explicit `$$block$$` math triggers KaTeX (`markdown-renderer.tsx`).

### Changed
- **Chat nav buttons always visible**: Up/down message-nav buttons now always render with a disabled state instead of mounting/unmounting conditionally, restyled smaller and translucent with backdrop blur to avoid layout shift as scroll position changes.

## [0.13.91] - 2026-06-02

### Fixed
- **Chat Down nav button got stuck**: The new bottom-right Down button only worked once in a while because its "below" selection threshold (`containerTop + 8px`) was smaller than the `12px` landing offset — after a jump, the just-landed user message still matched the threshold and got re-selected, scrolling ~0px. The threshold now clears the landing zone (`containerTop + SCROLL_OFFSET + EPSILON`), so Down steps through messages one by one and falls back to the bottom after the last (`message-list.tsx`).

## [0.13.90] - 2026-06-01

### Changed
- **Chat scroll buttons → user-message navigation**: Replaced the single centered "Scroll to bottom" pill with a stacked pair of bottom-right icon buttons that navigate between your own messages. Up jumps to the nearest user message above the viewport (hidden when none above); Down jumps to the nearest one below, falling back to the very bottom (hidden when already at bottom). Real user messages are tagged with `data-user-message` (system-context bubbles excluded); button visibility is tracked via an rAF-throttled scroll listener + `ResizeObserver`. Buttons use ≥44px touch targets per mobile-first guidelines (`message-list.tsx`).

## [0.13.89] - 2026-06-01

### Fixed
- **Markdown text wrongly struck through**: `remark-gfm` defaults to `singleTilde: true`, so any text wrapped in single tildes (`~text~`) — e.g. a stray pair of `~` on one line from shell paths or config — rendered as strikethrough in chat/tool-card markdown. Disabled `singleTilde` so only the explicit `~~double~~` form triggers strikethrough (`markdown-renderer.tsx`).

## [0.13.88] - 2026-05-29

### Added
- **Per-session model switcher in chat input**: A compact model chip (e.g. "Opus 4.8") next to the provider selector shows the active model and lets users switch it per session. The choice persists per session (new `session_metadata.model` column, DB migration v27) and falls back to the global provider default when unset. Switching while idle aborts the idle subprocess so the next message recreates the query with the new model via the resume path (history preserved); the chip is disabled mid-turn since the SDK can't change model in-flight.

## [0.13.87] - 2026-05-29

### Added
- **Claude Opus 4.8 model support**: Add `claude-opus-4-8` as available model across SDK provider, CLI init, proxy test UI, JSON schema, and config validation. Released by Anthropic 2026-05-28 with improved agentic coding (64.3%→69.2%), 1M context window, fast mode 2.5× faster + 3× cheaper, same pricing as Opus 4.7 ($5/$25 per M tokens). Coexists with Opus 4.7/4.6.

### Fixed
- **Rate-limit detection misses quota variants**: Literal `"hit your limit"` match in `claude-agent-sdk.ts` failed against Anthropic's variants like `"hit your weekly limit"` / `"hit your 5-hour limit"`, so quota-exhausted sessions were classified as generic errors instead of `rate_limit` (no auto-switch, no proper hint). Replaced with regex `/hit your (?:[\w-]+\s+)*limit/i` in all three detection sites (HTTP error, assistant text content, error hint message).

### Changed
- **Refresh bundled PPM skill assets**: Regenerated `assets/skills/ppm/{SKILL,references/cli-reference,references/http-api}.md` to current version stamp.

## [0.13.86] - 2026-05-26

### Fixed
- **Tunnel permanently disabled on transient cloudflared API failure**: Regex `TUNNEL_URL_REGEX` matched `https://api.trycloudflare.com` from cloudflared error output (`failed to request quick Tunnel: Post "https://api.trycloudflare.com/tunnel"`), causing supervisor to treat a failed tunnel as ready with a bogus URL. Combined with `tunnelRestarts > MAX_RESTARTS` permanently disabling the tunnel, a brief network blip left the server with no tunnel until full restart. Fix: negative-lookahead excludes `api.` subdomain (`tunnel.service.ts`, `supervisor.ts`); after MAX_RESTARTS the supervisor now waits 10min, resets the counter, and resumes spawning instead of giving up.

## [0.13.85] - 2026-05-23

### Fixed
- **Skills not loading on Windows**: Slash skill/command discovery walker hardcoded `/` in its symlink-escape boundary check — on Windows `path.resolve()` returns backslash-separated paths, so every subdirectory under `.claude/skills` (and other ecosystem roots) was rejected and zero skills were discovered. Replaced literal `/` with `path.sep` in both boundary checks (`skill-loader.ts`)

## [0.13.84] - 2026-05-21

### Fixed
- **Git Graph auto-reopens in wrong project**: Extension tabs (git-graph) from non-active projects no longer kept alive in TabPool — prevents recovery mechanism from creating phantom tabs showing another project's data on project switch

## [0.13.83] - 2026-05-21

### Changed
- **Upgrade Claude Agent SDK**: Upgraded `@anthropic-ai/claude-agent-sdk` from 0.2.81 to 0.3.146 — includes stability fixes for subprocess crash (JSON parse error on `◆` streaming token)

## [0.13.82] - 2026-05-20

### Fixed
- **Compact command shows raw XML tags in chat UI**: SDK local-command tags (`<local-command-caveat>`, `<command-name>`, `<command-message>`, `<local-command-stdout>`) now properly parsed — compact messages render as clean slash command chip + plain text output instead of raw XML

## [0.13.81] - 2026-05-19

### Fixed
- **Text not selectable in AI question dialog**: Question text, option labels, and descriptions in the AskUserQuestion card can now be selected and copied

## [0.13.80] - 2026-05-18

### Changed
- **Cloud WS notification dispatch**: Replaced local web push with cloud WebSocket notification dispatch

## [0.13.79] - 2026-05-18

### Fixed
- **Running `bun test` on host kills PPM service**: Module-level `afterEach` in autostart-register test called `disableAutoStart()` after every test (including always-run cross-platform tests), which executed `systemctl --user stop ppm.service` and killed the production PPM

## [0.13.78] - 2026-05-15

### Fixed
- **Ctrl/Cmd+Enter not working in SQL files**: SQL files opened in code editor now support Ctrl/Cmd+Enter to run the statement at cursor, matching database viewer behavior

## [0.13.77] - 2026-05-15

### Fixed
- **SQL autocomplete suggests columns from wrong table**: When editor contains multiple statements, autocomplete now scopes table references to the current statement at cursor instead of all statements in the editor

## [0.13.76] - 2026-05-15

### Fixed
- **Fork session returns empty session**: Forking a chat at a specific message no longer silently creates an empty session when the SDK can't find the message UUID. Backend now returns `400` with clear error and FE shows a toast — common after auto-compaction or interrupted streams.
- **Ghost message UUIDs in streaming**: Provider no longer captures `lastMessageUuid` from `stream_event` partial envelopes (per-event UUIDs that aren't persisted to JSONL). Only canonical `SDKAssistantMessage.uuid` is used, eliminating ghost UUIDs that broke fork/rewind around auto-compact boundaries.

## [0.13.74] - 2026-05-12

### Fixed
- **SQL BEGIN transaction error in Postgres**: Running `BEGIN;` in SQL editor no longer throws `UNSAFE_TRANSACTION` — transaction control statements are now handled gracefully via `sql.begin()` instead of raw `sql.unsafe()`
- **SQL CodeLens groups transaction blocks**: `BEGIN...COMMIT/ROLLBACK` blocks now show a single "▷ Run Transaction" button that executes the entire block atomically; individual statements inside still get their own "▷ Run" buttons
- **SQL transaction block folding**: `BEGIN...COMMIT/ROLLBACK/END` blocks are now collapsible in the editor so users can see where the transaction starts and ends

## [0.13.72] - 2026-05-12

### Fixed
- **File upload sends path instead of content**: Attaching files via paperclip, paste, or drag-drop now always uploads file content to server instead of resolving to project paths — fixes broken references when host machine differs from PPM server

## [0.13.71] - 2026-05-11

### Added
- **Readonly toggle on Database Viewer toolbar**: Same ShieldCheck/WRITE toggle added to the database viewer tab toolbar

## [0.13.70] - 2026-05-11

### Fixed
- **SQL readonly false positive**: `isReadOnlyQuery` no longer blocks SELECT queries containing write keywords inside string literals (e.g. `'NEEDS UPDATE'`)

### Added
- **Readonly toggle on SQL toolbar**: Quick toggle button next to Play button — shows ShieldCheck when readonly, destructive `WRITE` badge when writes enabled

## [0.13.69] - 2026-05-10

### Fixed
- **Stale extension cleanup**: Extensions removed from codebase (e.g. `@ppm/ext-database`) are now auto-cleaned from DB on startup — previously caused "Entry point not found" error toast on every page load

## [0.13.68] - 2026-05-08

### Added
- **Git clone in Add Project**: Clone a repo directly from the Add Project dialog — paste a Git URL (HTTPS or SSH), choose a parent directory, and PPM clones and registers the project automatically. Last-used clone directory is persisted.

## [0.13.67] - 2026-05-06

### Fixed
- **Extension tabs auto-focus**: Git Graph and other extension tabs no longer steal focus on page load, project switch, or WS reconnect — only explicit user opens (Cmd+G, command palette) trigger focus

### Added
- **Commit-to-commit diff**: Diff viewer now supports comparing a file between two commits via `ref2` parameter, not just commit vs working tree
- **Process age column**: System monitor shows how long each process has been running

## [0.13.66] - 2026-05-06

### Fixed
- **System monitor**: Claude Code sessions (claude-agent-sdk) now appear under "AI Tools" group — fixed two bugs: (1) external processes outside PPM's process tree were not collected, (2) `categorize()` extracted `cli.js` as basename instead of detecting `claude-agent-sdk` path pattern

## [0.13.65] - 2026-05-05

### Fixed
- **DOCX preview**: Fix mammoth.js conversion error — use `Buffer` instead of `arrayBuffer` for Node.js API

## [0.13.64] - 2026-05-05

### Added
- **DOCX file preview**: Open `.docx` files in the editor to see rendered HTML preview — powered by mammoth.js backend conversion with responsive styling for mobile

## [0.13.63] - 2026-05-05

### Added
- **Command palette filter chips**: Result type filtering via chips (files, DB tables, commands) in command palette
- **Persist SQL queries**: Database tab SQL editor content now survives page reloads — stored in tab metadata with automatic localStorage + server sync, fixing shared sessionStorage key bug

## [0.13.62] - 2026-05-05

### Added
- **Copy Full Path**: Context menus now include "Copy Full Path" option (absolute path) alongside "Copy Path" (relative) — available in file explorer, tab bar, and mobile nav

## [0.13.61] - 2026-05-05

### Fixed
- **Command palette multi-word search**: Typing space-separated words (e.g. "company parent") now matches files like `company.parent.entity.ts` and DB tables like `company_parents` — each word is matched independently instead of requiring exact substring

## [0.13.60] - 2026-05-05

### Fixed
- **Stale message replay after token refresh**: When OAuth token refresh triggered during a follow-up message, retry paths replayed the first message of the session instead of the current one — now tracks latest user message per streaming session

## [0.13.59] - 2026-05-04

### Added
- **PDF auto-reload**: PDF preview tab auto-reloads when file changes on disk via WebSocket file watcher — no more manual refresh while editing LaTeX/docs
- **Seamless blob URL swap**: `useBlobUrl` hook revokes old URL only after new one is ready, avoiding blank flash during refresh

### Fixed
- **PDF scroll preservation**: Switched from blob URL to direct server URL so `location.reload()` preserves browser PDF viewer scroll position. Auth middleware extended to accept `?token=` for `/files/raw` paths

## [0.13.55] - 2026-05-03

### Added
- **Chat draft auto-save**: Message input content is automatically saved per session and restored when switching tabs or reloading — no more lost drafts
- **Git Log panel**: New tab type accessible from Git Status panel showing commit history with ref badges, authored dates, and commit details
- **Git ref badge component**: Reusable ref badge with deterministic color hashing, sync/remote/tag/stash indicators

### Changed
- **Git Graph ref badges redesign**: Switched from solid-fill badges to border + tinted-bg style with dark-mode support; merged local+remote refs into single "synced" badge with cloud icon
- **Breadcrumb lazy-load fix**: Segment dropdown now loads ancestor directories top-down so deep files opened via search/quick-open resolve correctly

### Fixed
- **Draft cleanup on session delete**: Drafts are cleaned up when deleting individual sessions or bulk-clearing history; orphaned drafts are also pruned

## [0.13.54] - 2026-04-28

### Added
- **`--json` flag for all db CLI commands**: `ppm db list`, `tables`, `schema`, `data`, `query` now accept `--json` for structured JSON output — fixes AI agents failing on `ppm db list --json`

### Fixed
- **Misleading docs about `--json` support**: Skill docs claimed all listing commands support `--json`; updated to be accurate and added `--help` guidance

## [0.13.53] - 2026-04-28

### Fixed
- **Terminal rendering leaked chat events**: JSON messages with a `type` field (e.g. `session:unread_changed`, `phase_changed`, `thinking`) were written as raw text into xterm instead of being silently dropped — broadened the terminal WS message filter to reject all typed JSON, not just 4 known control types

## [0.13.52] - 2026-04-27

### Fixed
- **Gitignored directories missing from palette search**: Typing an exact path like `output/.../file.png` found nothing because gitignored directories were hard-skipped (no recursion). Now gitignored directories are walked and their files surfaced with `isIgnored` flag — large dirs like `node_modules`/`dist`/`build` are still hard-excluded by the glob pattern list

## [0.13.51] - 2026-04-27

### Fixed
- **Diff view covers other tabs**: Monaco DiffEditor sets `visibility: visible` on internal elements, overriding the wrapper's `visibility: hidden`. Switched inactive tab hiding to `display: none` which cannot be overridden by children
- **Disable production source maps**: Removed source maps from production build to reduce bundle size

## [0.13.50] - 2026-04-26

### Fixed
- **Terminal session persistence across reload**: Terminal tabs now reconnect to the same PTY session after page reload, preserving output history
- **Terminal WS bypass Vite proxy**: Dev mode connects terminal WebSocket directly to backend (port 8081), bypassing Vite's unreliable WS proxy
- **Duplicate buffer on reconnect**: Prevent React StrictMode from creating duplicate WebSocket connections that replay buffer twice
- **Fresh terminal on tab reopen**: Closing a terminal tab clears persisted session so reopening creates a new PTY instead of reconnecting to the old one

## [0.13.48] - 2026-04-26

### Added
- **Send terminal content to chat**: "Chat" button in terminal status bar and mobile toolbar sends selected text (or last command output) to the chat input as a removable attachment chip
- **Terminal attachment preview**: Click terminal attachment chip to expand/collapse inline code preview
- **Text content attachments**: `ChatAttachment` supports inline `textContent` field for text snippets (no server upload needed)

### Changed
- **Terminal buffer size**: Increased max output buffer from 10KB to 200KB for better scrollback
- **Terminal reconnect grace period**: Extended from 30s to 2min to survive page reloads

## [0.13.47] - 2026-04-26

### Added
- **Unread tint in session list panel**: Session rows on the main session list page now show background tint + bold text for unread sessions (same treatment as sidebar history bar)

### Fixed
- **Bell popover text invisible on light theme**: Session title text was inheriting tint color, now uses `text-foreground` for readability
- **Session titles missing in bell popover**: Added `last_known_title` column to `session_metadata` (migration v23), saved when incrementing unread. `getAllUnread()` uses `COALESCE(session_titles.title, last_known_title)` so SDK-generated titles display correctly
- **Project identification in bell popover**: Added colored dot matching project avatar color in group headers

## [0.13.46] - 2026-04-26

### Fixed
- **Chat crash on load**: `ReferenceError: Cannot access 'O' before initialization` — `topUnexpandedCompact` was used in `useCallback` dependency array before its `const` declaration (temporal dead zone). Moved declaration above the callback

## [0.13.45] - 2026-04-26

### Fixed
- **Debug: enable source maps** for production build to trace runtime errors with real file names

## [0.13.44] - 2026-04-25

### Fixed
- **PWA icon 404**: Manifest and service worker referenced `.png` icons but only `.svg` files existed, causing download errors. Updated icon refs to match actual SVG assets
- **Tab reload on project switch**: TabPool only rendered active project's tabs, causing all chat/terminal tabs to reload when switching projects. Now renders tabs from all visited projects via `projectGrids` for keep-alive

## [0.13.43] - 2026-04-25

### Changed
- **Chat infinite scroll**: Replaced manual "Load XX more messages" button with auto-loading IntersectionObserver sentinel. Scrolling up now seamlessly loads both in-memory paginated messages and pre-compact JSONL history without separate buttons. Includes 150ms debounce to prevent cascade triggers

## [0.13.42] - 2026-04-25

### Fixed
- **Tab reload on project switch**: Switching projects caused all chat/terminal tabs to reload and lose state. TabPool only rendered the active project's tabs, unmounting old ones. Now renders tabs from all visited projects via `projectGrids`, preserving component state across project switches

## [0.13.41] - 2026-04-25

### Fixed
- **Cross-project tab leak**: Tabs from other projects could appear in the current project's tab bar due to a race condition in `openTab` during fast project switching. Added defensive `projectId` filter in TabPool, TabBar, and MobileNav

## [0.13.40] - 2026-04-25

### Fixed
- **Scroll jank in all tabs**: `opacity: 0` on inactive tab wrappers created a separate GPU compositing layer per tab, degrading scroll performance. Switched to `visibility: hidden` which skips painting entirely

## [0.13.39] - 2026-04-25

### Fixed
- **Blank panel after split**: Splitting a tab caused the original panel's content to disappear. The `useEffect` cleanup in EditorPanel fired asynchronously after the new EditorPanel had already registered its slot, deregistering it again. Removed the redundant cleanup — callback ref already handles deregistration synchronously

## [0.13.38] - 2026-04-25

### Fixed
- **Closed tab ghost stays visible**: Closing a tab left its DOM wrapper orphaned in the panel slot (React's `removeChild` failed because the node was reparented). Added `useLayoutEffect` cleanup to move wrapper back to hidden container before React unmounts it

## [0.13.37] - 2026-04-25

### Added
- **Eruda mobile console**: Add optional Eruda debug console for mobile debugging — activated via `?eruda` URL query parameter. Loads on-demand, no impact on normal usage

## [0.13.36] - 2026-04-25

### Fixed
- **Mobile tab overlap**: Tabs from non-focused panels overlapped in the visible panel's slot because their wrappers stayed reparented from a previous render. Now moves orphaned wrappers back to the hidden container when their panel slot isn't mounted

## [0.13.35] - 2026-04-25

### Fixed
- **Infinite re-render loop crashes app (React #185)**: `NotificationBellPopover` used `useProjectStore` selector returning new object without `useShallow` — zustand's `Object.is` comparison always detected "change", triggering infinite re-renders. Added `useShallow` to match all other components

## [0.13.34] - 2026-04-25

### Fixed
- **Infinite re-render loop (React #185) from DOM patches**: v0.13.29 preemptive `parentNode` check in `removeChild`/`insertBefore` silently skipped DOM operations, leaving React's state inconsistent → infinite retry loop. Switched to try/catch that only swallows `NotFoundError`, preserving normal DOM behavior

## [0.13.33] - 2026-04-25

### Added
- **Notification bell in project bar**: Bell button with unread session count badge in sidebar footer. Popover lists unread sessions grouped by project with session titles — click to navigate directly
- **Session titles in notifications**: Backend `getAllUnread()` JOINs session titles, WS broadcasts include `sessionTitle` for display in bell popover

### Fixed
- **Web title unread count inflated**: `selectTotalUnread` was summing event counts instead of counting sessions — reading one session could subtract multiple from the `(N)` title badge. Now counts unique sessions

## [0.13.32] - 2026-04-25

### Fixed
- **Windows restart timeout with old supervisor**: `ppm restart` command file approach requires supervisor v0.13.31+. Old supervisors ignore unknown `restart` action. Added fallback: if server PID doesn't change within 5s, kill server process directly — supervisor auto-respawns it

## [0.13.31] - 2026-04-25

### Fixed
- **Windows restart fails with SIGUSR2 error**: `ppm restart` on Windows threw `TypeError [ERR_UNKNOWN_SIGNAL]: Unknown signal: SIGUSR2` — Unix signals don't exist on Windows. Now writes command file that supervisor polls every 1s (same mechanism as upgrade). Also fixed `ppm start` sending SIGUSR1/SIGUSR2 directly on Windows for resume/upgrade paths

## [0.13.30] - 2026-04-25

### Fixed
- **Session read 404**: `clearForSession` in notification store called `/api/chat/sessions/{id}/read` — missing project prefix. Now uses `/api/project/{name}/chat/sessions/{id}/read`
- **Workspace sync 404 for `__global__`**: Virtual `__global__` project is not a real server project. Skip workspace fetch/sync to avoid 404 noise

## [0.13.29] - 2026-04-25

### Fixed
- **removeChild crash persists despite error boundaries (v0.13.27-28)**: Error boundaries cannot catch this — the error occurs in React's commit-phase DOM operations before React can route it to any boundary. Browser extensions inject DOM nodes that desync React's virtual DOM. Patched `Node.prototype.removeChild` and `insertBefore` to silently skip mismatched nodes (standard React #11538 workaround)

## [0.13.28] - 2026-04-25

### Fixed
- **removeChild crash still occurs (v0.13.27 boundary too deep)**: Error boundary was wrapping `MarkdownContent` only — the `removeChild` error fires higher up during React's commit phase at the `MessageBubble` level. Moved boundary to wrap each `MessageBubble` in the message list, so individual messages degrade to plain text instead of crashing the entire app

## [0.13.27] - 2026-04-25

### Fixed
- **Chat UI crashes with "removeChild" error, preventing page load**: `rehype-raw` in MarkdownRenderer creates DOM nodes that desync with React's virtual DOM. Browser extensions modifying the DOM worsen the issue. Added error boundary around markdown rendering — falls back to plain text instead of crashing the entire app
- **Compact history expansion refactored**: Replaced manual "Load more" button with IntersectionObserver sentinel that auto-loads previous messages and expands compact history when scrolled near top

## [0.13.26] - 2026-04-25

### Changed
- **Connection dot → reload button**: Green/red status dot replaced with RefreshCw icon + small status dot overlay. Click spins the icon and reloads chat messages (+ reconnects WS if disconnected)

## [0.13.25] - 2026-04-25

### Fixed
- **UI freezes after compaction — requires reload to see continuation**: `compact_status: done` handler called `refetchMessages()` mid-stream, which replaced all messages with REST history (killing the in-progress streaming message), then reset `streamingContentRef`/`streamingEventsRef`. Next `flushMessages` cycle overwrote the last REST message with empty content, making the UI appear frozen while SDK continued in the background. Fix: removed mid-stream refetch — the turn-end `phase→idle` handler already calls refetch safely after streaming stops
- **Compact indicator shows "Thinking..." instead of "Compacting messages..."**: During compaction, `phase` is `"thinking"` so `isStreaming` is true — the streaming ThinkingIndicator rendered with generic "Thinking..." label. The compact-specific indicator (`!isStreaming && compactStatus`) was dead code during actual compaction since it required `!isStreaming`. Fix: pass `"Compacting messages..."` as `statusMessage` to the streaming indicator when `compactStatus === "compacting"`, removed the dead `!isStreaming` branch

## [0.13.23] - 2026-04-25

### Fixed
- **systemd "not our child" prevents auto-restart**: When upgrading from v0.13.20 (old Bun.spawn path), systemd loses track of the new supervisor and silently ignores Restart=always on exit. Supervisor now self-heals on startup — detects stale unit file, regenerates it, and restarts through systemd to get properly tracked

## [0.13.22] - 2026-04-25

### Fixed
- **Tab state lost on move/split**: Moving or splitting tabs caused full component remount, losing chat scroll, terminal buffer, editor cursor/undo. Now uses DOM reparenting (TabPool) — components mount once and physically move between panel slots without unmounting

## [0.13.21] - 2026-04-25

### Fixed
- **systemd kills PPM during self-replace upgrade**: selfReplace() spawned a new supervisor via Bun.spawn() that systemd couldn't track ("not our child"), leading to service death on daemon-reload. Now exits cleanly under systemd and lets Restart=always bring it back with updated code
- **Service not auto-restarting**: Changed systemd Restart=on-failure → Restart=always so PPM always recovers regardless of exit reason
- **Autostart tests kill production PPM**: integration tests overwrote the real ppm.service file with test config and triggered daemon-reload, killing the running server. Tests now skip when PPM service is already active

## [0.13.20] - 2026-04-25

### Fixed
- **Loading messages flash on mobile**: "Loading messages..." screen flashed after every AI response and on WS reconnect (e.g. phone screen off/on). Now uses stale-while-revalidate — keeps current messages visible during background refetch

## [0.13.19] - 2026-04-25

### Fixed
- **Windows upgrade no auto-restart**: `ppm upgrade` on Windows upgraded files but didn't restart the server — SIGUSR1 doesn't exist on Windows. Now writes command file that supervisor polls every 1s
- **Windows path traversal rejection**: File tree lazy-loading and zip downloads failed on Windows hosts — `assertWithinProject` hardcoded `/` separator instead of `path.sep`
- **Upload response backslash paths**: Upload endpoint returned `input\file.jpg` on Windows instead of `input/file.jpg`, breaking frontend path matching

## [0.13.17] - 2026-04-25

### Fixed
- **Swipe-to-dismiss stale closure**: Bottom sheet swipe gesture could fail to dismiss due to stale `dragY` state in touch end handler — now uses ref for reliable threshold check
- **No upload progress feedback**: Dragging files into the file tree showed no visual feedback — now shows toast with loading spinner, success/error result
- **Duplicate Loader2 import**: Consolidated duplicate lucide-react import in file-tree.tsx

## [0.13.16] - 2026-04-25

### Added
- **File tree explorer overhaul**: VS Code-style file explorer with git decorations, inline rename/create, drag-to-move, cut/copy/paste, collapse all, keyboard navigation (arrow keys, Enter, F2, Delete), multi-selection (Ctrl+Click, Shift+Click), compact folders, reveal active file
- **File copy API**: `POST /files/copy` endpoint for copying files/folders within a project
- **File icon map**: 40+ file type icons with color coding in the explorer tree
- **Adaptive context menu**: Unified component (`adaptive-context-menu.tsx`) — right-click menu on desktop, long-press bottom sheet on mobile. Drop-in replacement for radix ContextMenu
- **Reusable bottom sheet**: Shared `BottomSheet` component with swipe-to-dismiss gesture, used by context menus, project selector, and mobile nav action sheets
- **Mobile detection hook**: Centralized `useIsMobile()` hook for reactive breakpoint checks

### Changed
- **Project bottom sheet**: Migrated to shared `BottomSheet` component with swipe-to-dismiss
- **Mobile nav action sheets**: Migrated to shared `BottomSheet` component with swipe-to-dismiss
- **File tree modularized**: Split into tree-node, context menu, inline input, keyboard nav, file upload drag, and file icon map modules

### Fixed
- **Double context menu on mobile**: Nested radix ContextMenus caused two menus to open on long-press — resolved by adaptive component with stopPropagation
- **File opens during long-press**: Click event suppressed after long-press context menu trigger on mobile
- **Git folder decorations broken**: `isDir` variable used before declaration in tree-node git status selector
- **Missing useState import**: `useState` removed from file-tree.tsx imports but still used — restored
- **Global clipboard shortcuts**: Ctrl+X/C/V was intercepting all keyboard events globally — scoped to file tree container focus

## [0.13.15] - 2026-04-24

### Fixed
- **File compare with absolute paths**: Comparing files outside the project (e.g. `/tmp/`) no longer fails with "Path traversal not allowed" — absolute paths now use `readSystemFile` instead of project-scoped read

## [0.13.14] - 2026-04-24

### Fixed
- **DB CLI run multi-statement**: PostgreSQL `ppm db run` now splits SQL into individual statements and executes within `sql.begin()` transaction. Handles strings, comments, dollar-quoting. Strips user-supplied `BEGIN`/`COMMIT`/`ROLLBACK` to avoid conflicts with managed transaction

## [0.13.13] - 2026-04-24

### Added
- **DB CLI run command**: `ppm db run <name> <file.sql>` executes SQL files against saved connections. Supports multi-statement files and transactions (`BEGIN...COMMIT`). Respects readonly flag. Works with both SQLite (`db.exec()`) and PostgreSQL

## [0.13.12] - 2026-04-24

### Fixed
- **CLI project add/remove missing config**: `configService.load()` now called before project operations in CLI context to ensure SQLite config is loaded
- **Project sync data loss on SIGKILL**: `syncProjectsToDb` wrapped in transaction — DELETE + INSERT are atomic, preventing wiped project list on forced kill
- **Supervisor stale device name**: `device_name` is now read directly from SQLite instead of in-memory `configService` cache, which was never updated when server process wrote changes

## [0.13.11] - 2026-04-24

### Fixed
- **Chat input lag on text selection**: Shift+arrow, Ctrl+A, Ctrl+C keystrokes in textarea no longer run through 21+ global keybinding checks — early return guard skips all but save-prevent (Mod+S) when focus is inside text inputs
- **Chat input re-renders from file store**: MessageInput now uses imperative Zustand subscribe() instead of hook selectors, preventing re-renders on file index updates
- **Inline lambda breaking MessageInput memo**: Stabilized `onExternalPathsConsumed` callback with useCallback in ChatTab
- **Streaming re-renders blocking main thread**: Replaced requestAnimationFrame (~16ms/60fps) with setTimeout(100ms) throttle and wrapped setMessages in startTransition for low-priority rendering

## [0.13.9] - 2026-04-23

### Added
- **Inline SQL result panel**: Run button in .sql files now executes queries inline, showing results in a bottom panel with DataGrid (supports eye icon preview, export, etc.). "Open in Tab" button opens full DB Viewer for advanced use
- **Resizable preview panels**: Both DataGrid cell/row preview and SQL result panels now have drag-to-resize handles (min 80px)

## [0.13.8] - 2026-04-23

### Added
- **DB viewer inline preview panel**: Eye icon opens a Monaco editor preview panel at the bottom of the data grid with syntax highlighting, beautify (JSON/XML), and word wrap toggles. "Open in Tab" button creates uniquely-named tabs (e.g. `Row #42 — users`) for side-by-side comparison

### Fixed
- **DB viewer duplicate "Untitled" tabs**: Cell/row viewer tabs now have unique IDs via `viewerKey` metadata in `deriveTabId`, allowing multiple viewer tabs to coexist
- **Inline content tab title override**: Code editor no longer overrides caller-set titles for inline content tabs to "Untitled"
- **Tab hover tooltip**: Tab bar now shows full title on hover for truncated tab names

## [0.13.7] - 2026-04-23

### Added
- **Mobile code editor toolbar**: Bottom toolbar on touch devices with paste, undo/redo, tab and 18 symbol keys (brackets, quotes, operators). Matches terminal toolbar pattern. Paste uses Clipboard API on HTTPS, textarea fallback on HTTP. Visual viewport tracking keeps toolbar above mobile keyboard

## [0.13.6] - 2026-04-22

### Added
- **Mobile tab tag left-edge bar + amber streaming icon**: Tab tag indicator mirrors desktop left-edge bar style on mobile. Streaming icon uses amber color for consistency with favicon streaming indicator

### Fixed
- **Fork fails on compacted sessions ("Message not found")**: After SDK compaction, old message UUIDs are purged from session JSONL. Forking at a pre-compaction message threw 500. Now catches the error and falls back to a fresh session — user's message is still pre-filled in the new tab

## [0.13.5] - 2026-04-22

### Fixed
- **Tunnel URL changes shortly after upgrade (WSL/systemd)**: Adopted tunnel was dying ~10-15s after old supervisor exited during self-replace upgrade, forcing a tunnel respawn with a new trycloudflare URL. Root cause: `Bun.spawn(..., { stderr: "pipe" })` tied cloudflared's stderr to a pipe held by the *old* supervisor; when that supervisor exited, the pipe's read-end closed and cloudflared received `SIGPIPE` on its next periodic log write (typical cadence ~10-15s). `systemd-run --scope` wrapping did NOT protect against this because `--scope` inherits stdio from the invoker. Fix: redirect cloudflared stderr to `~/.ppm/cloudflared.log` (file fd, not pipe). URL extraction polls the file instead of reading the pipe stream. Tunnel now survives parent exit cleanly — adopted URL persists across upgrades

## [0.13.4] - 2026-04-22

### Fixed
- **Expand compact duplicated post-compact messages + scrollbar jumped**: Claude's compact summary references the CURRENT session JSONL (pre+summary+post in one file), so parsing the whole file and prepending re-inserted the compact marker and every post-compact message. Frontend now sends the compact message's raw uuid as `&before=<uuid>`; `parseJsonlTranscript` stops at that line (exclusive) so only pre-compact messages return. For nested expansions, the `pc-{hash}-` prefix is stripped before sending so the recursive boundary resolves correctly. Also added a manual scroll anchor — `ScrollAnchorBridge` captures `scrollTop`+`scrollHeight` before the prepend and restores `scrollTop + (newHeight - oldHeight)` after the commit (skipped when user is at bottom so `use-stick-to-bottom` retains control). Replaces the CSS `overflow-anchor: auto` fallback which was unreliable on large prepends
- **Command palette: `.git` files leaked into results + `.env` was missing**: Two compounding bugs. (1) Glob regex treated `**/X` as requiring at least one parent segment, so hardcoded `**/.git` exclude silently failed at repo root — users searching for e.g. `refs` got flooded with `.git/refs/heads/...` entries. (2) Gitignore logic hard-excluded all ignored paths, so `.env` never reached the index. Fix:
  - `globPatternToRegex`: detect `**/` prefix, emit `(^|.*/)X(/|$)` so root-level matches work
  - `walkForIndex`: soft-exclude gitignored FILES (surface with `isIgnored: true` flag), hard-exclude gitignored DIRECTORIES (skip recursion to avoid walking huge dirs)
  - Palette: render `isIgnored` entries with `opacity-60` + tooltip so `.env` shows up visibly-muted, distinguishable from tracked files
  - Tests updated — previously asserted the buggy behavior as correct

## [0.13.3] - 2026-04-22

### Added
- **File Compare** — Side-by-side diff viewer for comparing two files or file versions
  - Four ways to trigger: (1) tab context menu "Select for Compare" / "Compare with Selected", (2) file tree context menu (same), (3) command palette "Compare Files...", (4) keyboard shortcut `Mod+Alt+D`
  - Reuses existing `DiffViewer` component + `/files/compare` API endpoint
  - Supports dirty buffer content: unsaved editor changes captured at select-time
  - New zustand store `useCompareStore` persists selection across reload (strips dirty content >500KB)
  - Auto-clears selection on project switch
  - New keybinding action `compare-files` with customizable default `Mod+Alt+D`

### Changed
- **Tab tag indicator moved to left-edge bar (VS Code style)**: Previously, tag colored the chat icon directly — caused false positives where untagged active tabs looked tagged (inherited `text-primary` blue). Now tag renders as a floating `2px × 60%-height` rounded-right bar at `left-0` of the tab wrapper. Zero layout shift (absolute positioned), no conflict with `border-b-2` active indicator. Icon color reverts to normal active/inactive states
- **Streaming icon + typing dots now amber** (matches favicon streaming color `#f59e0b`) so the "in process" signal is consistent across tab icon and browser favicon. Applied via `text-amber-500` on icon wrapper during `isStreaming`; dots inherit via `bg-current`

### Fixed
- **Compact indicator stuck after turn ends**: `compactStatus="compacting"` was only cleared by a matching `compact_boundary` from the SDK. SDK can emit `status: compacting` without a subsequent boundary (turn finishes first, stream tears down, or compaction is deferred), so the indicator stayed on the UI even after the session returned to idle. Fix:
  - Server persists `compactStatus` on `SessionEntry` and force-clears + broadcasts `compact_status: done` on turn `done` and in the consumer `finally` block (covers errors, closes, deferred compaction)
  - `session_state` payload now carries `compactStatus` on connect / reconnect / `ready`, so late-joining clients see authoritative state instead of stale/missing updates
  - Client clears `compactStatus` on `phase_changed → idle` as a belt-and-braces guard and honors `state.compactStatus` in `session_state`
  - Debug logs added under `[chat] session=<id> compact_status=…` for each transition (set / boundary / cleared-on-done / cleared-on-teardown) to make regressions easy to diagnose

## [0.13.2] - 2026-04-21

### Changed
- **Chat tab badges redesign** — reduced visual noise from 3 separate indicators to integrated icon states:
  - **Tag**: removed left-side color dot, now colors the chat icon itself. Untagged tabs force neutral gray (`text-text-secondary`) regardless of active state, so they don't get confused with blue-tagged tabs when active (`text-primary` was leaking into icon)
  - **Streaming**: replaced top-right pulsing green dot with **Messenger-style typing dots** bouncing inside the chat bubble icon (3× `size-[2px]` circles using `bg-current` + staggered `animationDelay`). Added `tabTypingBounce` keyframe (1.5px translate, 1s loop) to `globals.css` with `prefers-reduced-motion` fallback
  - **Notification**: unchanged — still top-right colored dot when unread and tab inactive
- **Favicon streaming indicator** — replaced blue/amber flash with **typing dots animation** on amber background (`#f59e0b`, high-attention) for better peripheral visibility. Pre-encodes 4 frames (3 active positions + 1 rest frame — rest frame makes cycle boundary perceptible so all 3 dots appear to bounce equally) cycled every 300ms. `setFavicon()` signature changed: second arg is now `streamingFrame: number | null` (null = idle) instead of `isStreamingAlt: boolean`. Exports `STREAM_FRAME_COUNT` for DRY cycling in `useNotificationBadge`

## [0.13.1] - 2026-04-21

### Fixed
- **WSL/Linux upgrade killed entire PPM stack (100% repro)**: Under `systemd` with `Type=simple`, the old supervisor's `process.exit(0)` at the end of `selfReplace()` triggered `KillMode=mixed` cgroup cleanup that SIGKILLed the freshly-spawned new supervisor along with server + cloudflared. Root cause: `Bun.spawn + unref()` does not escape the unit cgroup. Fix combines two changes:
  - **Type=notify + MAINPID handoff**: Generated systemd unit now uses `Type=notify` / `NotifyAccess=all`. New supervisor sends `READY=1` via `sd_notify` on startup; during `selfReplace()`, old supervisor sends `MAINPID=<new_pid>` so systemd re-tracks the new supervisor as MainPID *before* the old one exits — cgroup is preserved instead of torn down
  - **Tunnel in transient systemd scope**: `spawnTunnel()` now wraps `cloudflared` in `systemd-run --user --scope --quiet --collect` when running under systemd, hoisting the tunnel into its own cgroup so the trycloudflare URL survives ppm.service restarts (even the worst-case one). Preserves `adoptTunnel()` domain continuity across upgrades
  - **Auto-migration**: `ppm start` detects stale unit files missing `Type=notify` and regenerates them silently; user runs one `systemctl --user restart ppm.service` after first upgrade to pick up the new unit

### Added
- **`src/services/sd-notify.ts`**: Thin wrapper around `systemd-notify` binary for `READY=1` / `MAINPID=` messages. No-op when `NOTIFY_SOCKET` is unset (non-systemd)
- **`isAutoStartUnitStale()` helper**: Detects outdated systemd unit files so `ppm start` can regenerate them inline

## [0.13.0] - 2026-04-21

### Added
- **`ppm export skill`**: Install a Claude Code skill at `~/.claude/skills/ppm/` so external AI agents can control PPM via its CLI, HTTP API, and SQLite config DB. Flags: `--install`, `--scope user|project`, `--output <dir>`, `--format claude-code`. Generates `SKILL.md` + `references/{cli-reference,http-api,db-schema,common-tasks}.md`. CLI/HTTP references are auto-generated at build time by walking the Commander tree and scanning Hono route files. DB schema is generated at install time from the user's `~/.ppm/ppm.db` (opened readonly). Re-install is safe: existing files are renamed to `<name>.bak-<YYYYMMDDHHmm>` before overwrite. Preview mode (no `--install`/`--output`) writes the merged `SKILL.md` to stdout.
- **`buildProgram()` export in `src/index.ts`**: Module now exports the assembled Commander tree without parsing argv, enabling build-time introspection for auto-generated docs. Runtime behavior preserved via `import.meta.main` guard.

### Changed
- **Generator rename**: `scripts/generate-ppm-guide.ts` → `scripts/generate-ppm-skill.ts` (plus `scripts/lib/` modules). Output moved from `assets/skills/ppm-guide/` → `assets/skills/ppm/`. `npm` scripts: `generate:guide` → `generate:skill`; `prepublishOnly` updated.

## [0.12.12] - 2026-04-21

### Fixed
- **Login broken when using `--share` without profile**: The `--share` flag was positionally parsed as a DB profile name in both supervisor and server child, causing them to read `ppm.--share.db` (with a random auto-generated token) instead of `ppm.db`. Users saw perpetual "Unauthorized" on login despite entering the correct token

### Added
- **Expand compacted conversation**: When Claude compacts context and references a JSONL transcript (`read the full transcript at: ...`), the chat now shows a "Load previous conversation" button. Clicking fetches pre-compact messages via `GET /chat/pre-compact-messages?jsonlPath=...` and **prepends them into the main message list above the compact card** (natural Messenger-style UX) — scroll up to view history, and nested compact summaries in loaded history show their own button for recursive expansion. Expansions are ephemeral (reset on session switch). Extracted shared JSONL parsing into `src/services/jsonl-transcript-parser.ts`. Path validated strictly under `~/.claude/` (symlink-resolved realpath) with a 50MB size guard
- **Full-content diff endpoint**: `GET /git/file-full-diff?file=&ref=` returns original (ref) and modified (working tree) file contents for Monaco DiffEditor

## [0.12.11] - 2026-04-21

### Fixed
- **Upgrade wiped user config back to defaults**: `configService.importFromYaml()` unconditionally overwrote SQLite config keys with `{...DEFAULT_CONFIG, ...yaml}` on every `load()` call. The upgrade path via supervisor `selfReplace()` re-ran the saved `originalArgv` — which contained `-c <yaml>` baked into systemd/launchd `ExecStart` — re-triggering the overwrite and resetting user config to defaults + stale YAML contents

### Removed
- **Legacy YAML config support**: Fully migrated to SQLite; removed `-c/--config <path>` CLI flag (from `start`, `restart`, `open`, `autostart enable`), YAML import/migration code, `configPath` in autostart ExecStart, and `__serve__`/`__supervise__` positional config slot. `js-yaml` dep retained (skill frontmatter only)

## [0.12.10] - 2026-04-21

### Fixed
- **Auth retry stuck across turns**: `authRetried` was a per-session boolean, so the second 401 in any subsequent turn skipped token refresh and the stream hung. Replaced with per-turn counter (`authRetryCount`, max 2) that resets on each successful turn, so every turn gets a fresh refresh budget
- **Multi-attempt auth recovery**: Centralized auth-error recovery in `recoverFromAuthError` — attempt 1 refreshes the current account's OAuth token, attempt 2 switches to a different active account, only then surfaces an error. All three 401 detection paths (`api_retry`, assistant text, result) share this logic
- **api_retry 401 stall**: When no recovery path remains, break immediately instead of falling through to SDK's internal 10x retry (which wasted ~5 minutes before surfacing the error)

## [0.12.9] - 2026-04-21

### Fixed
- **Synthetic auth error leaking into history**: Filter SDK-persisted error messages (`isApiErrorMessage: true`, `error` field, or `model: "<synthetic>"` with auth/rate-limit text) when loading session history — raw "Failed to authenticate. API Error: 401 …" no longer shows up as an assistant bubble after reload

## [0.12.8] - 2026-04-21

### Changed
- **Bash tool header**: Show `description` in the tool card summary instead of the raw command — command still visible in the expanded details

### Fixed
- **TypeScript errors**: Add `session_migrated` variant to `ChatEvent`, replace out-of-scope `writeLog` in server bootstrap with `console.warn`, guard `split("-")[0]` in semver compare, relax `token` to optional in Jira store `saveConfig`, and fix `@/types/project` imports in file-store helpers (alias resolves to `src/web/*`)

## [0.12.7] - 2026-04-21

### Fixed
- **Code block scrollbar overlapping text**: Reserve bottom gutter on markdown `<pre>` blocks so overlay-style horizontal scrollbars no longer cover the last line
- **Code block theme mismatch**: Highlight.js syntax theme now swaps with light/dark mode (github light / github-dark-dimmed) — removed forced-dark `pre` override in light mode

## [0.12.6] - 2026-04-20

### Fixed
- **CLI db commands hang (postgres)**: Close postgres connection pool after CLI operations — cached pool's 5min idle timer was keeping the process alive
- **CLI db commands hang (sqlite)**: Same issue — close sqlite cached connections after CLI operations

## [0.12.5] - 2026-04-20

### Fixed
- **CLI db commands hang**: Close postgres connection pool after CLI operations (`db test`, `db tables`, `db schema`, `db data`, `db query`) — cached pool's 5min idle timer was keeping the process alive

## [0.12.4] - 2026-04-20

### Fixed
- **Auth retry content leak**: Reset streaming state (`lastPartialText`, `assistantContent`) on retry — prevents stale error text from suppressing retry response
- **Error text not cleared on retry**: Frontend now clears previous streaming events on `account_retry`, removing "Failed to authenticate" text before showing retry response

## [0.12.3] - 2026-04-20

### Added
- **Claude Opus 4.7 model support**: Add `claude-opus-4-7` as available model across SDK provider, CLI init, proxy test UI, and config validation (coexists with Opus 4.6)

## [0.12.2] - 2026-04-20

### Fixed
- **Quota exhaustion auto-retry**: Detect "You've hit your limit" SDK message as rate limit — triggers account rotation and retry instead of showing raw error
- **False success on error results**: `onSuccess()` no longer called when SDK result has error subtype, preventing failed accounts from staying active
- **Assistant text quota detection**: Detect quota limit messages in assistant text content (not just error field), covering all SDK delivery paths

## [0.12.1] - 2026-04-20

### Added
- **Tab bar tag support**: Color dot and right-click "Set Tag" context menu on chat tabs in the tab bar

## [0.12.0] - 2026-04-20

### Added
- **Session tagging**: Per-project tags (Todo, In Progress, Review, Done) with color-coded dots on session rows
- **Tag management UI**: Create, edit, delete, reorder tags in project settings; set default tag for new sessions
- **Tag filter chips**: Filter sessions by tag across History panel, ChatWelcome, and EditorPanel landing
- **Context menu on sessions**: Right-click (or long-press mobile) for Pin, Rename, Set Tag, Delete — available in all session lists
- **Keyboard shortcuts**: Press 1-9 in History panel to quick-assign tags to active session
- **Bulk tag endpoint**: PATCH /chat/sessions/bulk-tag for multi-session tagging (max 100)
- **Tag CRUD API**: Full REST endpoints under /projects/:path/tags with cross-project authorization
- **Auto-tag new sessions**: Sessions auto-get project's default tag on creation

### Fixed
- **Tag persistence**: setSessionTag now uses UPSERT so tags persist for sessions discovered from JSONL (missing session_metadata rows)
- **Route ordering**: Literal routes (default-tag, bulk-tag, reset) registered before parameterized /:id routes to prevent Hono mismatch
- **Tag count accuracy**: Counts refetched from API after tag changes instead of fragile client-side optimistic updates

## [0.11.18] - 2026-04-20

### Fixed
- **Tunnel domain loss on upgrade**: Supervisor startup was wiping tunnelPid/shareUrl from status.json before adoptTunnel() could read them; now preserves tunnel info when previous state is "upgrading"

## [0.11.17] - 2026-04-20

### Fixed
- **DB viewer column jump**: Remove smooth scroll animation for instant column navigation
- **DB connection error display**: Show actual connection errors (e.g. "Connection timed out", "connect ECONNREFUSED") instead of generic "No tables cached"
- **DB route timeout**: Add 15s timeout to database routes to prevent proxy 502 on unreachable hosts
- **API client JSON parsing**: Handle empty/broken proxy responses gracefully instead of cryptic JSON parse errors

### Improved
- **Connection import**: Auto-refresh table cache for newly imported connections

## [0.11.16] - 2026-04-20

### Fixed
- **Tool card text selection**: Add `select-text` to expanded tool card content so users can select/copy file paths, bash output, and other tool details in chat

## [0.11.15] - 2026-04-20

### Fixed
- **Slash command display in chat**: Parse `<command-message>/<command-name>/<command-args>` XML tags and render as styled chip instead of raw text
- **Extension tab auto-reopen**: Track recently closed extension viewTypes to prevent auto-reopen when extension sends `webview:create` after user intentionally closed the tab

## [0.11.14] - 2026-04-20

### Fixed
- **External file preview (image/PDF/video/audio)**: Files opened from filesystem search (e.g. `/tmp/`) now load correctly — `useBlobUrl` routes absolute paths through `/api/fs/raw` instead of project-scoped endpoint that returned 403

## [0.11.13] - 2026-04-20

### Fixed
- **Slash command search flicker**: Move fuzzy search from server-side to client-side — eliminates 200ms flicker caused by debounced API calls replacing instant client filter results

## [0.11.12] - 2026-04-20

### Fixed
- **Command palette search ranking**: Replace boolean fuzzy filter with 6-tier scoring — exact filename matches now rank first instead of last

## [0.11.11] - 2026-04-20

### Added
- **Real-time bash output streaming**: Chat displays live incremental bash output during tool execution via WebSocket, with cross-platform support (Linux/macOS)

### Fixed
- **Supervisor port-race during upgrade**: SIGKILL + process group kill + port-availability polling replaces unreliable 500ms sleep; server startup retries port check 4x before exit

## [0.11.10] - 2026-04-19

### Added
- **File type icons**: Explorer tree now shows distinct icons for 50+ file extensions — images, videos, audio, databases, archives, spreadsheets, and language-specific code icons with color coding

## [0.11.9] - 2026-04-19

### Added
- **Streaming favicon indicator**: Favicon alternates between blue and amber when any chat tab is streaming an AI response; notification badge preserved during animation
- **Streaming tab icon indicator**: Chat tabs show a pulsing emerald dot on the icon while streaming, replacing the static notification badge during active streams

## [0.11.8] - 2026-04-19

### Fixed
- **Supervisor shutdown timeout**: Use SIGKILL for child processes instead of SIGTERM — prevents 90s systemd timeout caused by orphaned grandchildren (Claude SDK subprocesses)
- **Supervisor signal handler**: Add 5s force-exit safety net if `process.exit(0)` doesn't terminate
- **Tunnel retry overflow**: URL extraction failure path now respects MAX_RESTARTS and resets counter after stable window (previously retried infinitely)

### Improved
- **Supervisor logging**: All supervisor logs now write to stderr so `journalctl` captures full lifecycle events
- **Tunnel exit logging**: Log exit code and signal when tunnel process dies for easier debugging
- **systemd service hardening**: Add `TimeoutStopSec=10` and `KillMode=mixed` to generated service unit

## [0.11.7] - 2026-04-19

### Added
- **Video preview**: Open video files (mp4, webm, mov, ogg, avi, mkv) in editor tabs with native playback controls
- **Audio preview**: Open audio files (mp3, wav, flac, aac, m4a, wma) in editor tabs with native audio controls

### Refactored
- Extract ImagePreview, PdfPreview into separate files with shared `useBlobUrl` hook (DRY)

## [0.11.6] - 2026-04-19

### Added
- **Real-time editor reload**: Editor tabs auto-reload when files change on disk (external edits, AI chat, drag-drop upload) via `fs.watch` + WebSocket; skips reload if unsaved changes exist
- **Real-time file tree refresh**: Explorer sidebar auto-refreshes on file system changes instead of only on window focus

## [0.11.5] - 2026-04-19

### Fixed
- **Silent message loss on fast streaming**: Race condition where assistant response was never rendered — `done` event cancelled pending rAF before content flushed to React state; now creates assistant message from accumulated refs when no flushed message exists
- **Upload auto-expand**: File explorer now auto-expands the target folder after drag-and-drop upload so newly uploaded files are immediately visible

## [0.11.4] - 2026-04-19

### Fixed
- **AskUserQuestion re-prompting on reconnect**: Replaying turn_events no longer re-triggers already-answered AskUserQuestion dialogs; server enriches answered approvals with response data, client skips stale setPendingApproval during replay
- **Missing user messages on reconnect**: User messages for in-progress turns were lost during WS reconnect; server now includes the current turn's user message in turn_events payload, client uses targeted truncation instead of dropping completed history

## [0.11.3] - 2026-04-19

### Added
- **Drag-and-drop file upload**: Drag files from OS file manager into explorer sidebar to upload; drop on folder targets that folder, drop on blank area targets project root
- **Upload limits**: 50MB per file, 20 files per drop, path traversal protection

## [0.11.2] - 2026-04-19

### Fixed
- **Token refresh on 401**: Force actual OAuth refresh when API returns 401, even if token appears fresh by expiry timestamp — fixes intermittent "Token refreshed" message that didn't actually refresh

## [0.11.1] - 2026-04-19

### Added
- **Explorer toolbar**: New File, New Folder, and Refresh buttons always visible at top of file explorer
- **Blank-area context menu**: Right-click anywhere in empty explorer space to create files/folders or refresh

## [0.11.0] - 2026-04-19

### Added
- **Jira Debug Sessions**: New debug session service replaces bot_task flow — enqueue, resume, cancel debug sessions for Jira results with SDK integration and WS streaming
- **Jira sidebar panel**: Dedicated Jira tab in sidebar (desktop) and mobile drawer with unread badge, ticket cards, watcher form, filter builder, and debug prompt dialog
- **Jira unread tracking**: `read_at` column on results, unread count API, badge on sidebar tab
- **Jira test JQL endpoint**: `POST /watchers/test-jql` to validate JQL queries against live Jira
- **Jira baseline poll**: First auto-poll sets `last_polled_at` without inserting results, preventing flood of old tickets
- **File browser: New Folder**: Create folders with `git init` directly from FileBrowserPicker via `POST /api/fs/mkdir`
- **File browser: Delete Folder**: Remove folders from FileBrowserPicker via `DELETE /api/fs/rmdir` with confirmation
- **WS broadcast helpers**: `broadcastGlobalEvent()` and `forwardEventToSession()` for background processes to stream events to frontend
- **Jira WS events**: Global `jira:*` events dispatched via `window.dispatchEvent` for real-time UI updates
- **Drag files to chat**: Drag files from explorer directly into chat input

### Fixed
- **Extension first-load failure**: Broken WS proxy caused extensions to fail on initial load
- **Git graph SVG alignment drift**: Fixed mobile detail panel and alignment issues
- **Copy button drift on scroll**: Prevented copy button from drifting on horizontal scroll in code blocks
- **Jira config form sync**: Form state now syncs when existing config loads asynchronously
- **Jira search API migration**: Migrated to `/search/jql` API with correct params, fallback to classic endpoint
- **Jira filter display names**: Show display names instead of account IDs in filter chips
- **Bot task FK errors**: Gracefully handle FK errors during Jira poll instead of crashing entire poll
- **Soft-deleted result resurrection**: `insertResult` now resurrects soft-deleted duplicates instead of silently skipping

### Changed
- **Jira settings → sidebar toggle**: Jira moved from settings category to a toggle switch + dedicated sidebar tab
- **DB migration v19**: Added `read_at`, `triggered_by` columns; index for unread count; cleanup stale running results
- **Watcher poll source tracking**: `pollWatcher()` now accepts `source` param (`auto`/`manual`) for triggered_by tracking

## [0.10.5] - 2026-04-16

### Fixed
- **Stale status.json after supervisor restart**: `ppm status` showed dead PIDs when supervisor restarted on a different port. Supervisor startup now does a full write (not patch) to clear stale data from previous runs. `updateStatus()` logs errors instead of silently swallowing them.
- **Auth token for extensions**: Extensions (git-graph) and frontend components now include Bearer auth token in all fetch() calls to PPM API, fixing 401 errors when auth is enabled.
- **WS message queuing**: `WsClient.send()` queues messages during reconnection instead of dropping them.

### Improved
- **Git-graph touch layout**: Uses `pointer: coarse` media query instead of `max-width: 768px` for more accurate touch device detection with compact row sizing.

## [0.10.4] - 2026-04-16

### Fixed
- **Restore markdown rendering during streaming**: Reverted plain-text bypass that prevented markdown (tables, headers, code blocks) from rendering while assistant is streaming. Full `MarkdownRenderer` now runs during streaming again.

## [0.10.3] - 2026-04-16

### Performance
- **CSS `field-sizing: content` for native textarea auto-resize**: Use browser-native auto-sizing instead of JavaScript `scrollHeight` reads. Eliminates forced synchronous layout reflow on every keystroke. JS resize kept as fallback for browsers without `field-sizing` support (Safari 18.2+, Chrome 123+).
- **CSS `contain: strict` on message list**: Prevents textarea resize from triggering layout recalculation of the entire message list DOM tree. Browser can skip message layout when only the input area changes.

## [0.10.2] - 2026-04-16

### Performance
- **Uncontrolled textarea for chat input**: Converted chat input from React controlled (`value={state}`) to uncontrolled (`defaultValue` + ref). Eliminates React re-render on every keystroke — browser handles text input natively. Fixes input lag on Chromium-based browsers (Coc Coc) on iPad where React's `textarea.value` re-assignment caused jank. Safari was unaffected because WebKit optimizes same-value assignments.
- **Picker state callback deduplication**: Track slash/file picker open state in refs; only call parent `onSlashStateChange`/`onFileStateChange` when state actually transitions. Previously called on every keystroke even when pickers were already closed.

## [0.10.1] - 2026-04-16

### Performance
- **Plain text during streaming**: Bypass heavy `MarkdownRenderer` (6 plugins: remarkGfm, remarkMath, remarkBreaks, rehypeRaw, rehypeKatex, rehypeHighlight) during active streaming. Renders plain text with `whitespace-pre-wrap` while tokens arrive, then switches to full markdown once streaming ends. Eliminates the dominant per-frame cost on iPad/mobile.

## [0.10.0] - 2026-04-16

### Performance
- **Pre-parsed keybinding combos**: Cache `ParsedCombo` objects on store load/override instead of calling `parseCombo()` on every keydown. Eliminates 21+ object allocations per keystroke. Extension keybindings also cached.
- **rAF-debounced textarea auto-resize**: Batch height recalculation via `requestAnimationFrame` instead of forcing synchronous layout reflow on every keystroke. Significant improvement on mobile/tablet.
- **Early-exit picker state updates**: Skip regex matching and parent callbacks in `updatePickerState` when text has no `/` or `@` characters. Avoids unnecessary work on most keystrokes.
- **CSS `select-none` on chat chrome**: Non-text elements (tool cards, buttons, icons, badges) marked `select-none`; only actual message text is selectable. Reduces browser selection computation cost on Cmd+A.

## [0.9.98] - 2026-04-15

### Fixed
- **Auto-start service crash recovery**: `ppm start` now starts via systemd/launchd when autostart was previously enabled, giving OS-level crash recovery (Restart=on-failure). Changed systemd from `Restart=always` to `Restart=on-failure` so `ppm stop` works cleanly.
- **`ppm stop` vs service manager conflict**: `ppm stop --all` and hard-stop now stop the system service first (systemctl stop / launchctl bootout) before killing processes, preventing the service manager from immediately restarting the supervisor.
- **Auto-enable autostart on first `ppm start`**: Server auto-registers with systemd/launchd after successful startup (with `skipStart` so it doesn't double-spawn).

### Performance
- **Chat input lag during streaming**: Extracted inline `onSend` and `onSlashItemsLoaded` callbacks into stable `useCallback` refs in ChatTab, so `memo(MessageInput)` correctly skips re-renders during streaming token updates.
- **Streaming render throttle**: `syncMessages` now batches rapid WS events via `requestAnimationFrame` instead of triggering a React render on every token. Reduces re-renders from hundreds/sec to ~60fps max.

## [0.9.97] - 2026-04-15

### Fixed
- **Git Graph duplicate stash entries**: Same stash appeared twice — once as `refs/stash` from `git log --all` and once as `stash@{0}` from `git stash list`. Excluded `refs/stash` from log query since stashes have dedicated rendering.

## [0.9.96] - 2026-04-15

### Fixed
- **Git Graph infinite reload loop on project switch**: Extension dispose→recreate during project switch briefly set panel to undefined, triggering reload-recovery effect which dispatched the command again — infinite loop. Fixed by checking `prevProjectRef` before dispatch.

## [0.9.95] - 2026-04-15

### Fixed
- **Extension webview infinite error toasts**: Removed retry loop that dispatched `ext:command:execute` every 2s with no limit, causing infinite error toasts when extension failed to activate. Now dispatches once — user closes and reopens tab to retry. Load timeout reduced from 10s to 5s.

## [0.9.94] - 2026-04-15

### Performance
- **Zustand useShallow**: Added shallow selectors to 17 store consumers to prevent unnecessary re-renders on unrelated state changes
- **React.memo**: Wrapped 11 heavy components (CodeEditor, MessageBubble, ProjectBar, TerminalTab, PanelLayout, Sidebar, StatusBar, TabBar, TreeNode, etc.)
- **Lazy loading**: MarkdownRenderer, mermaid, and CodeMirror loaded on demand via React.lazy/dynamic import
- **Code splitting**: Vite manualChunks splits vendor-monaco, vendor-mermaid, vendor-xterm, vendor-markdown, vendor-ui into separate cached chunks
- **Chat pagination**: Display last 50 messages with load-more button for long conversations
- **Team message cap**: Capped team activity accumulation at 500 messages to prevent unbounded memory growth

## [0.9.93] - 2026-04-15

### Fixed
- **Infinite tab creation on project switch**: Switching projects with Git Graph open no longer creates 99+ duplicate tabs. Fixed dedup logic in `webview:create` handler to detect existing tabs with `@panelId` suffix variants, and prevented double-dispatch from reload + project-sync effects.

## [0.9.92] - 2026-04-15

### Fixed
- **Webview panel lifecycle**: Closing a git-graph tab now properly disposes the panel on the extension side. Previously, the extension kept a stale `activePanel` reference and refused to create a new panel on reopen.
- **Git Graph broken after stash visualization**: Stash virtual commits were inserted after parent in array but graph algorithm scans forward — graph silently broke when stashes existed. Fixed insertion order (stash before parent, same pattern as uncommitted).

## [0.9.90] - 2026-04-15

### Added
- **Git Graph stash branch visualization**: Stashes now render as separate branch spurs from their parent commit in the graph (like VSCode Git Graph). Grey branch lines, `stash@{N}` badge, and right-click context menu (Apply/Pop/Drop).

### Fixed
- **Wrong project loading in Git Graph**: Fixed bug where switching projects would show the previous project's commits. ExtensionWebview now always dispatches the command on mount to ensure correct project data.

## [0.9.88] - 2026-04-15

### Fixed
- **Git Graph spacing too large**: Reduced font sizes, row heights, padding, and column widths across toolbar, commit rows, detail panel, and all UI elements for a tighter, more compact layout.

## [0.9.87] - 2026-04-15

### Added
- **Git Graph stash management**: Toolbar popover with stash count badge, list all stashes with Apply/Pop/Drop actions, "Stash Changes" button.
- **Git Graph rebase context menu**: "Rebase current branch onto this..." in commit context menu with confirmation dialog.
- **Conflict detection & merge state display**: Parse UU/AA/DD status codes, detect merge/rebase/cherry-pick state from .git sentinel files, show conflict section + banner with Continue/Skip/Abort.
- **Inline conflict resolution editor**: Monaco-based editor with colored decorations (green current, blue incoming) and Accept Current/Incoming/Both buttons.
- **Extension error reporting**: Error toasts for extension command failures, activation error tracking and display on browser connect.
- **Extension breadcrumb logging**: `[ExtService]`, `[ExtHost]`, `[ExtWS]`, `[ext-git-graph]` tagged console.log at each pipeline step.

### Fixed
- **Extension silent failure**: Extensions that failed to activate or execute commands now show error toasts instead of spinning forever.
- **Extension timeout UX**: Improved from generic "failed to load" to specific error message with retry button.

## [0.9.86] - 2026-04-15

### Added
- **Git Graph worktree management**: Toolbar popover with full CRUD — list worktrees with branch/hash/status badges, create (existing or new branch), remove, and prune stale entries. "Create Worktree Here..." in commit context menu.
- **Project auto-add for worktrees**: Opening a worktree not registered as a project prompts to add it automatically, then switches to it.
- **Extension project switching API**: `window.switchProject()` in vscode-compat allows extensions to trigger project switches via `project:switch` WS message.

### Fixed
- **Branch-already-exists dialog**: Creating a branch that exists now shows replace/cancel dialog instead of a generic error toast.

## [0.9.85] - 2026-04-14

### Added
- **New file editor tabs**: Create untitled editor tabs (Untitled-1, Untitled-2...) via Ctrl+N or Command Palette. Content persists in localStorage across sessions. Save As dialog on first Ctrl+S using file browser picker.
- **Right-click context menu on tabs**: Copy path, download, rename, delete files directly from tab context menu.

### Changed
- **Markdown rendering migrated to react-markdown**: Replaced `marked` with `react-markdown` for better extensibility and React integration.

### Fixed
- **Upgrade dismiss persisted to sessionStorage**: Dismissed upgrade banner no longer reappears during same session.
- **WebSocket project path decoded for Windows**: Paths with special characters now work on Windows.

## [0.9.84] - 2026-04-13

### Fixed
- **Device rename now syncs to cloud**: Implemented JWT token auto-refresh so cloud API calls succeed after token expiry. Previously `refreshAccessToken` was a stub returning null.
- **Cloud sync errors surfaced**: PUT /settings/device-name now returns `cloud_synced` and `cloud_error` fields instead of silently swallowing failures.
- **Heartbeat propagates device name**: Cloud server now persists device name from both WS and HTTP heartbeats, providing eventual consistency even if JWT-based rename fails.

## [0.9.83] - 2026-04-12

### Fixed
- **Sessions with large first messages now appear in history**: SDK's `listSessions` silently drops sessions whose first message exceeds its 64KB head buffer (e.g. pasted API docs). PPM now scans the JSONL directory as fallback to recover these sessions.
- **Cloud CLI config not loaded**: `ppm cloud` commands now call `configService.load()` before reading `cloud_url`, so saved config is properly picked up.
- **Supervisor device name sync**: Cloud heartbeat now syncs device name from PPM config to cloud device file when user changes it in settings.
- **Port-forwarding tunnel resilience**: Refactored tunnel spawning with probe failure tracking and auto-respawn for dead tunnels.
- **URL sync UUID validation**: Chat tab URLs now validate session ID format, preventing short/random tab-derived IDs from being treated as session IDs.
- **Test suite fully passing**: Added missing SDK mock exports (`getSessionInfo`, `forkSession`, `renameSession`) and updated `maxTurns` assertions to match current default (1000).

## [0.9.82] - 2026-04-11

### Added
- **Math formula rendering in markdown**: LaTeX math expressions now render in chat and markdown preview using KaTeX. Supports inline `$...$` and block `$$...$$` notation. Malformed LaTeX degrades gracefully to raw text.

## [0.9.81] - 2026-04-10

### Added
- **Persistent toast notification for pending approvals**: When an approval request or AI question arrives on a non-active session tab, a Sonner toast with "Go to session" action appears and persists until dismissed or resolved.

### Fixed
- **Approval timeout removed**: `waitForApproval` no longer auto-rejects after 5 minutes. Approvals wait indefinitely until user responds or session is cleaned up.
- **`deleteSession` approval cleanup bug**: Was using wrong key (`sessionId` on a `requestId`-keyed map) — now properly iterates and resolves all pending approvals for the deleted session.
- **Reconnect tool_result reliability**: Tool results are now embedded onto matching tool_use events in the buffer, so reconnecting clients don't lose tool output.
- **Cloud WS reconnect backoff**: Reconnect attempt counter only resets after auth succeeds, preventing tight reconnect loops when server closes immediately after connect.
- **Tunnel URL lazy sync**: `getTunnelUrl()` now falls back to reading `status.json` when supervisor sets the URL after server startup.

## [0.9.80] - 2026-04-10

### Fixed
- **"Session ID already in use" error**: Removed dual-ID system (ppmId/sdkId mapping via `session_map` table). PPM UUID is now used directly as SDK session ID, eliminating the `effectiveIsFirst` heuristic that caused resume vs new-session misclassification.
- **Non-deterministic message timing**: Replaced `setTimeout(500ms)` with `isConnected`-based pending message flush using `useRef` + `useEffect` for reliable first-message delivery after WS connect.
- **Legacy JSON migration crash**: `config.service.ts` called removed `setSessionMapping` — replaced with `setSessionMetadata`.
- **CLI provider session migration**: Restored `session_migrated` WS handler for CLI providers that discover session IDs from CLI output.
- **Fork session not tracked**: Fork route now calls `resumeSession` to register forked session with provider in-memory state.

### Changed
- DB migration v16: creates `session_metadata` table, migrates data from `session_map`, cleans up orphaned ppm_id entries in `session_titles`/`session_pins`.
- Removed `session_migrated` from `ChatEvent` type (SDK provider no longer needs it).
- Removed `migratedSessionId` state from frontend `use-chat` hook.
- Net deletion of ~86 lines of complexity.

## [0.9.79] - 2026-04-10

### Fixed
- **Silent hang on resume of never-completed sessions**: When a session's first attempt hung (no SDK `init` event received), subsequent messages tried to `resume` a non-existent JSONL file, causing the SDK subprocess to silently hang. Now detects missing SDK mapping and treats as a new session.

## [0.9.78] - 2026-04-10

### Added
- **SDK subprocess stderr logging**: Real-time stderr output from Claude CLI subprocess is now logged to server console for debugging hangs and crashes.
- **MCP servers diagnostic log**: Log which MCP servers are being passed to SDK query.
- **Query creation log**: Log when `query()` async iterator is created to confirm subprocess started.

## [0.9.77] - 2026-04-10

### Fixed
- **Streaming hang with no timeout**: `status_update` events (account routing) were treated as real SDK content, prematurely cancelling the 120s heartbeat timeout. If the SDK subprocess hung after account selection, the UI showed "streaming" forever with no error. Now `status_update` is correctly classified as metadata so the timeout still fires.

## [0.9.76] - 2026-04-09

### Fixed
- **Concurrent token refresh race**: Multiple sessions starting near-simultaneously all refreshed the same token. Removed redundant in-memory freshness check — `ensureFreshToken()` now re-reads from DB, so concurrent sessions see the already-refreshed token.

## [0.9.75] - 2026-04-09

### Fixed
- **Duplicate Run buttons in SQL editor**: CodeLens providers were registered globally but never disposed on tab close, causing "▷ Run" buttons to multiply with each .sql tab opened.

## [0.9.74] - 2026-04-09

### Changed
- **Status update display**: `status_update` events now show as thinking-style indicator (spinner + status text) instead of blockquotes in message body. Transient — not persisted in message history.

## [0.9.73] - 2026-04-09

### Added
- **Pre-flight token refresh loop**: Account selection now retries all available accounts when OAuth token refresh fails, instead of failing immediately.
- **`status_update` ChatEvent**: Frontend shows real-time status during account routing, token refresh, and account switching phases.
- **`onPreflightFail()` method**: Failed accounts enter 60s–5min exponential cooldown during pre-flight.
- **`excludeIds` param for `next()`**: Account selector can skip specific accounts (used by pre-flight loop).
- Unit tests for `next(excludeIds)`, `onPreflightFail()`, and `all_excluded` fail reason (+7 tests).

## [0.9.72] - 2026-04-09

### Added
- **Column search/jump**: Columns button + `/` shortcut opens filterable dropdown with arrow key navigation. Scrolls to column accounting for sticky pinned columns.
- **Row viewer**: Eye icon per row opens full row data as formatted JSON in a new editor tab.
- **Shortcut hints**: Footer shows keyboard shortcuts (`/` columns, `⌘A` select all, `⌘C` copy) on desktop.

### Changed
- **Cell viewer**: Opens in a new editor tab (with syntax highlight + beautify) instead of a popup dialog.
- **Column filters**: Now controlled from parent and synced bidirectionally with SQL editor. Editing ILIKE in SQL and pressing Ctrl+Enter reflects filters in table header.

### Fixed
- **Loading overlay**: Spinner now shows on table during query execution (both filter and manual queries).
- **Filter query mode**: Column filter queries and matching Ctrl+Enter queries stay in table grid mode instead of switching to read-only query result panel.
- **Hooks order**: Moved hooks above early return to fix React Rules of Hooks violation.
- **Column search perf**: All search state (query, index) lives inside the dropdown — no DataGrid re-renders on keystrokes.

## [0.9.71] - 2026-04-09

### Fixed
- **CLI db commands**: `ppm db` subcommands (list, add, remove, test, tables, schema, data, query) were implemented but not registered in CLI entry point — now accessible.

### Added
- Unit tests for CLI db command registration and option structure.
- Unit tests for `isReadOnlyQuery` utility (18 cases including CTE attack patterns).
- Unit tests for database routes: readonly enforcement, validation, edge cases (+30 tests).
- Unit tests for db.service connection CRUD: insert, resolve, update, delete, encryption round-trip (+17 tests).

## [0.9.70] - 2026-04-09

### Fixed
- **SDK subprocess crash on resume**: Resumed sessions with existing JSONL files would crash (exit code 1) because `--session-id` was used instead of `--resume`. Now always uses `--resume` for resumed sessions.
- **Session lookup**: Use targeted `getSessionInfo()` with correct project dir instead of listing all sessions.
- **SDK stderr capture**: Subprocess stderr is now logged on crash for diagnostics.
- **Thinking budget option**: Fixed `thinkingBudgetTokens` → `maxThinkingTokens` (correct SDK option name).

## [0.9.69] - 2026-04-09

### Fixed
- **Cloud WS replaced loop**: `isConnected()` now returns true during 500ms auth handshake, preventing Cloud monitor from killing valid connections. Fixed `disconnect()` not resetting `reconnecting` flag.
- **Token refresh buffer**: Increased OAuth token refresh buffer from 60s to 1 hour to prevent 401 errors mid-conversation.
- **SDK retry stale closures**: Extracted `closeCurrentStream()` helper that reads from session map instead of captured variables, preventing retry paths from closing already-replaced streams. Fixed phantom session entries from retry init events.

## [0.9.68] - 2026-04-08

### Fixed
- **ConnectionList hooks crash**: Moved `useMemo` out of `.map()` loop to fix React hook order violation (error #310).
- **CodeEditor hooks crash**: Moved `useState`/`useCallback` before early returns to fix React hook count mismatch (error #310).

## [0.9.67] - 2026-04-08

### Changed
- **Cell viewer**: Large/structured cell data now opens in a new editor tab (with syntax highlighting + beautify) instead of a popup dialog.

## [0.9.66] - 2026-04-08

### Added
- **Database viewer overhaul**: Full-featured DataGrid with inline editing, row selection (Cmd+A select all, Cmd+C copy as TSV), bulk delete, insert row, and export (CSV/JSON) for both table view and custom query results.
- **SQL autocomplete**: Context-aware completion for keywords, table names, column names (with alias/dot support), operators, and aggregate functions. Async column fetching with client-side cache.
- **Cell viewer dialog**: Large/structured data (JSON, XML) opens in a Monaco editor with syntax highlighting and beautify toggle. Responsive: large dialog on desktop, 75% bottom sheet on mobile.
- **Column filter (ILIKE)**: Per-column filter inputs with debounced auto-execution via WHERE ILIKE clauses.
- **Pin columns/rows**: Sticky horizontal pinning for columns, sticky vertical pinning for rows. DOM-measured offsets for accurate positioning.
- **Export button**: Export current page or full table as CSV/JSON, with selected-rows-only export.
- **SQL query editor**: Monaco-based with run button, Cmd+Enter execution, and `getStatementAtCursor` for multi-statement files.
- **.sql file run button**: Execute SQL files directly from the code editor against a connected database.

### Fixed
- **PostgreSQL SSL errors**: Parse `sslmode` from connection string; `no-verify`/`require` sets `rejectUnauthorized: false`.
- **PK detection**: Boolean coercion from postgres library (`"t"`/`"f"` strings) now handled correctly.
- **[object Object] in cells**: Objects/arrays now JSON-stringified instead of using `String()`.
- **Selection performance**: Replaced @tanstack/react-table with plain HTML + `memo(DataRow)` for lag-free row selection.
- **Mobile touch support**: Pin/filter/delete buttons visible without hover (`md:opacity-0 md:group-hover:opacity-100` pattern).
- **Sticky positioning gaps**: `border-collapse: separate` + ResizeObserver for accurate header/column/row measurements.
- **Autocomplete z-index**: `fixedOverflowWidgets: true` for Monaco suggest widget.

## [0.9.65] - 2026-04-08

### Changed
- **Removed `ppm cloud link`/`unlink` CLI commands**: Login auto-links, logout auto-unlinks — separate commands no longer needed. API routes remain for web UI.

## [0.9.63] - 2026-04-08

### Fixed
- **Cloud auto-link**: `ppm cloud login` now auto-links device (no separate `ppm cloud link` needed). `ppm cloud logout` auto-unlinks.
- **Supervisor cloud monitor**: Supervisor periodically checks cloud-device.json and auto-connects/disconnects/reconnects WS as needed. Fixes "stuck offline" after upgrade or file loss.
- **Stale tests**: Aligned usage-cache and chat-routes tests with current API response shapes.

## [0.9.62] - 2026-04-08

### Fixed
- **SDK subprocess crash auto-retry**: When the Claude Code subprocess crashes (exit code 1), PPM now automatically retries once with a fresh subprocess after a 1s delay, instead of immediately showing the error. Only surfaces the crash message if the retry also fails.

## [0.9.61] - 2026-04-08

### Fixed
- **Telegram message clarity**: Thinking blocks now wrapped in `<blockquote>` (indented with vertical bar), tool calls in `<pre>` blocks (monospace background). Much easier to distinguish from actual response text.

## [0.9.60] - 2026-04-08

### Fixed
- **Usage chart clarity**: Added data summary, descriptive labels for each section, hover tooltips with sample counts, hour-axis on heatmap, and color legend (low-high + no data).

## [0.9.59] - 2026-04-07

### Added
- **Usage pattern charts**: Account profile view (eye icon) now shows day-of-week bars, hour-of-day heatmap, and 7x24 grid to identify peak usage times. Toggle between 5-hour and weekly metrics.

## [0.9.58] - 2026-04-07

### Fixed
- **OAuth refresh token races**: Per-account mutex prevents concurrent refresh calls from racing (Anthropic rotates refresh tokens). Skips refresh if token already fresh.

### Added
- **History panel pagination**: "Load more" button loads older sessions. Pinned sessions are always visible regardless of page. Backend supports `limit`/`offset` query params.

## [0.9.57] - 2026-04-07

### Fixed
- **Telegram bot thinking display**: Consecutive thinking chunks are now merged into a single `💭` block instead of rendering as multiple broken lines.

## [0.9.56] - 2026-04-07

### Fixed
- **Usage panel shows all accounts**: Expired temporary accounts are no longer hidden from Usage & Accounts panel. Users can delete them manually.

## [0.9.55] - 2026-04-07

### Added
- **Database row deletion**: Delete rows from SQLite and PostgreSQL tables via data grid UI. Hover row to reveal trash icon, click to confirm/cancel inline. Works for both project-scoped SQLite viewer and unified database connections viewer.
- **Delete row API**: `DELETE /sqlite/row` (project-scoped) and `DELETE /api/db/connections/:id/row` (unified) endpoints with readonly enforcement.

## [0.9.53] - 2026-04-07

### Added
- **Supervisor Always Alive**: `ppm stop` now does a soft stop — kills server only, supervisor stays alive with Cloud WS + tunnel. Use `ppm stop --kill` or `ppm down` for full shutdown.
- **`ppm down` command**: Alias for `ppm stop --kill` (full shutdown).
- **`ppm stop --kill` flag**: Full shutdown that kills supervisor + server + tunnel.
- **Stopped page**: When server is stopped, tunnel URL serves a minimal HTML status page + 503 on `/api/health`.
- **Supervisor detection**: `ppm start` detects existing supervisor and resumes/upgrades instead of spawning a new one.
- **Cloud WS commands**: `start` (resume from stopped), `shutdown` (full kill), `stop` (now soft stop).
- **Exception handlers**: Supervisor catches `uncaughtException`/`unhandledRejection` — never crashes.
- **Lockfile**: Prevents concurrent `ppm start` races (`~/.ppm/.start-lock`).
- **Windows command file polling**: Supervisor polls command file every 1s on Windows (no SIGUSR2).

### Changed
- **BREAKING**: `ppm stop` default behavior changed from full shutdown to soft stop.
- **Autostart**: Generates `__supervise__` instead of `__serve__`. Existing users must run `ppm autostart disable && ppm autostart enable` to regenerate.
- **Supervisor modularized**: Split into `supervisor.ts` (orchestrator), `supervisor-state.ts` (state machine + IPC), `supervisor-stopped-page.ts` (stopped HTML server).

## [0.9.52] - 2026-04-07

### Added
- **Full `ppm bot` CLI**: All 13 Telegram commands now have CLI equivalents — `project switch/list/current`, `session new/list/resume/stop`, `memory save/list/forget`, `status`, `version`, `restart`, `help`. AI can invoke any command via Bash tool from natural language (e.g. "chuyển sang project ppm" → `ppm bot project switch ppm`).
- **Auto-detect chat ID**: `resolveChatId()` auto-detects single approved paired Telegram chat. Falls back to `--chat <id>` when multiple chats exist.
- **System prompt with natural language mapping**: AI receives full CLI reference + Vietnamese/English intent examples, executes commands directly instead of describing actions.

## [0.9.51] - 2026-04-07

### Added
- **`ppm bot memory` CLI command**: AI can now save cross-project memories via Bash tool — `ppm bot memory save/list/forget`. Stores to `_global` scope in SQLite, persists across all projects and sessions. GoClaw-inspired pattern (CLI tool, not MCP).
- **System prompt instructs AI**: AI automatically knows to use `ppm bot memory save` when user asks to remember preferences, change address style, or save facts.

### Changed
- **/memory, /remember, /forget**: Now always use `_global` project scope (cross-project).
- **ppmbot-memory tests updated**: Removed stale tests referencing deleted methods (`recall`, `save`, `parseExtractionResponse`, `extractiveMemoryFallback`).

## [0.9.50] - 2026-04-07

### Changed
- **/sessions redesigned**: Filters by current project, shows pinned sessions first with 📌 icon, displays session titles (not project names), supports pagination via `/sessions 2`. Matches PPM web UI behavior.

## [0.9.49] - 2026-04-07

### Fixed
- **/resume accepts session ID prefix**: `/resume fdc4ddaa` now works alongside `/resume 2` (index). Matches session by ID prefix from `/sessions` list.
- **/restart actually restarts**: Server now exits with code 42 (restart signal) instead of 0 (clean exit). Supervisor recognizes code 42 and respawns immediately without backoff.
- **Restart notification delivered**: Supervisor respawns after `/restart`, new server sends "PPM v0.9.49 restarted successfully." to all paired chats.
- **/project lists all projects**: `getProjectNames()` now merges config projects + unique project names from session history. Previously returned empty when no projects in config.

## [0.9.48] - 2026-04-06

### Changed
- **Memory → Identity layer**: Stripped custom memory extraction, decay, periodic AI extraction prompts. PPMBot now stores only identity/preferences + explicit `/remember` facts. Contextual memory delegated to provider's native system (Claude Code MEMORY.md). `ppmbot-memory.ts` 333→111 LOC.
- **Removed "don't write memory" directive**: AI provider manages its own contextual memory naturally.

## [0.9.47] - 2026-04-06

### Fixed
- **AI writes to Claude memory files**: Added core directive preventing AI from managing its own memory/identity files. Memory is handled by PPMBot externally.
- **Garbage identity saved**: Removed `hasCheckedIdentity` fallback that saved random messages as identity. Identity only collected through `/start` onboarding flow.
- **Identity onboarding context**: AI now gets a hint that the message is an identity intro, so it acknowledges warmly instead of treating it as a task.

## [0.9.46] - 2026-04-06

### Added
- **/version command**: Shows current PPM version in Telegram.

## [0.9.45] - 2026-04-06

### Fixed
- **Identity lost on server restart**: Identity save ran AFTER `streamToTelegram()` — if streaming timed out, the save was skipped. Moved identity persistence to before streaming so it writes to SQLite immediately.

### Added
- **Restart notification includes version**: `/restart` now sends "PPM v0.9.45 restarted successfully" instead of generic message.

## [0.9.42] - 2026-04-06

### Changed
- **Port Forwarding UI**: Replaced iframe-based browser preview with a Port Manager. Tunnels now open in a new browser tab instead of an iframe, fixing cross-origin rendering issues with Cloudflare tunnels. Tab renamed from "Browser" to "Ports".
- **Renamed browser → ports**: All code references (files, components, routes, TabType, tests) renamed from "browser" to "ports" for consistency.

### Fixed
- **Git worktree list**: Removed unsupported `-v` flag from `git worktree list --porcelain` command
- **Light mode colors**: Fixed invisible UI elements by using `primary` tokens instead of `accent` (which is subtle gray in light mode)

## [0.9.43] - 2026-04-06

### Fixed
- **Identity onboarding asks every /start**: FTS5 search with implicit AND missed keywords. Now checks memory category/content directly.
- **/sessions shows useless list**: Now displays session title (first message preview), session ID snippet, and formatted date/time.

### Changed
- **/project without args**: Lists all projects with ✓ marker on current, instead of just showing current project name.

### Added
- **/restart command**: Exits PPM process (for process manager to restart), notifies all paired chats on successful restart.
- **Memory & Identity section** in PPMBot settings: View and delete stored memories. API: GET/DELETE `/api/settings/clawbot/memories`.

## [0.9.40] - 2026-04-06

### Changed
- **Merged Telegram settings into PPMBot**: Bot token now configured in PPMBot settings (single place). Removed separate Telegram section from Notifications.
- **Notifications go to all paired devices**: Removed `chat_id` config — Telegram notifications now broadcast to all approved paired chats. No more manual chat ID entry.

### Added
- **Test Notification button** in PPMBot settings — sends test message to all approved paired devices.

## [0.9.39] - 2026-04-06

### Fixed
- **Stream hangs 3 minutes after AI finishes**: `done` event was received but the `for-await` loop didn't break — `break` inside `switch` only exits the switch, not the loop. Used labeled `break eventLoop` to properly terminate on `done`.
- **Identity never saved to memory**: Memory extraction only ran on session end. Now saves identity directly when user responds to onboarding prompt, and runs AI extraction every 5 messages.

## [0.9.36] - 2026-04-06

### Fixed
- **Stream timeout during tool execution**: Per-event timeout increased from 60s to 180s. Tool calls (bash, file writes, memory saves) frequently exceed 60s between events, causing premature stream termination.

## [0.9.35] - 2026-04-06

### Fixed
- **Stream hangs forever on stuck AI**: Replaced elapsed-time timeout with per-event `Promise.race` (60s per event). If `.next()` hangs, stream is terminated cleanly instead of blocking forever.
- **"Project not found" when no default configured**: Added `~/.ppm/bot/` fallback project so bot works immediately without project setup.

### Added
- **Identity onboarding**: `/start` now prompts new users for name, role, stack, and language preference when no identity memories exist.

## [0.9.34] - 2026-04-06

### Changed
- **Renamed ClawBot → PPMBot**: All user-facing text, files, classes renamed. DB tables/config key remain `clawbot` for backward compat.

### Fixed
- **Bot unresponsive after first message**: Polling loop blocked on AI stream hangs — now uses fire-and-forget handler calls. All messages + commands stay responsive.
- **Thinking shown but no answer**: Thinking events mixed raw HTML into markdown text, causing double-processing. Now tracks HTML and markdown segments separately.
- **No stream timeout**: Added 5-minute timeout to prevent indefinite AI stream hangs.

### Added
- **Telegram command menu**: Bot registers commands via `setMyCommands` on startup — users see autocomplete when typing `/`
- **Bot personality**: Default system prompt makes PPMBot concise and mobile-friendly. Welcoming `/start` greeting.

## [0.9.33] - 2026-04-06

### Fixed
- **CLI `config set telegram` fails**: `telegram` key missing from DEFAULT_CONFIG, so CLI rejects it as "not found". Added default empty telegram config.

## [0.9.32] - 2026-04-06

### Added
- **ClawBot Telegram integration**: Chat with AI providers directly from Telegram
  - Long-polling Telegram bot (no webhook/public URL needed)
  - Progressive message editing with 1s throttle for streaming responses
  - Pairing-based access control (6-char code, approve via web UI)
  - FTS5 memory system with AI extraction + regex fallback
  - Cross-project memory recall when mentioning project names
  - Message debouncing (configurable, default 2s) for rapid messages
  - Context window monitoring with auto-session rotation at >80%
  - 11 bot commands: /start, /project, /new, /sessions, /resume, /status, /stop, /memory, /forget, /remember, /help
  - Settings UI: enable/disable, paired devices, system prompt, display toggles
  - `[Claw]` prefix + bot icon in chat history for Telegram sessions
  - DB migration v13: clawbot_sessions, clawbot_memories (FTS5), clawbot_paired_chats

## [0.9.31] - 2026-04-05

### Fixed
- **Tunnel URL lost on self-replace upgrade**: Server child's `stopTunnel()` killed the cloudflared process and wrote `tunnelPid: null` to status.json during SIGTERM — new supervisor couldn't adopt the tunnel. Now sets `.restarting` flag before killing server child so tunnel survives upgrade.
- **Tunnel PID not set before status persist**: `setExternalUrl` called `persistToStatusFile` before `setExternalPid` was called, writing `tunnelPid: null` to status.json on server boot. Reordered to set PID first.

## [0.9.26] - 2026-04-05

### Fixed
- **Local endpoint showing tunnel URL**: Proxy settings now returns `localEndpoint` from server's actual port instead of relying on `window.location.origin` which shows the tunnel URL when accessed remotely

### Changed
- **Proxy test UI → dialog**: Moved test panel from inline section to a dialog (bottom-sheet on mobile) with endpoint format selector (Anthropic / OpenAI) for verifying response format

## [0.9.24] - 2026-04-05

### Fixed
- **Self-referencing proxy loop**: SDK subprocess inherited `ANTHROPIC_BASE_URL=/proxy` from shell env, calling PPM's own proxy instead of real Anthropic API → infinite 401 loop. Now detects and strips self-referencing proxy URL and paired API key from SDK env.

## [0.9.22] - 2026-04-05

### Fixed
- **SDK internal 401 retry loop stuck**: SDK retries 401 errors 10x with exponential backoff using same expired token (~2 min stuck at "Thinking..."). Now intercepts `api_retry` on first 401, refreshes token immediately, and if refresh fails (e.g. temporary account with no refresh token), switches to a different account instantly.
- **Auto-refresh spam for temporary accounts**: Accounts without refresh token triggered auto-refresh every 5 min, failing every time. Now skips them in the auto-refresh loop.

## [0.9.20] - 2026-04-05

### Fixed
- **SDK retry hangs after token refresh**: All 4 retry paths (auth refresh + rate limit, in streaming and result events) used a stale `sdkId` resolved once at function start — for first messages this equals the PPM UUID which the SDK doesn't recognize, causing `query()` to hang forever. Now re-resolves session mapping before each retry and pushes `firstMsg` when no SDK session exists yet.
- **Workspace layout lost on new device**: Fetch server workspace BEFORE `setActiveProject` so `switchProject` picks up server data instead of creating an empty layout with a new timestamp

## [0.9.19] - 2026-04-05

### Fixed
- **Proxy for OAuth accounts**: OAuth tokens (Claude Max/Pro) now route through SDK `query()` bridge instead of direct API forwarding, which was returning rate_limit_error. API key accounts still use direct forwarding.

### Added
- **SDK proxy bridge** (`proxy-sdk-bridge.ts`): Translates Anthropic Messages API requests into Agent SDK calls for OAuth accounts, supporting both streaming SSE and non-streaming JSON responses with account rotation

## [0.9.16] - 2026-04-04

### Fixed
- **Debug button on iPad**: Use `ClipboardItem` pattern so Safari preserves user gesture through async fetch — previously clipboard write failed silently
- **Teammate-message tags**: Strip `<teammate-message>` XML tags from session history at backend level and chat text display
- **TeamCreate output**: Handle content-block array format in TeamCreate output extraction

## [0.9.10] - 2026-04-04

### Added
- **Agent Team UI**: Real-time team monitoring with REST API, WebSocket events, and popover UI
  - REST endpoints: `GET /api/teams`, `GET /api/teams/:name`, `DELETE /api/teams/:name`
  - WS: detect TeamCreate, fs.watch inbox changes, broadcast team_detected/team_inbox/team_updated
  - Chat input: team button with unread pulse badge, activity popover with member status + message timeline
  - AI Settings: team list with delete confirmation below Agent Teams toggle
- **Git worktree management**: Create/delete worktrees with dialog UI, worktree panel, service + routes
- **Touch tab drag**: Touch device support for tab dragging, split-drop overlay improvements

### Security
- Team name allowlist regex prevents path traversal on all team endpoints
- CSS color sanitization in team message rendering

## [0.9.8] - 2026-04-04

### Fixed
- **Fullscreen usage overlay**: Account cards now fill entire viewport as a no-scroll grid overlay instead of just expanding height with scroll
- **Provider + Settings button merged**: Combined provider badge and AI Settings into a single clickable button in chat toolbar

### Removed
- Unused `contextWindowPct` display from chat toolbar (was already non-functional)

## [0.9.7] - 2026-04-04

### Added
- **File download**: Browser-native single file download from file tree context menu and editor toolbar
- **Folder zip download**: Stream folder contents as zip archive (excludes `.git`, `node_modules`)
- **Download tokens**: Short-lived one-time tokens (30s TTL) for secure browser-initiated downloads
- **Shared error-status helper**: Extracted `errorStatus()` to `src/server/helpers/error-status.ts`

### Security
- Download tokens scoped to `/files/raw` and `/files/download/zip` paths only
- Path traversal protection with trailing slash check

## [0.9.6] - 2026-04-04

### Fixed
- **Touch device hover buttons**: Buttons hidden behind `hover:` are now always visible on iPad/touch devices using `@media (hover: hover)` detection instead of breakpoint-based hiding — fixes invisible action buttons across git panel, chat history, project list, session picker, tabs, and more (14 files)

## [0.9.5] - 2026-04-04

### Fixed
- **Streaming session survives FE disconnect**: Active chat sessions no longer killed when iPad sleeps or browser disconnects — agent runs to completion, cleanup only applies to idle sessions
- **Instant WS reconnect on wake**: Added `visibilitychange` listener so WebSocket reconnects immediately when page becomes visible instead of waiting for exponential backoff

### Changed
- **Mobile nav layout**: Updated mobile navigation layout

## [0.9.4] - 2026-04-03

### Fixed
- **ext-database adaptive theme**: Replace hardcoded Catppuccin Mocha dark theme with light/dark adaptive CSS using `prefers-color-scheme` and shadcn zinc palette (table viewer + query panel)

### Added
- **ext-database connection management**: Edit, delete, test, export, import connections via commands (matching builtin viewer features)
- **ext-database tree view groups**: Connections grouped by group name, readonly 🔒 indicator, row counts on table nodes
- **ext-database color & readonly**: Add connection flow now collects group name, color, and readonly toggle

## [0.9.3] - 2026-04-03

### Fixed
- **Session context loss on token refresh**: Auth refresh and rate-limit account switching now resume the existing SDK session instead of starting a fresh one, preserving all conversation context (tool calls, thinking, etc.)

## [0.9.2] - 2026-04-03

### Fixed
- **Mobile input layout**: Reorder buttons (attach → textarea → mic → send) for better thumb reach
- **Desktop input layout**: Move mic button next to send button for consistent grouping
- **Usage panel fullscreen**: Add fullscreen toggle for Usage & Accounts panel when multiple accounts present, with grid layout in fullscreen mode

## [0.9.1] - 2026-04-03

**"Open Platform"** — Multi-provider AI, MCP management, and extension architecture.

### Added — Extension System
- **Extension architecture (Phase 1-6)**: VSCode-compatible npm extensions with Bun Worker isolation, RPC protocol, state persistence, and contribution registry
- **@ppm/vscode-compat API shim**: commands, window (showInformationMessage, showErrorMessage, showQuickPick, showInputBox, createTreeView, createWebviewPanel, createStatusBarItem), workspace, EventEmitter
- **Extension UI components**: StatusBar items, TreeView with color dots/badges/actions, WebviewPanel (iframe sandbox), QuickPick/InputBox dialogs
- **WS bridge**: Real-time extension↔browser communication for tree updates, command execution, webview messaging
- **ext-database extension**: Database viewer with connection tree (color dots, PG/DB badges, action buttons), table viewer webview (data grid, inline editing, pagination, SQL panel), add connection flow
- **Extension Manager UI**: Install/uninstall/enable/disable extensions in Settings, dev-link for local development
- **CLI support**: `ppm ext install`, `ppm ext dev-link`, extension lifecycle management

### Added — Multi-Provider AI
- **Provider interface**: `AIProvider` with optional capabilities (`abortQuery?`, `getMessages?`, `listSessionsByDir?`)
- **CliProvider base class**: Abstract base for CLI-spawning providers (Cursor, Codex, Gemini)
- **Cursor CLI integration**: `CursorCliProvider` with NDJSON streaming, event mapping, history reader, workspace trust auto-retry
- **Provider selector UI**: Choose provider when creating chat sessions

### Added — MCP Management
- **MCP server CRUD**: REST API, SQLite storage, Settings UI, add/edit/delete servers
- **Auto-import**: Reads `~/.claude.json` on first access, skips existing/invalid entries
- **SDK integration**: Servers passed as `mcpServers`, tools auto-allowed via `mcp__*` wildcard

### Added — Other
- **Rate-limit auto-retry**: SDK retries on rate_limit/server_error with exponential backoff (15s, 30s, 60s) up to 3 attempts
- **Account rate-limit switching**: Auto-switch to next account on rate limit, skip 5hr-exhausted accounts
- **Increased max turns**: Default maxTurns bumped from 100 to 1000

### Fixed
- **Streaming auth loop**: Auth errors break streaming loop, cooldown account, tear down session
- **Streaming session resource leak**: `finally` block properly closes SDK subprocess and generator
- **Session mapping on resume**: Preserve existing sdk_id mapping to prevent orphaning JSONL history
- **Extension broadcast**: Contributions update broadcast on activate/deactivate
- **Extension webview**: Open tab when extension creates a webview panel
- **Extension auto-activate**: Auto-activate after dev-link install

## [0.8.94] - 2026-04-02

### Fixed
- **Session JSONL "not found" after disconnect/restart**: Debug endpoint relied on in-memory `projectPath` which was lost when session cleanup timer expired or server restarted. Now persists `project_path` in `session_map` DB table (migration 11) and falls back to DB lookup when in-memory state is gone.
- **Session mapping missing project info**: `setSessionMapping` now saves `projectName` and `projectPath` at both session creation and SDK init, ensuring resumed sessions can locate their JSONL files.

## [0.8.93] - 2026-04-02

### Removed
- **Cloud upgrade command**: Removed remote upgrade trigger from cloud — upgrade is now local-only (CLI `ppm upgrade` or UI banner)

## [0.8.92] - 2026-04-02

### Fixed
- **Fork UX**: Forked session now shows conversation history up to the fork point, puts the forked user message in input for editing instead of auto-sending
- **Fork at first message**: Forking the first user message creates a fresh empty session instead of erroring

## [0.8.91] - 2026-04-02

### Added
- **Session delete cleanup**: Deleting a session now removes JSONL files, DB mappings, titles, and pins; kills orphaned CLI processes
- **Mid-message fork**: Fork a session at a specific message via `forkAtMessage()` SDK capability with dynamic import
- **Compact handling**: Detect SDK compact events (`status`/`compact_boundary`) and forward "compacting..." status to frontend
- **Change password UI**: Settings panel for changing password with current/new password fields

### Fixed
- **Orphaned session on fork failure**: Restructured fork route to create PPM session only after SDK fork succeeds
- **Compact status stale badge**: Reset `compactStatus` on session change to prevent stale "compacting..." indicator
- **Cloud heartbeat device name**: Include device name in heartbeat payloads for cloud sync
- **Upgrade banner compact**: Reduced padding and fixed mobile overlap with device name badge

## [0.8.90] - 2026-04-02

### Fixed
- **Upgrade banner height**: Reduced padding and button sizes for a more compact banner
- **Mobile banner overlap**: Device name badge now shifts down when upgrade banner is visible, preventing overlap on mobile

## [0.8.89] - 2026-04-02

### Added
- **Account delete button**: Trash icon on each account card in Usage & Accounts panel with overlay confirmation popup
- **Expired account UX**: Expired temporary accounts (no refresh token) are dimmed, toggle/export hidden — only delete available

### Fixed
- **Account panel showing all accounts**: Usage & Accounts panel now always displays all accounts including expired temporary ones (previously filtered out)
- **MCP config table missing**: `McpConfigService.list()` gracefully returns empty object when `mcp_servers` table doesn't exist yet
- **Account error logging**: Consistent error message formatting in auto-refresh and pre-flight refresh logs

## [0.8.88] - 2026-04-01

### Added
- **Multi-provider architecture**: Generic AI provider system — `AIProvider` interface, `CliProvider` base class, `ProviderRegistry`, Cursor CLI integration with NDJSON streaming
- **MCP server management**: Configure Model Context Protocol servers via Settings UI — SQLite storage, REST API (CRUD + import), SDK integration with `mcp__*` wildcard
- **SDK streaming input**: Persistent `AsyncGenerator`-based chat with message channel pattern replacing one-shot queries

### Fixed
- **SDK process leak**: Prevent orphaned SDK processes on WebSocket disconnect and cancel
- **Cursor history**: Filter out `<user_info>` system context messages from imported sessions

## [0.8.87] - 2026-04-01

### Fixed
- **Session message loss on auth retry**: OAuth token expiry mid-query (e.g. during long bash commands) caused retry to create a new SDK session, overwriting the session mapping and losing all prior messages. Retry now resumes existing session instead.
- **Session CWD fallback to homedir**: `resumeSession()` didn't restore `projectPath` from SDK metadata, causing queries to use `$HOME` as CWD and JSONL to be stored under wrong project. Now extracts `cwd` from SDK session data.

## [0.8.85] - 2026-04-01

### Added
- **Connection lost overlay**: Full-screen overlay when API unreachable for >15s — tunnel mode links to PPM Cloud for new URL, localhost mode shows restart hint

### Fixed
- **Double-Shift command palette**: Only triggers when Shift pressed alone — no longer fires during Shift+key combos (uppercase typing, shortcuts)

## [0.8.84] - 2026-04-01

### Fixed
- **Account import overwrite**: Import now updates tokens for existing accounts even when they already have a (possibly expired/corrupt) refresh token — previously skipped, causing "0 imported"
- **Tunnel probe adopted PID**: Supervisor now monitors adopted tunnel processes and respawns if they die

### Added
- **Account rotation settings**: Settings gear icon in Usage & Accounts panel for rotation/retry config

## [0.8.83] - 2026-04-01

### Fixed
- **Account label desync**: Status bar now shows the actual streaming account label (real-time) instead of stale `lastPickedId` from usage polling — matches "via X" shown in chat messages when using multi-account round-robin

## [0.8.82] - 2026-04-01

### Added
- **Thinking block auto-scroll**: Thinking content now auto-scrolls to bottom during streaming using `StickToBottom`
- **Expandable recent sessions**: "Show more" / "Show less" button on chat welcome and empty panel — fetches up to 20 sessions, shows 5 initially

## [0.8.81] - 2026-04-01

### Fixed
- **Usage polling**: Re-wire `startUsagePolling()` into server startup — accidentally removed during supervisor refactor, causing prod to never auto-fetch usage limits (only manual refresh worked)

## [0.8.80] - 2026-04-01

### Added
- **Cloud command ack**: Device sends `command_ack` immediately when receiving a cloud command, before processing — allows cloud to confirm receipt and update UI

## [0.8.79] - 2026-04-01

### Added
- **Chat welcome screen**: New chat tabs now show pinned and recent sessions (same as empty panel) instead of a bare placeholder — quick access to continue previous conversations

## [0.8.78] - 2026-04-01

### Fixed
- **Cloud version reporting**: Supervisor heartbeat now reads version from running server child (via `status.json`) instead of its own captured constant — after `ppm restart` or `bunx @hienlh/ppm@latest restart`, cloud dashboard correctly reflects the updated version

## [0.8.77] - 2026-04-01

### Added
- **Deterministic tab IDs**: Tabs now use `{type}:{identifier}` format (e.g., `editor:src/index.ts`) instead of random UUIDs — enables deduplication, shareable URLs, and cross-device persistence
- **Type-based URLs**: URLs reflect tab content — `/project/my-app/editor/src/index.ts`, `/project/my-app/chat/claude-agent-sdk/session-abc`
- **Backend workspace sync**: New `workspace_state` table (DB v10) with GET/PUT `/api/project/:name/workspace` endpoints — tab layout persists server-side with per-project debounce and latest-wins merge
- **Deep linking**: Opening a URL auto-restores workspace from server and focuses the target tab
- **Split-duplicate support**: Same file can open in multiple panels using `@panel-id` suffix on non-singleton tab types

### Changed
- **URL format**: From `/project/{name}/tab/{randomId}` to `/project/{name}/{type}/{path}` — old random-ID URLs gracefully ignored
- **Tab migration**: `migrateTabIds()` automatically converts old random tab IDs to deterministic format on project load
- **Singleton dedup**: Only `git-graph` and `settings` tabs are globally deduplicated; editor/chat/terminal tabs allow split duplicates

## [0.8.76] - 2026-04-01

### Fixed
- **SDK error messages**: 500/5xx server errors and 429 rate-limits now show correct user-facing messages instead of confusing "unknown API error" with debug instructions
- **Session title on resume**: Prioritize DB-stored title when resuming a chat session

## [0.8.75] - 2026-04-01

### Changed
- **Tunnel always enabled**: `ppm start` now always starts Cloudflare tunnel — `--share` flag deprecated (still accepted, no-op)

## [0.8.74] - 2026-04-01

### Fixed
- **Cloud WS reconnect loop**: Stale WebSocket closure handlers from replaced connections no longer reset module state
- **Cloud WS auth race**: Delay heartbeat/queue flush 500ms after auth to let server complete async DB auth — prevents 4002 rejection

## [0.9.0-beta.10] - 2026-03-31

### Merged from main (0.8.69 → 0.8.72)
- **Supervisor state machine**: States `running → paused → upgrading` with promise-based wait/resume
- **Cloud WebSocket client**: Persistent WS connection replacing HTTP heartbeat — auto-reconnect with backoff
- **Remote commands via Cloud**: Supervisor handles restart/stop/upgrade/resume/status via Cloud WS
- **Pin/Save sessions**: Pin important chat sessions to top of history — persisted in DB across devices
- **Editor breadcrumb scrolling**: Enable scrolling in breadcrumb dropdown menus

## [0.9.0-beta.9] - 2026-03-31

### Merged from main (0.8.68)
- **Hot-reload timer leak**: Background polling timers (usage fetch, account refresh, cloud heartbeat) leaked on Bun `--hot` reload — module-level vars reset but old timers kept running. Moved timer refs to `globalThis` to survive reloads.

## [0.9.0-beta.8] - 2026-03-30

## [0.8.72] - 2026-03-31

### Added
- **Supervisor state machine**: States `running → paused → upgrading` with promise-based wait/resume. Supervisor pauses after 10 consecutive crashes, resumes via `ppm restart --force` or SIGUSR2
- **Cloud WebSocket client**: Persistent WS connection from supervisor to PPM Cloud replacing HTTP heartbeat — auto-reconnect with exponential backoff + jitter, 60s heartbeat, 50-message offline queue
- **Remote commands via Cloud**: Supervisor handles restart/stop/upgrade/resume/status commands received from Cloud WS
- **`ppm restart --force`**: Resume a paused supervisor (crashed too many times)
- **Status CLI state display**: `ppm status` shows paused/upgrading state with reason, timestamp, and last crash error

### Changed
- **Foreground mode removed**: `ppm start` no longer accepts `-f`/`--foreground` — always runs as supervised daemon
- **Heartbeat via WS**: Cloud heartbeat migrated from HTTP polling (5min) to WebSocket (60s), includes `appVersion`, `serverPid`, `uptime`

### Fixed
- **Upgrade failure recovery**: `selfReplace` failure now correctly resets state from "upgrading" back to "running" and notifies Cloud

## [0.8.71] - 2026-03-31

### Added
- **Pin/Save sessions**: Pin important chat sessions to always appear at the top of history, empty state, and session picker — persisted in DB across devices
- Mobile-friendly: pin/rename/delete buttons always visible on mobile, hover-reveal on desktop

### Fixed
- Fixed duplicate import in chat routes
- Fixed session action buttons misaligned when date column has variable width

## [0.8.70] - 2026-03-31

### Added
- **Recent chats on empty state**: When no tabs are open, show up to 5 recent chat sessions for quick access — click to reopen directly

## [0.8.69] - 2026-03-31

### Fixed
- **Auth 401 auto-retry**: Detect 401 errors returned as assistant text content (SDK doesn't always set error field) — refresh OAuth token and retry with fresh session automatically instead of showing raw error to user
- **Result-level 401 retry**: 401 in SDK result events now triggers token refresh + retry (previously only refreshed without retrying)

### Added
- **Account retry notification**: FE shows inline status when auth retry happens (e.g. "↻ Token refreshed — retrying with **Alex**...")
- **Session debug button**: Bug icon in chat toolbar copies session IDs + JSONL path to clipboard for quick debugging

## [0.8.68] - 2026-03-31

### Fixed
- **SDK process leak**: Prevent claude-agent-sdk subprocess leak on WS disconnect and cancel — cleanup timer now starts regardless of streaming state, orphaned sessions cleaned up in 30s, abortQuery fully teardowns subprocess

### Merged from main (0.8.65–0.8.67)
- **CSV cell word wrap**: Wrap toggle applies to CSV table cells
- **CSV inline editing**: Cell editor upgraded to auto-resizing textarea with multi-line support
- **Auto-upgrade port conflict**: Supervisor self-replace prevents crash-restart loop
- **Editor breadcrumb bar**: VSCode-style path breadcrumb with nested dropdown navigation
- **Editor toolbar**: Contextual actions — Markdown Edit/Preview, CSV Table/Raw, Word Wrap
- **CSV table preview**: `@tanstack/react-table` viewer with virtual scrolling and inline editing
- **Chat session titles**: Persist in PPM DB to prevent SDK from overwriting user-set titles
- **Chat abort error**: Suppress abort error toast on user cancel

## [0.9.0-beta.7] - 2026-03-27

### Merged from main
- **Usage polling dedup**: Concurrent `pollOnce` calls share single in-flight fetch
- **429 cooldown floor**: Min 60s cooldown on 429 responses
- **Browser preview tests**: Unit tests (12) + integration test (6) for tunnel routes

## [0.9.0-beta.6] - 2026-03-27

### Merged from main
- **Browser preview tab**: Localhost preview via per-port Cloudflare Quick Tunnels. Enter port → tunnel starts → iframe loads tunnel URL. Ghost cleanup every 30s. All tunnels killed on shutdown.
- **Voice input**: Mic button in chat, `Cmd+Shift+V` shortcut, command palette entry
- **Voice input stops on send**: Auto-stops recognition when message sent

## [0.9.0-beta.5] - 2026-03-27

### Merged
- Consolidated `feat/streaming-input-migration` into `beta`

## [0.9.0-beta.3] - 2026-03-26

### Added
- **Streaming input migration**: Chat system migrated from per-message `query()` to SDK-recommended persistent `AsyncGenerator` streaming input — follow-up messages `yield` into a single long-lived query instead of spawning new subprocesses
- **Message priority**: Follow-up messages support `now` (interrupt), `next` (queue, default), `later` priority via SDK `streamInput` — PriorityToggle UI visible during streaming
- **Image attachment support**: Messages can include base64 images (png/jpeg/gif/webp, max 5 images, max 5MB each) passed through to SDK `MessageParam` content blocks
- **Persistent event consumer**: `startSessionConsumer()` runs for session lifetime, processing events across multiple turns — replaces per-message `runStreamLoop()`

### Changed
- **Cancel = interrupt**: Cancel button now calls `query.interrupt()` (session stays alive) instead of `query.close()` (killed subprocess)
- **No more abort-and-replace**: Follow-up messages push into existing generator via `pushMessage()` instead of aborting current stream and starting new query
- **Crash auto-recovery**: Streaming session cleanup on crash, next message auto-recovers by creating new session

### Fixed
- **First-message images dropped**: Images on initial message now passed through `startSessionConsumer` to SDK
- **Double done event**: `yieldedDone` flag prevents duplicate done broadcast on session end
- **Retry channel leak**: Old message channel properly closed (`controller.done()`) before retry
- **abortQuery fallback cleanup**: Streaming session cleaned up when `interrupt()` unavailable

## [0.9.0-beta.2] - 2026-03-26

### Fixed
- **Chat input drops uploading files on send**: Pressing send while files are still uploading now queues the message and auto-sends once all uploads complete, instead of silently dropping in-progress attachments. Send button shows spinner when queued; clicking again cancels.
- **Ping interval leak**: `evictClient()` clears ping interval when broadcast error removes client
- **Black screen after closing all tabs**: Panel auto-close used `Object.keys(panels)` which counted keep-alive panels from other projects — last panel got removed, leaving empty grid. Now uses `grid.flat().length` to count only current-project panels. Added defensive recovery in PanelLayout for empty grid.

## [0.8.59] - 2026-03-26

### Fixed
- **Usage polling chain breaking permanently**: `startUsagePolling` recursive setTimeout chain now uses `Promise.race` with 60s timeout guard and `try/finally` — if `pollOnce` hangs or rejects, `scheduleNext` still runs
- **OAuth token refresh hanging forever**: `refreshAccessToken` fetch now has 15s `AbortSignal.timeout` — prevents blocking usage polling and auto-refresh when Anthropic OAuth is slow/unresponsive

### Changed
- **Account selector sustainability scoring**: Raise cap from 1.0 to 2.0 (scaled /2) so accounts with imminent weekly reset score higher than accounts with more remaining capacity but far-off resets

## [0.8.58] - 2026-03-26

### Fixed
- **Stale upgrade banner**: Banner showed old version (e.g. v0.8.56) even after upgrading past it. Route now compares availableVersion > currentVersion before returning. Supervisor clears stale availableVersion on startup.

## [0.8.57] - 2026-03-26

### Fixed
- **Self-replace port conflict**: Old supervisor's server held port while new supervisor tried to bind it, causing "port in use" crash. Now kills server/tunnel children and waits 500ms before spawning new supervisor.

## [0.8.56] - 2026-03-26

### Added
- **Account card footer**: Token expiry countdown and status label (long-lived/temp/expired/key) with color coding; hover for explanation

## [0.8.55] - 2026-03-26

### Added
- **Account management in Usage panel**: Add/Export/Import accounts directly from the Usage & Accounts panel — no more navigating to Settings
- **Account dialogs**: Extracted reusable Add, Export, Import dialog components
- **Horizontal account cards**: Account cards scroll horizontally with snap points when multiple accounts exist
- **Per-account export**: Export button on each OAuth account card opens export dialog with that account pre-selected
- **Default export password**: Export/import uses default password `ppm-hienlh` when password field left empty
- **Operation feedback**: Success message banner with 4s auto-dismiss after add/export/import operations
- **Image overlay**: Zoom preview overlay component for images (mermaid diagrams etc.)

### Fixed
- **SDK user message rendering**: System text in SDK-generated user messages (tool_result/task-notification XML) no longer renders as user chat bubbles
- **Hot-reload port check**: `bun --hot` reload no longer exits with "port in use" — detects hot-reload mode via globalThis flag
- **File listing order**: Command palette file listing uses BFS instead of DFS so root-level files appear before the limit

### Changed
- **Settings**: Removed Accounts category from settings (moved to Usage panel)

## [0.8.54] - 2026-03-25

### Added
- **Auto-upgrade feature**: Supervisor checks npm registry every 15min for new versions
- **Upgrade UI banner**: Dismissible banner with one-click upgrade button, dark mode support, 44x44px touch targets
- **Upgrade API**: `GET /api/upgrade` (status) + `POST /api/upgrade/apply` (install + supervisor self-replace)
- **`ppm upgrade` CLI**: `--check` flag for version check, auto-detects bun/npm install method
- **Supervisor self-replace**: After upgrade, spawns new supervisor → waits for PID in status.json → old exits gracefully
- **Integration tests**: 9 tests for upgrade service (compareSemver, checkForUpdate, API routes)
- **`PPM_HOME` env var**: Override `~/.ppm` directory for test isolation

### Fixed
- **Tests killing production PPM**: Test cleanup read shared `~/.ppm/status.json` and killed all PIDs including running prod. Now uses isolated temp dirs
- **SDK provider tests**: Fixed empty response assertion, missing `/tmp/my-project` dir, success subtype with 0 turns
- **Account service tests**: `importEncrypted()` made async but tests didn't await — added async/await + updated return type
- **Push routes test**: VAPID key empty due to DB reset by other tests — added `beforeEach` to reinit

### Changed
- **Test isolation**: `supervisor-resilience` and `daemon-tunnel-reuse` tests use `PPM_HOME` temp dirs instead of shared `~/.ppm`

## [0.8.53] - 2026-03-25

### Added
- **Process supervisor**: Long-lived parent process manages server + tunnel children with auto-restart on crash (exponential backoff 1s→60s, resets after 5min stable)
- **Tunnel resilience**: Auto-respawn cloudflared on death, extract new URL, sync to cloud immediately
- **Server health watchdog**: GET /api/health every 30s, kills hung server after 3 consecutive failures
- **Tunnel URL probe**: GET tunnelUrl/api/health every 2min, regenerates tunnel after 2 failures
- **SIGUSR2 graceful restart**: `ppm restart` signals supervisor to restart server only (tunnel stays alive, no backoff)
- **Count-based exception exit**: 3+ uncaught exceptions in 1 minute triggers exit for clean supervisor restart
- **Integration tests**: 8 tests covering supervisor spawn, crash recovery, SIGUSR2 restart, backoff behavior

### Changed
- **Daemon mode**: `ppm start` now spawns supervisor process instead of server directly
- **macOS autostart**: KeepAlive changed from conditional (SuccessfulExit=false) to unconditional
- **Linux autostart**: Restart policy changed from `on-failure` to `always`
- **`ppm stop`**: Kills supervisor PID first (cascades to children), 2s grace period
- **`ppm status`**: Shows supervisor PID and alive status
- **`ppm restart`**: Uses SIGUSR2 to supervisor for server-only restart

## [0.8.52] - 2026-03-25

### Fixed
- **Command palette IME conflict**: Double-Shift no longer falsely triggers command palette while typing with IME (Vietnamese Telex/VNI, Chinese, Japanese, Korean input methods). Tracks `compositionstart`/`compositionend` events and checks `e.isComposing`

## [0.8.51] - 2026-03-25

### Added
- **API Key / Token field**: New input in AI Settings to set a direct API key — overrides account rotation and env vars. Masked in responses (shows `••••` + last 4 chars)
- **Anthropic API proxy**: Forward Anthropic Messages API requests through PPM with account token rotation. Endpoints: `POST /proxy/v1/messages`, `POST /proxy/v1/messages/count_tokens`
- **Proxy settings UI**: Enable/disable proxy, manage auth key, view tunnel URL and request count
- **Proxy settings API**: `GET/PUT /api/settings/proxy` for proxy configuration
- **Auth priority**: Settings `api_key` > account token > shell env `ANTHROPIC_API_KEY` > block project .env
- **Proxy tests**: 18 integration tests for proxy API, 4 unit tests for buildQueryEnv priority, 3 unit tests for api_key masking

### Changed
- **Message list**: Removed unused pinned message feature

## [0.8.50] - 2026-03-25

### Fixed
- **Export token invalidation**: Export no longer auto-refreshes tokens by default — previously, every export called `refreshBeforeExport` which invalidated all previously shared tokens. Now opt-in via "Refresh tokens before export" toggle

### Added
- **Export refresh toggle**: New checkbox in export dialog — "Refresh tokens before export" (default off). Info box explains trade-offs: safe share (green) vs refresh-first (amber) vs full transfer (red)
- **Token test dialog** (dev-only): Test access token validity per account, simulate multi-round export with pre/post/exported token comparison. Hidden in production builds via `import.meta.env.DEV`
- **Test API endpoints** (dev): `POST /api/accounts/test-export`, `POST /api/accounts/test-raw-token`, `POST /api/accounts/:id/test-token`

## [0.8.49] - 2026-03-25

### Fixed
- **Auth error backoff**: `onAuthError` now uses 5-minute base cooldown (exponential up to 30min) instead of 1s rate-limit backoff — prevents rapid retry loops on dead/rejected accounts
- **No permanent disable**: Auth errors never permanently disable accounts — cooldown allows recovery from transient issues (subscription lapse, org changes, API hiccups)

## [0.8.48] - 2026-03-25

### Fixed
- **Account auth errors**: Use cooldown instead of permanent disable on `authentication_failed` / 401 — auth issues can be transient (subscription lapse, org changes, API hiccups)
- **SDK refresh safety**: Pass `disableOnFail=false` in SDK error handlers — prevents `refreshAccessToken` from disabling accounts as side effect during auto-retry

## [0.8.47] - 2026-03-25

### Fixed
- **Usage polling**: Use `ensureFreshToken()` in background usage poll — prevents 401 from expired tokens causing auto-fetch to always fail
- **Temp accounts**: Don't auto-disable temporary accounts (no refresh token) when token expires — they now expire naturally and get cleaned up after 7 days
- **Account export**: `refreshBeforeExport` no longer disables accounts as a side effect on refresh failure

## [0.8.46] - 2026-03-25

### Fixed
- **Account delete**: Replace `window.confirm()` with shadcn Dialog for delete confirmation — native confirm was silently blocked in WebView/embedded contexts

## [0.8.45] - 2026-03-25

### Fixed
- **Account export**: Keep refresh token on source machine when exporting with full transfer — auto-cleared only when token becomes invalid

## [0.8.44] - 2026-03-25

### Improved
- **Sticky user messages**: Rewrite as JS scroll-based pinned header with push-out transition (react-listview-sticky-header style) — CSS sticky didn't work with StickToBottom
- **Pinned bubble style**: Pinned header matches user bubble appearance (rounded, bordered, shadow, line-clamp-2, expand/collapse)
- **User bubble cleanup**: Remove wrapper div nesting, fork button now absolute top-right, eliminate extra bottom spacing
- **Horizontal overflow**: Fix always-visible horizontal scrollbar by moving overflow-x-hidden to StickToBottom wrapper

## [0.8.43] - 2026-03-25

### Fixed
- **Sticky user messages**: Only the last user message sticks to top — prevents multiple messages overlapping
- **npm package**: Exclude screenshot PNG files from published package

## [0.8.41] - 2026-03-25

### Improved
- **User chat bubble**: Full-width layout, 2-line collapse with expand/collapse, compact attachment chips
- **Sticky user messages**: Most recent user message sticks to top while scrolling through assistant responses
- **System tag rendering**: Claude system tags (`<system-reminder>`, `<claudeMd>`, etc.) rendered as collapsible badges instead of raw text
- **Markdown images**: Local file path images in assistant markdown now load via authenticated `/api/fs/raw` endpoint
- **Raw file endpoint**: New `GET /api/fs/raw?path=` for serving binary files (images, etc.)

### Refactored
- **Tunnel service**: Moved status file patching into service layer, cleaned up route handler

## [0.8.40] - 2026-03-24

### Fixed
- **Windows SDK hang**: Force `node` executable instead of `bun` for SDK subprocess on Windows to prevent hangs
- **Windows test-tool**: Re-exec `test-tool.mjs` via Git Bash on Windows

### Removed
- **SDK patch system**: Remove `patch-sdk.mjs` and runtime patching — no longer needed with upstream SDK fixes

## [0.8.39] - 2026-03-24

### Fixed
- **Binary frontend missing**: Compiled binary now ships with `web/` assets in archive (`.tar.gz`/`.zip`). Server looks for `web/` next to binary when running in compiled mode.
- **Windows install**: Fix TLS 1.2, SSL revocation, and download hang issues in PowerShell installer

## [0.8.38] - 2026-03-24

### Fixed
- **Binary daemon crash**: Compiled binary failed to spawn daemon — was passing `run script.ts` args which only work with `bun` runtime. Now detects compiled binary mode and spawns correctly.

## [0.8.37] - 2026-03-24

### Fixed
- **Intel Mac AVX crash**: Use baseline x64 builds that work on all Intel CPUs (no AVX requirement)
- **Linux ARM64**: Add `ppm-linux-arm64` binary for Raspberry Pi / ARM servers

## [0.8.36] - 2026-03-24

### Changed
- **Install script progress bar**: Show download progress during binary install
- **npm package size**: Exclude compiled binaries from npm tarball (154MB → ~20MB)

## [0.8.35] - 2026-03-24

### Fixed
- **Binary --version crash**: Fix `ENOENT: /$bunfs/package.json` error when running compiled binary — use static import instead of `readFileSync` so Bun embeds version at compile time
- **Install script upgrade check**: Check binary availability before downloading; show current vs new version and changelogs on upgrade; auto-add PATH to shell profile

## [0.8.34] - 2026-03-24

### Fixed
- **Remove stale YAML config references**: Update docs, help text, and architecture diagrams to reflect SQLite-based config storage — removes misleading `~/.ppm/config.yaml` references that could confuse users and AI assistants

## [0.8.33] - 2026-03-24

### Changed
- **Settings redesign**: Replace flat accordion with two-level iOS Settings-style navigation — quick-access settings (Device Name, Theme) at top, category drill-down (AI, Notifications, Accounts, Shortcuts) with back button. Scales infinitely without overflow.
- **Notifications grouped**: Push notifications and Telegram settings combined under single Notifications category
- **Open Chat shortcut**: Default changed from Cmd+Shift+L to Cmd+L

### Added
- **Auto-focus chat input**: Opening a new chat tab automatically focuses the message input

## [0.8.27] - 2026-03-24

### Changed
- **Temporary export/import**: Exported accounts no longer include refresh tokens — imported accounts are temporary (~1h access-only). Prevents token rotation conflicts between machines.
- **Temporary account UI**: Shows "Temporary" badge for accounts without refresh token, "Expired" badge when expired. Expired temporary accounts cannot be re-enabled.
- **Auto-cleanup**: Expired temporary accounts (no refresh token) are automatically deleted after 7 days.
- **Export warning**: Export dialog now explains that exported accounts are temporary and the importing machine should login directly for permanent access.
- **Invalid refresh token cleanup**: When refresh fails with `invalid_grant`, clears the refresh token so the account becomes temporary (same lifecycle rules apply: can't re-enable when expired, auto-deleted after 7 days)
- **Skip expired accounts in usage**: Expired temporary accounts are excluded from usage polling and usage panel — no wasted API calls or UI clutter

## [0.8.24] - 2026-03-24

### Fixed
- **Import token rotation**: After importing accounts, immediately refresh OAuth tokens so the importing machine owns fresh tokens. Source machine's tokens will be invalidated by Anthropic's rotation — warns user in UI.

## [0.8.23] - 2026-03-24

### Fixed
- **Stop disabling accounts on background refresh failure**: Startup and background auto-refresh no longer disable accounts when refresh fails — only actual query-time failures disable accounts. Prevents all accounts being disabled after server restart.
- **Better refresh error logging**: Log response body from Anthropic when token refresh fails (was only logging status code)
- **Token state diagnostic logging**: Log `token_expires_in` before each SDK query for debugging auth issues

## [0.8.22] - 2026-03-24

### Fixed
- **OAuth pre-flight token refresh**: Check token freshness before each SDK query and refresh proactively if expired or expiring within 60s
- **Auto-refresh on startup**: Run token refresh check immediately on server start instead of waiting 5 minutes for first interval
- **OAuth auto-refresh on auth failure**: Automatically refresh expired OAuth token and retry when SDK returns `authentication_failed`, instead of just showing error to user

## [0.8.21] - 2026-03-24

### Fixed
- **OAuth auto-refresh on auth failure**: Automatically refresh expired OAuth token and retry when SDK returns `authentication_failed`, instead of just showing error to user

## [0.8.20] - 2026-03-24

### Fixed
- **SDK patch resolution**: Use `fileURLToPath` instead of `new URL().pathname` for cross-platform SDK path resolution; add debug logging for bunx SDK resolution

## [0.8.19] - 2026-03-24

### Fixed
- **SDK patch for bunx**: Apply SDK patches (drain, await prompt, readline) at runtime before server start — `bunx` skips `postinstall` hooks so patches were never applied

### Changed
- **Settings UI**: Redesign from accordion to tabbed navigation (General, AI, Notifs, Accounts, Keys) with scroll areas and About section showing version

## [0.8.18] - 2026-03-24

### Fixed
- **Restart reliability**: Kill orphan processes holding the port via `lsof`/`netstat` (cross-platform), not just the PID from status.json — fixes restart failures when old server process outlives its PID record

## [0.8.17] - 2026-03-24

### Changed
- **Account settings UI**: Add "Lowest usage" option to strategy selector (BE validation + FE type + dropdown)

## [0.8.16] - 2026-03-24

### Changed
- **Keyboard shortcuts**: Git Graph default `⌘G` (was `⌘⇧G`), Terminal default `⌘'` (was `` ⌘` ``)
- **Command palette**: Show keyboard shortcut badges on action commands

## [0.8.15] - 2026-03-24

### Fixed
- **Usage polling reliability**: Replace `setInterval` with recursive `setTimeout` to prevent overlap and timer death from unhandled async rejections; wrap `pollOnce` in try/catch

### Added
- **Lowest-usage account strategy**: New `lowest-usage` routing strategy picks account with lowest 5-hour utilization, skips accounts at 100% weekly/5hr, falls back gracefully when all exhausted

## [0.8.14] - 2026-03-24

### Fixed
- **CLI error logging**: Always read stderr (even on exit code 0), log error event content to server logs for Windows CLI debugging

## [0.8.13] - 2026-03-24

### Added
- **Device name setting**: Editable device name in Settings UI — updates page title and syncs to PPM Cloud

## [0.8.12] - 2026-03-23

### Added
- **Execution mode setting**: Configurable `execution_mode` (sdk/cli) in Settings → AI Provider — replaces hardcoded Windows platform check

### Changed
- **claude-agent-sdk**: Bump from 0.2.76 to 0.2.81

## [0.8.11] - 2026-03-23

### Fixed
- **Windows dev workflow**: Replace shell `&` with `concurrently` for cross-platform dev script, run dev:server in foreground, use `--profile dev` for SQLite-based config
- **PowerShell daemon**: Fix `ArgumentList` rejecting empty strings by stripping trailing empties and using `_` placeholder

## [0.8.10] - 2026-03-23

### Fixed
- **Block project .env poisoning**: All auth env vars (`ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`) are now explicitly set in SDK subprocess env — prevents Claude SDK from falling back to project `.env` which may contain unrelated/invalid keys (root cause of indefinite SDK hang)

## [0.8.9] - 2026-03-23

### Added
- **Base URL setting**: Configurable `base_url` in Settings → AI Provider, injected as `ANTHROPIC_BASE_URL`. Overrides shell env.

### Changed
- **Auth env priority**: PPM settings (accounts + base_url) > shell env. Project `.env` no longer read — prevents conflict with projects that use Claude API directly.

### Fixed
- **Env var diagnostics**: Timeout and error messages guide users to check `ANTHROPIC_API_KEY`/`ANTHROPIC_BASE_URL` env vars with exact debug commands
- **Auth source logging**: Log which source each auth var comes from — helps diagnose SDK hangs

## [0.8.6] - 2026-03-23

### Fixed
- **Actionable timeout error**: Timeout error now shows project path, exact `claude -p "hi"` debug command, and steps to check hooks/MCP/settings
- **SDK lifecycle logging**: All SDK `system` events (hook_started, init, etc.) now logged with full JSON — helps diagnose where SDK hangs

## [0.8.5] - 2026-03-23

### Fixed
- **Diagnostic error messages for project-specific failures**: When SDK returns `assistant error: unknown`, error now includes project path and exact `claude` CLI command to run for diagnosis
- **Full SDK event dump on error**: Log complete assistant message JSON for debugging (visible in server logs)
- **Removed broken session retry**: Retry-as-fresh-session didn't help since fresh sessions also fail for the same project — removed to avoid masking the real error

## [0.8.4] - 2026-03-23

### Fixed
- **Poisoned session auto-recovery**: When resuming an existing SDK session fails with an assistant error (e.g. `unknown`), automatically retry as a fresh session instead of hanging for minutes — fixes projects stuck on a bad session

## [0.8.3] - 2026-03-23

### Fixed
- **WSL timeout diagnostics**: Connection timeout error now detects WSL environment and suggests specific DNS/proxy troubleshooting steps
- **No-credentials warning**: Log warning when no account and no API key in env — helps diagnose why SDK subprocess hangs

## [0.8.2] - 2026-03-23

### Fixed
- **Heartbeat during SDK connection**: Keep "Connecting... (Xs)" indicator alive until real content arrives — previously stopped by `account_info` event, causing misleading "thinking" state during 3-minute SDK failures
- **Unknown API error hint**: "API error: unknown" now shows actionable guidance (check connectivity, re-add account, new session)

## [0.8.1] - 2026-03-23

### Fixed
- **Silent timeout on account decrypt failure**: When all account tokens fail decryption (e.g. different machine key in WSL), now shows actionable error instead of 120s silent timeout
- **SDK error extraction**: Use `errors: string[]` array per SDK spec instead of non-existent singular `error` field — previously swallowed error details
- **Assistant message error detection**: Handle `SDKAssistantMessage.error` field for `authentication_failed`, `billing_error`, `rate_limit`, `server_error` per SDK spec
- **Empty success detection**: Detect SDK returning `success` with 0 turns and no content as silent failure, surface guidance to user
- **Network error hints**: Add WSL-specific hints for ConnectionRefused, auth failures, and connectivity issues

## [0.8.0] - 2026-03-23

### Added
- **Permission mode selector**: 4 Claude Code modes (default/acceptEdits/plan/bypassPermissions) — per-session sticky mode with Shift+Tab cycling
- **System prompt customization**: Global "Additional Instructions" textarea in AI Settings, threaded to SDK
- **PreToolUse hook for permissions**: In-process hook handles tool approval for non-bypass modes — surfaces approval requests to frontend via WebSocket
- **Git graph overhaul**: Modular components, infinite scroll, and lane recycling for improved performance

### Improved
- **Permission mode defaults**: Global default permission mode configurable in AI Settings
- **Config validation**: System prompt max 10K chars, invalid permission_mode auto-sanitized
- **Windows CLI fallback**: `--append-system-prompt` flag support

### Fixed
- **Mode selector dropdown**: Click-outside handler no longer closes dropdown before selection registers
- **QR code dark theme**: White background with color-scheme:light to prevent dark mode inversion
- **Cloud sign-in from UI**: Device code flow for web-based cloud login
- **Cloud unlink/logout**: Confirm dialogs to prevent accidental disconnection

## [0.7.36] - 2026-03-23

### Added
- **Cloud & Share popover**: New unified popover in project bar replacing old Share button — sign in to PPM Cloud, link device, share tunnel, view QR code, open cloud dashboard — all in one place
- **Cloud server API**: `/api/cloud/status`, `/api/cloud/login`, `/api/cloud/link`, `/api/cloud/unlink` endpoints for web UI integration
- **Auto-share on link**: Linking device auto-starts tunnel if not already sharing

### Improved
- **Project bar cleanup**: Extracted 180+ lines of share logic into dedicated `cloud-share-popover.tsx` component

## [0.7.35] - 2026-03-23

### Improved
- **Cloud link auto-sync**: `ppm cloud link` detects active tunnel and sends heartbeat immediately — device shows online on cloud dashboard without restart

## [0.7.34] - 2026-03-23

### Added
- **Device code login**: `ppm cloud login --device-code` for remote terminals (PPM terminal, SSH, headless). Enter 6-char code at ppm.hienle.tech/verify from any browser.
- **Auto-detection**: CLI auto-picks browser flow on desktop, device code flow on remote sessions. Falls back to device code if browser fails.

## [0.7.33] - 2026-03-23

### Fixed
- **Cloud sync from UI**: Share button in web UI now triggers cloud heartbeat sync (previously only CLI `--share` flag worked)
- **Heartbeat cleanup**: Stopping tunnel from UI properly cleans up cloud heartbeat interval

## [0.7.32] - 2026-03-23

### Added
- **PPM Cloud CLI**: `ppm cloud login/logout/link/unlink/status/devices` — connect PPM instances to PPM Cloud for device registry + tunnel URL sync
- **Auto-sync heartbeat**: `ppm start --share` automatically syncs tunnel URL to cloud every 5 minutes if device is linked
- **Cloud URL config**: `ppm config set cloud_url <url>` to use custom cloud instance

### Security
- Cloud auth files (`cloud-auth.json`, `cloud-device.json`) restricted to owner-only (chmod 0o600)
- XSS prevention in OAuth callback HTML
- Heartbeat interval cleanup prevents duplicate timers on restart

## [0.7.31] - 2026-03-23

### Improved
- **Restart message**: updated PPM terminal hint to "wait for auto-reconnect" instead of "reload the page" since web client reconnects automatically

## [0.7.30] - 2026-03-23

### Fixed
- **Restart from PPM terminal**: worker and restart command now ignore SIGHUP — killing the old server destroys the terminal PTY which sends SIGHUP to the process group, previously killing the worker before it could spawn the new server

## [0.7.29] - 2026-03-22

### Added
- **Auto-start on boot**: `ppm autostart enable/disable/status` registers PPM to start automatically via OS-native mechanisms — macOS launchd, Linux systemd, Windows Registry Run key
- **Cross-platform support**: auto-detects compiled binary vs bun runtime, resolves paths correctly on all platforms
- **VBScript hidden wrapper**: Windows auto-start runs PPM without visible console window
- **GitHub Actions CI**: test matrix for macOS, Linux, and Windows with unit + integration tests

### Technical
- 2-layer architecture: generator (pure functions, testable) + register (OS interaction)
- 40 unit tests + 20 integration tests (platform-specific with `describe.if`)
- KeepAlive/Restart-on-failure for crash recovery on all platforms

## [0.7.28] - 2026-03-22

### Added
- **Secure account export/import**: password-encrypted backup (scrypt + AES-256-GCM), selective account export, auto-refresh tokens before export
- **Import dialog**: inline error display for wrong password or corrupted backup

### Improved
- **Account cards**: compact 2-row layout, usage % inline, singular/plural "req(s)"
- **Test isolation**: bunfig.toml preload ensures all tests use in-memory DB (no more production DB writes)

### Fixed
- **Cross-machine account import**: tokens now properly re-encrypted with local machine key
- **Usage refresh spinner stuck**: refresh button no longer hangs when token decrypt fails

## [0.7.27] - 2026-03-22

### Fixed
- **Restart from PPM terminal**: restart spawns a detached worker process so it completes even when the server (and its terminals) are killed mid-restart
- **Restart result visibility**: restart command now polls for the worker's result and displays it inline; pre-restart message warns PPM terminal users to wait and reload
- **Restart server script path**: saved in `status.json` during `ppm start` to avoid ephemeral `bunx` cache path issues

## [0.7.26] - 2026-03-22

### Fixed
- **First message stuck on "thinking"**: send `streaming_status` immediately before `resumeSession` so FE gets heartbeat feedback even when SDK session lookup is slow
- **WS message silently dropped**: queue messages sent while WebSocket is still CONNECTING, flush on open instead of dropping

### Improved
- Added timing logs for `resumeSession`, `runStreamLoop` start, first SDK event delay, and all dropped `safeSend` events for easier debugging

## [0.7.25] - 2026-03-22

### Fixed
- **Git status mobile scroll**: file rows no longer accidentally open context menu while scrolling — tap opens diff, long-press (~400ms) opens action menu, with `select-none` to prevent text selection

## [0.7.24] - 2026-03-22

### Fixed
- **"In use" badge removed**: removed redundant "In use" label from active account card in usage panel
- **Scroll-to-bottom button overlap**: floating button no longer overlaps the chat input area

## [0.7.23] - 2026-03-22

### Fixed
- **Restart from PPM terminal**: restart command now spawns a detached worker process so it survives when the old server (and its terminals) are killed — previously running `ppm restart` inside a PPM terminal would kill the restart process itself before the new server could be spawned, causing persistent 502
- **Restart server script path**: save server entry script path in `status.json` during `ppm start` so restart always uses the stable installed location instead of a potentially ephemeral `bunx` cache path

## [0.7.22] - 2026-03-22

### Fixed
- **Mobile nav horizontal scroll**: tabs now scroll horizontally when many are open — added `min-w-0` to flex containers so `overflow-x-auto` works correctly

## [0.7.21] - 2026-03-22

### Improved
- **Usage refresh UX**: account cards stay visible during refresh instead of hiding behind "Loading..." text; changed accounts flash with a highlight animation for 1.5s so users can easily spot updated values

## [0.7.20] - 2026-03-22

### Fixed
- **Usage panel initial flash**: panel no longer briefly shows single-account view before loading multi-account cards
- **Usage panel reload**: clicking refresh now correctly re-fetches all account usages after server finishes polling Anthropic API, fixing race condition where stale DB snapshots were read before refresh completed
- **Clipboard API fallback**: export/import account data now works on mobile Safari — export falls back to file download, import shows a paste dialog when clipboard is unavailable
- **Duplicate account import**: import now skips accounts with matching email, not just matching ID — prevents duplicates when importing across devices

## [0.7.17] - 2026-03-22

### Changed
- **Merged usage & accounts panels**: combined the separate Accounts and Usage panels above chat input into a single "Usage & Accounts" panel with account controls (toggle, verify, profile) inline on each usage card
- **Consolidated action buttons**: Copy/Paste/Export/Import buttons in settings grouped into a "More" dropdown menu
- **Delete button**: replaced emoji `✕` with Lucide `X` icon
- **Touch targets**: increased icon button sizes for better mobile usability
- **Auto-dismiss toasts**: success/error messages in settings now auto-clear after 4 seconds
- **ON/OFF text → Switch**: quick panel account toggles now use consistent Switch component

### Fixed
- **Usage timestamp timezone**: SQLite `datetime('now')` returns UTC without `Z` suffix causing 7h offset in non-UTC timezones — now appends `Z` for correct parsing
- **Stale "last fetched" time**: usage refresh no longer shows old timestamp when data hasn't changed — `recorded_at` is touched on every successful fetch
- **Cascade delete**: deleting an account now removes its usage history snapshots from `claude_limit_snapshots`

## [0.7.16] - 2026-03-21

### Added
- **Account indicator on messages**: assistant messages now show `via <account label>` below the response when multi-account mode is active

## [0.7.15] - 2026-03-21

### Fixed
- **npm package**: exclude `.env.test` from published tarball

## [0.7.14] - 2026-03-21

### Added
- **Explorer gitignore dimming**: files/folders matched by `.gitignore` display at reduced opacity in the file tree
- **Multi-account E2E tests**: real AI call tests for SDK and CLI using token from `.env.test`; covers default auth, platform detection (macOS/Windows), and decrypt error handling

### Fixed
- **Explorer .env access**: removed hardcoded `.env` block from file tree, directory browser, and file read/write — `.env` files are now visible and editable like any other file

## [0.7.13] - 2026-03-20

### Fixed
- **Account decrypt crash on different machine**: `getWithTokens` now catches decrypt errors (mismatched `account.key`) and returns `null` instead of crashing the API

## [0.7.12] - 2026-03-20

### Fixed
- **Account list not loading**: use `Promise.allSettled` so one failing API call doesn't prevent accounts from showing

## [0.7.11] - 2026-03-20

### Fixed
- **Account export/import**: pass auth token in API calls (was using raw `fetch` without `Authorization` header)

## [0.7.10] - 2026-03-20

### Changed
- **Usage panel layout**: responsive grid (1–4 columns) replaces collapsible list for account usage cards
- **Usage data**: removed legacy fallback — each account shows only its own per-account data

### Removed
- **Health check polling**: removed `useHealthCheck` hook (5s `/api/health` ping + crash toast)

## [0.7.9] - 2026-03-20

### Added
- **Manual token input**: add Claude accounts via dialog — supports OAuth tokens (`claude setup-token`) and API keys with auto-detection
- **Per-account usage limits**: Usage Limits panel shows collapsible per-account sections with 5hr/weekly bars
- **Active account indicator**: chat header badge shows `[account label]`, account cards show "In use" badge and ring highlight
- **Inline usage bars**: compact 5h/Wk mini-bars on each account card in settings
- **API endpoints**: `GET /api/accounts/active`, `GET /api/accounts/usage`, `GET /api/accounts/:id/usage`, `POST /api/accounts`
- **DB migration v6**: `account_id` column on `claude_limit_snapshots` for per-account tracking

### Changed
- **Usage polling**: rewritten for multi-account with per-token 429 cooldown (respects `retry-after` header)
- **SDK env vars**: auto-detect token type — OAuth → `CLAUDE_CODE_OAUTH_TOKEN`, API key → `ANTHROPIC_API_KEY`

## [0.7.8] - 2026-03-20

### Fixed
- **AskUserQuestion answer text**: changed `text-accent` to `text-foreground` so the selected answer is clearly visible instead of muted

## [0.7.7] - 2026-03-20

### Fixed
- **Diff viewer loading forever**: `ResizeObserver` effect had empty deps `[]`, so it ran once at mount while the loading spinner was showing — `containerRef` was null, effect returned early, and Monaco never measured its container height after the API call completed; fixed by adding `loading`/`error` to the effect deps

## [0.7.6] - 2026-03-20

### Fixed
- **Diff viewer toolbar**: moved expand/word-wrap buttons into a fixed header bar (hidden on mobile); fixes toolbar being rendered outside the scroll container
- **Diff viewer empty state**: handles metadata-only diffs (file mode change, rename) where `parseDiff` returns no hunks — shows "No content changes" instead of blank screen

## [0.7.5] - 2026-03-20

### Added
- **Usage limit history (SQLite)**: Claude 5hr/weekly limit snapshots now persisted to `claude_limit_snapshots` table (migration v4) — inserts new row only when utilization or reset-time changes, auto-cleans records older than 7 days
- **Usage polling interval**: Changed from 60s to 2min; `GET /chat/usage?refresh=1` forces an immediate API fetch and waits before returning the fresh DB snapshot
- **FE reads from DB**: `refresh=0` reads latest snapshot directly from DB (no Anthropic API call); `refresh=1` waits for fresh fetch then reads DB

## [0.7.4] - 2026-03-20

### Added
- **Search: files to include filter** — filter search results by file/folder glob patterns (e.g. `*.ts`, `src/**`, `*.ts, *.tsx`); uses path-aware glob matching that supports `**` and path prefixes (unlike grep's `--include` which only matches filenames)
- **Search: replace input** — find & replace across files with "Replace All" button; applies the same case/word/regex options as the search query and shows replacement count on completion

## [0.7.3] - 2026-03-20

### Added
- **Mark as read**: `BellOff` button in chat toolbar clears notification badge for current session

### Fixed
- **Tab title badge timing**: Document title now updates immediately in background tabs using direct Zustand subscription instead of `useEffect` (which is throttled by browser when tab is hidden)
- **Tab title format**: Title now shows `{project} - {device} - PPM` pattern
- **Auto-clear on tab focus**: Notification badge clears automatically when switching back to browser or navigating to the active chat tab — no need to click the tab again
- **Left/right overflow badge direction**: Fixed incorrect badge side using `getBoundingClientRect()` instead of `offsetLeft` (which was relative to offsetParent, not scroll container)

## [0.7.2] - 2026-03-20

### Fixed
- **Tunnel URL sync**: `ppm start --share` tunnel URL now synced into `tunnelService` on daemon startup — Share button in web UI shows correct URL instead of treating tunnel as inactive and starting a duplicate

## [0.7.1] - 2026-03-20

### Fixed
- **Session rename persistence**: Use SDK `customTitle` field instead of volatile `summary` when listing/resuming sessions, so custom titles survive reloads
- **Session rename ID resolution**: Resolve PPM UUID → SDK session ID and pass project dir when renaming, ensuring SDK finds the correct session file
- **SDK crash recovery**: When SDK subprocess exits with code 1 during session resume, automatically retry as a fresh session instead of showing a cryptic error

## [0.7.0] - 2026-03-20

### Added
- **Notification system**: Zustand-based notification store with per-session tracking, unread counts in document title, and SVG favicon badge
- **Notification sounds**: 3 distinct Web Audio API tones — ascending chime (done), urgent alert (approval), soft triplet (question)
- **Notification badge colors**: red (approval_request), amber (question), blue (done) on tabs, project avatars, and scroll arrows
- **Telegram notifications**: Bot API integration with offline-only delivery, SSRF-safe bot token validation, HTML message formatting with deep links
- **Telegram settings UI**: Bot token + chat ID configuration with save/test buttons, test uses saved config when inputs empty
- **Settings accordion**: Collapsible sections for General, Notifications, Tunnel, Telegram, AI, and About
- **Tab overflow indicators**: Color-coded scroll arrows showing most urgent hidden notification type
- **Deep link support**: `?openChat=sessionId` query param to open/focus specific chat tabs
- **Database export/import**: Bulk export/import connections with deduplication, validation, and dropdown menu UI
- **Shared network utility**: Extracted `getLocalIp()` to `src/lib/network-utils.ts`

### Changed
- README simplified with concise quick-start guide

## [0.6.7] - 2026-03-19

### Added
- **QuestionCard component**: extracted standalone question UI with tabs, keyboard navigation (arrow keys, 1-9 quick select, Enter submit), custom "Other" input, proper light/dark mode contrast using primary color tokens
- **File browser picker**: consolidated `/api/fs/*` endpoints for command palette filesystem browsing

### Fixed
- **Project restore on reload**: URL project was ignored because effects overwrote the URL before `parseUrlState()` ran; now captures URL in a ref on mount
- **Command palette default order**: AI Chat option moved to top when no query entered
- **Light mode contrast**: QuestionCard replaced `accent` tokens (near-white in light mode) with `primary` for visible borders, selected states, and buttons

## [0.6.6] - 2026-03-19

### Added
- **Database management sidebar**: full CRUD for SQLite + PostgreSQL connections with color-coded groups, readonly enforcement, CLI commands (`ppm db list/add/remove/test/tables/schema/data/query`)
- **Unified database viewer**: generic `database-viewer.tsx` + `use-database.ts` hook — one viewer for all DB types via adapter pattern, auto-switches SQL dialect (PostgreSQL/SQLite)
- **Connection list tree UI**: dashed tree guide lines for groups and tables, inline table search filter, click-to-expand connections
- **Command palette DB search**: debounced search across cached tables (300ms, 2+ chars)
- **Tab data caching**: sessionStorage cache for instant table data display on page reload, with background refresh
- **Reload button**: toolbar button to force-refresh table data bypassing cache
- **Cached tables API**: `?cached=1` param for instant sidebar table loads without re-querying the database

### Fixed
- **SQLite cell update**: adapter now uses actual PK column instead of hardcoded `rowid`
- **Breadcrumb wrong table**: fixed race condition where `fetchTables` auto-selected first table before `initialTable` jump
- **Auth header missing**: database API calls now use shared `api` client with Bearer token
- **Stale closure in cell update**: `updateCell`/`executeQuery` pass explicit table args to avoid stale React closure
- **Tool card crash**: TodoWrite/AskUserQuestion cards crashed when SDK sent non-array input fields
- **Effort level "max"**: removed unsupported effort level, auto-downgrades to "high" on config load
- **Provider ID mismatch**: fixed stale "claude-sdk" references across routes, hooks, and tests
- **Test suite**: fixed all 19 test failures (isolation, flaky assertions, missing cloudflared skip)

## [0.6.4] - 2026-03-19

### Fixed
- **Login infinite reload**: keybindings API call fired before auth check, causing 401 → token removal → reload loop after SQLite migration
- **ApiClient reload guard**: added sessionStorage-based guard to prevent infinite reload loops from any pre-auth 401 response

## [0.6.3] - 2026-03-19

### Added
- **Customizable keyboard shortcuts**: new settings section with click-to-record UI, synced to server (SQLite) across browsers
- **New shortcuts**: Open Chat (`Mod+Shift+L`), Open Terminal (`` Mod+` ``), Open Settings (`Mod+,`), Git Graph (`Mod+Shift+G`), Git Status sidebar (`Mod+Shift+E`), Switch Project 1-9 (`Mod+1..9`)
- Locked shortcuts shown with lock icon, browser-reserved warning banner

### Fixed
- **Chat picker Enter key**: pressing Enter now selects the slash/file picker item instead of also sending the message

## [0.6.2] - 2026-03-19

### Added
- **PostgreSQL viewer**: connect to any PostgreSQL database via connection string, browse tables, edit cells (double-click), run SQL queries with CodeMirror (PostgreSQL dialect), paginated results
- **Command palette**: "PostgreSQL" action to open a new database viewer tab

## [0.6.1] - 2026-03-19

### Added
- **SQLite viewer**: open `.db`/`.sqlite`/`.sqlite3` files in dedicated viewer with table sidebar, TanStack Table data grid (double-click to edit cells), CodeMirror SQL editor, and paginated results
- **SQLite backend API**: `bun:sqlite`-powered endpoints for tables, schema, data, query execution, and cell updates with connection caching and auto-close
- **Tab auto-redirect**: editor tabs for SQLite files automatically switch to the SQLite viewer

### Fixed
- **SQLite viewer**: support absolute file paths (e.g. `~/.ppm/ppm.db`) in addition to project-relative paths

## [0.6.0] - 2026-03-19

### Added
- **Storage migration**: migrated all file-based storage (config, sessions, usage) to SQLite

## [0.5.21] - 2026-03-18

### Added
- **Share: local network URL** — share popover now shows a "Local Network" link (device IP + port) for same-network access, always visible without starting a tunnel
- **Share: separate Cloudflare section** — public tunnel URL shown under "Public (Cloudflare)" label with QR code, only after user clicks "Start Sharing"

## [0.5.20] - 2026-03-18

### Fixed
- **Build: relative outDir for Monaco plugin** — use relative `outDir` path (`../../dist/web`) instead of `resolve(__dirname, ...)` to fix Monaco editor worker plugin on Windows builds
- **PWA: increase cache size limit** — set `maximumFileSizeToCacheInBytes` to 15MB so large Monaco/worker bundles are cached by the service worker

## [0.5.19] - 2026-03-18

### Fixed
- **Cloudflare tunnel: WS handshake** — FE now sends `{ type: "ready" }` after `onopen`, server responds with status. Through Cloudflare tunnels, the server's `open`-handler message may not arrive because the end-to-end data path isn't fully established when the local WS opens. The roundtrip handshake ensures the path is working before sending connected/status confirmation.

## [0.5.18] - 2026-03-18

### Fixed
- **Cloudflare tunnel: WebSocket events not reaching FE** — switch from protocol-level `ws.ping()` to application-level JSON pings (Cloudflare can intercept protocol pings, masking dead connections). Disable `perMessageDeflate` to prevent compressed frame issues through tunnel proxy. Add diagnostic logging to `safeSend` to detect dropped messages.

## [0.5.17] - 2026-03-18

### Fixed
- **Windows: resume sessions that exist on disk** — when no explicit mapping but `getSessionMessages()` finds messages, use PPM UUID for `--resume` (session was created with that ID). Prevents losing conversation context when resuming old sessions via CLI fallback

## [0.5.16] - 2026-03-18

### Fixed
- **Windows: fix `--resume` with non-existent session** — only pass `--resume` to CLI when a confirmed session mapping exists (from a previous `system/init` event). Previously, failed first messages (ENOENT, TypeError) incremented `messageCount` but never saved a mapping, causing subsequent messages to `--resume` with a PPM UUID the CLI doesn't recognize

## [0.5.15] - 2026-03-18

### Fixed
- **Windows: surface CLI errors to frontend** — read all stderr (not just first 500 chars), extract actual error message from end of output, yield as error event so frontend shows real crash reason instead of silent failure

## [0.5.14] - 2026-03-18

### Fixed
- **Windows: `claude` .cmd resolution** — `Bun.spawn` can't resolve `.cmd` wrapper scripts (npm globals) directly. Now spawns via `cmd /c claude` so Windows shell resolves PATH correctly

## [0.5.13] - 2026-03-18

### Fixed
- **Windows: simulated token streaming** — CLI `stream-json` only emits complete `assistant` messages (no per-token deltas). Now synthesizes `stream_event` / `content_block_delta` events in ~30-char chunks so FE gets smooth typing effect instead of all text appearing at once

## [0.5.12] - 2026-03-18

### Fixed
- **Windows: direct CLI fallback for chat** — on Windows, bypass SDK `query()` (broken due to Bun subprocess pipe buffering) and spawn `claude -p --verbose --output-format stream-json` directly. Same event format, same features — streaming, tools, session resume all work
- Removed SDK timeout/diagnostic code (no longer needed with direct CLI fallback)

## [0.5.11] - 2026-03-18

### Fixed
- **SDK 30s timeout with diagnostics** — if SDK query produces no events within 30s, auto-closes the query, runs a direct `claude -p` test, and shows a clear error to the user instead of hanging forever
- **Better error messages** — timeout error suggests using `ppm chat` (terminal) or Node.js as workaround for Bun+Windows SDK issue

## [0.5.10] - 2026-03-18

### Added
- **SDK diagnostic logging** — logs `claude --version` output, auth env var status (SET/unset) before each query; helps identify why SDK hangs on Windows

## [0.5.9] - 2026-03-18

### Fixed
- **Windows: SDK query hangs silently** — provide fallback `cwd` (home directory) when no project selected; undefined cwd caused SDK subprocess to fail on Windows daemons
- **Better SDK diagnostics** — log claude CLI path check, full error stack on failure; helps debug Windows daemon PATH issues

## [0.5.8] - 2026-03-18

### Fixed
- **Windows: Claude SDK chat not connecting** — stopped unconditionally clearing `ANTHROPIC_API_KEY` env var; now only neutralizes keys found in project `.env` files (prevents .env poisoning without breaking API key auth users)
- **Chat connection timeout** — added 120s timeout for SDK first response; shows clear error message instead of spinning forever

### Added
- **Share tunnel from UI** — Share button in project bar starts Cloudflare tunnel with QR code and copy URL
- **Tunnel API** — `GET/POST /api/tunnel` endpoints to check status, start, and stop tunnels

## [0.5.7] - 2026-03-18

### Fixed
- **Windows: PowerShell Start-Process rejects same file for stdout/stderr** — use separate `.err.log` for stderr redirect

## [0.5.6] - 2026-03-18

### Added
- All CLI commands now print PPM version before execution for easy version verification

## [0.5.5] - 2026-03-18

### Fixed
- **Windows: PowerShell Start-Process fails with empty config arg** — filter empty strings from daemon spawn arguments

## [0.5.4] - 2026-03-18

### Fixed
- **Windows: daemon process dies when parent exits** — use PowerShell `Start-Process` for truly detached daemon and tunnel processes on Windows
- **Windows: `ppm status -a` / `stop -a` crash** — replaced `pgrep` (Unix-only) with `wmic` on Windows
- Daemon startup now verifies child process is alive after 500ms — shows clear error + suggests `-f` if daemon fails

## [0.5.3] - 2026-03-18

### Added
- `ppm status -a` — list all PPM and cloudflared system processes (tracked + untracked)
- `ppm stop -a` — kill all PPM and cloudflared processes including orphan/zombie ones
- Terminal light theme support — xterm colors follow system/user theme setting
- Git status panel: dropdown actions, `onNavigate` callback for mobile drawer auto-close
- Diff viewer: force inline mode on mobile (<768px), ResizeObserver for dynamic height
- Cross-platform `basename()` utility in `@/lib/utils`

### Fixed
- Panel grid was column-major (`grid[col][row]`) — corrected to row-major (`grid[row][col]`)
- Panel split directions (horizontal adds column within row, vertical adds new row)
- Mobile textarea auto-resize using correct ref (`mobileTextareaRef`)
- Attachment chips moved inside input container for better alignment
- Resize handle thickness reduced (2→1) for cleaner look
- `init` command: use `path.basename()` instead of manual split
- Server daemon spawn: use `path.resolve()` for `import.meta.dir` path join
- Remove leftover SDK debug `console.log` statements

### Changed
- Config service: added diagnostic logging for config search path resolution
- `MAX_ROWS` increased from 2 to 3
- Panel layout orientations swapped: outer=vertical (rows), inner=horizontal (columns)

## [0.5.2] - 2026-03-18

### Added
- Context window usage percentage (Ctx:N%) in chat header bar
- SDK rate-limit and cost events write directly to backend cache

### Fixed
- Windows: path separator in project resolution (`/` → `path.sep`)
- Windows: session resume hangs when session not found in SDK history
- Usage detail panel shows "No data" even when badge has data (unified to single REST polling source)

### Changed
- Usage data flows through single backend cache instead of dual WS + REST paths
- Frontend only polls REST endpoint for usage (removed WebSocket mergeUsage path)

## [0.5.1] - 2026-03-18

### Added
- Sidebar tabs auto-hide text when width < 240px (icons only)
- Auto-refresh file tree on window focus (TODO: fs.watch for real-time)
- Drag-and-drop project reorder on desktop, move up/down on mobile
- Test notification button in settings
- Mobile drawer settings tab (replaces history), project sheet settings button works
- Push notification error feedback with 5s timeout on service worker

### Fixed
- Tab bar bottom border alignment with -mb-px overlap
- Close button on toast notifications
- Remove bug report icon from chat toolbar
- Push subscribe infinite loading in dev mode (service worker timeout)

## [0.5.0] - 2026-03-18

### Added
- **Thinking block**: Stream Claude's extended thinking in collapsible block (auto-collapse when done)
- **Fork/Rewind**: Retry from any user message — forks session, opens new tab with full history
- **Streaming status**: "Thinking... (5s)" with elapsed timer, adaptive warning threshold
- **Command palette "Ask AI"**: No results → Enter sends query to new chat tab
- **Usage auto-polling**: BE fetches every 60s with retry, FE reads cache with `lastFetchedAt` timestamp
- **Mobile bottom sheet**: Command palette as bottom sheet on mobile, + button opens it
- **Scroll to bottom**: Floating button when user scrolls up, auto-stick-to-bottom with use-stick-to-bottom
- **Prompt-kit input**: Rounded container with textarea + action bar, compact on mobile

### Fixed
- WS race condition: entry.ws null during reconnect → all stream events dropped
- Always send `done` from stream loop finally block (prevents infinite spinner)
- Child tool_results from subagent user messages now yielded correctly
- React re-render: new parent object on children update for shallow comparison
- ThinkingIndicator: show only after tool_result, not while tool running
- Settings button opens sidebar tab instead of creating new tab
- 429 rate limit on usage API handled gracefully
- Global BugReportPopup via custom event

## [0.4.5] - 2026-03-17

### Fixed
- Windows: graceful shutdown — Ctrl+C kills cloudflared + releases port
- Windows: `ppm stop` kills orphan cloudflared.exe via taskkill
- Windows: cloudflared tunnel uses 127.0.0.1 instead of localhost (IPv6 mismatch)
- npm package size reduced from 79MB to ~580KB

## [0.4.2] - 2026-03-17

### Added
- Subagent/tool hierarchy: Agent/Task tool cards show nested child tools (Bash, Read, etc.)
- Child events streamed with `parentToolUseId` and grouped under parent Agent card
- Collapsible subagent container with accent border and step counter
- Follow-up messages sent immediately (cancel + send) instead of queuing until done

### Fixed
- Tool status indicators (spinner/checkmark) now correctly reflect completion state
- `pendingToolCount` no longer incremented for subagent child tools
- Top-level tool_results extracted directly from SDK `user` messages
- Windows: cloudflared binary download (`.exe` support)
- Windows: static file serving replaced hono serveStatic with Bun.file() for path compatibility

## [0.4.1] - 2026-03-17

### Fixed
- Command palette crash when initialQuery is not a string (TypeError: q.startsWith)
- Reset paletteInitialQuery on all keyboard triggers (Shift+Shift, F1)
- Disable Monaco editor diagnostics (semantic, syntax, suggestions) for JS/TS
- Windows support for cloudflared binary download

## [0.4.0] - 2026-03-17

### Added
- Resizable sidebar (200-600px, persisted to localStorage)
- Settings tab in sidebar (replaces history tab)
- Command palette: F1, Shift+Shift, double-click/right-click tab bar
- Filesystem file browser: type `/` or `~/` in command palette to browse any file
- `/api/fs/list`, `/api/fs/read`, `/api/fs/write` endpoints (cross-platform, Node.js fs)
- Editor supports opening external files (absolute paths outside project)
- Shared MarkdownRenderer component with table scroll, link handling, file path detection
- Clickable inline code: file names like `config.ts` are underlined and open in editor
- Smart file open: 1 match opens directly, multiple matches open command palette
- Middle-click on tab closes it
- Chat toolbar: unified History, Config, Usage in single row with exclusive panels
- History panel search input + refresh button
- Compact AI settings for chat panel
- Cmd/Ctrl+S prevents browser save dialog

### Changed
- Sidebar tab: History replaced with Settings
- Tab bar: + button opens command palette instead of dropdown menu
- Tab bar: + button inside scroll area, sticky when overflow
- Settings removed from panel tabs (now in sidebar only)
- External links in markdown open in new browser tab (target=_blank)
- Tables in markdown auto-scroll horizontally on overflow
- Removed toolbar from code editor and diff viewer

### Fixed
- Text selection preserved on mouse up (onMouseDown for panel focus)
- Double-click text selection in chat (skip re-render if panel already focused)
- Inline code file detection: split around `<pre>` blocks for correct matching

## [0.3.0] - 2026-03-17

### Added
- Project Switcher Bar: 52px non-collapsible sidebar with project avatars and quick-access buttons
- Project color customization with 12-color palette + custom hex input
- Project drag-to-reorder (PATCH /api/projects/reorder endpoint)
- Mobile ProjectBottomSheet for project switching on touch devices
- Sidebar tab system: Explorer, Git, History (replaces dropdown)
- Chat history panel in sidebar
- Smart project initials with collision detection
- EmptyPanel quick-open buttons for new workspaces
- Device name badge on mobile

### Changed
- Migrated code editor from CodeMirror 6 to Monaco Editor (@monaco-editor/react)
- Migrated diff viewer to Monaco DiffEditor
- Thin scrollbar styling (5px webkit, scrollbar-width:thin Firefox)
- Removed obsolete tab types: projects, git-status (consolidated into sidebar)

### Fixed
- Keep-alive workspace switching: per-project grid snapshots preserve DOM and tab state
- Chat tab reads projectName from own metadata instead of global activeProject
- Chat provider ID default corrected: "claude-sdk" → "claude"

## [0.2.4] - 2026-03-17

### Added
- Project Switcher Bar: narrow 52px left sidebar with project avatars and quick-access buttons
- Project color customization with 12-color palette + custom hex input
- Project drag-to-reorder functionality (PATCH /api/projects/reorder endpoint)
- Mobile ProjectBottomSheet for project switching on touch devices
- Keep-alive workspace switching: hides/shows instead of unmounting, preserves xterm DOM across projects
- Sidebar tab system with Explorer, Git, and History tabs (replaces dropdown tabs)
- Chat history panel component for browsing past chat sessions from sidebar
- Smart project initials with collision detection (1-char, 2-char, or index fallback)

### Changed
- Migrated code editor from CodeMirror 6 to Monaco Editor (@monaco-editor/react)
- Upgraded diff viewer to Monaco diff viewer for better syntax highlighting
- Removed obsolete tab types: projects, git-status (consolidated into sidebar)
- Alt+Z keyboard shortcut for word wrap toggle in editor and diff viewer
- Improved editor performance on large files with Monaco's efficient rendering

### Technical
- New endpoints: PATCH /api/projects/reorder, PATCH /api/projects/:name/color
- Updated Project interface with optional color field
- New utility modules: project-avatar.ts (initials), project-palette.ts (color palette)
- UI components: ProjectBar, ProjectBottomSheet, ChatHistoryPanel

## [0.2.3] - 2026-03-16

### Changed
- Replace ccburn CLI with native OAuth API fetch for usage limits (700ms vs 3-5s)
- Health check uses WebSocket instead of HTTP polling (avoids browser 6-conn limit)
- Usage tracking separated into independent `useUsage` hook with auto-refresh

### Removed
- `ccburn` dependency (no longer needed)

## [0.2.2] - 2026-03-15

### Added
- Single source of truth for version (`src/version.ts` reads from `package.json`)
- Version shown in daemon start output

### Fixed
- Version no longer hardcoded in multiple files

## [0.2.1] - 2026-03-15

### Added
- `ppm logs` command — view daemon logs (`-n`, `-f`, `--clear`)
- `ppm report` command — open GitHub issue pre-filled with env info + logs
- Daemon stdout/stderr written to `~/.ppm/ppm.log`
- Frontend health check — detects server crash, prompts bug report
- Sensitive data (tokens, passwords, API keys) auto-redacted from logs
- `/api/logs/recent` public endpoint for bug reports

## [0.2.0] - 2026-03-15

### Added
- `--share` / `-s` flag — public URL via Cloudflare Quick Tunnel
- Default daemon mode — `ppm start` runs in background
- `--foreground` / `-f` flag — opt-in foreground mode
- `ppm status` command with `--json` flag and QR code
- `ppm init` — interactive setup (port, auth, password, share, AI settings)
- Auto-init on first `ppm start`
- Non-interactive init via flags (`-y`, `--port`, `--auth`, `--password`)
- `device_name` config — shown in sidebar, login screen, page title
- `/api/info` public endpoint (version + device name)
- QR code for share URL in terminal
- Auth warning when sharing with auth disabled
- Cloudflared auto-download (macOS .tgz + Linux binary)
- Tunnel runs as independent process — survives server crash
- `ppm start --share` reuses existing tunnel if alive

### Changed
- `ppm start` defaults to daemon mode (was opt-in)
- Status file `~/.ppm/status.json` replaces `ppm.pid` (with fallback)
- `ppm stop` kills both server and tunnel, cleans up files

## [0.1.6] - 2026-03-15

### Added
- Configurable AI provider settings via `ppm.yaml`, API, and UI
- Chat tool UI improvements, diff viewer, git panels, editor enhancements

### Fixed
- Global focus-visible outline causing blue ring on all inputs
- Unified input styles across app
