# ppm/350: questions keep decision cards open

Base: live `f0a43061226db3325139ccc1074eac31feab065f`.
Branch: `fix/ppm350-reply-keeps-card-open`.

## Behavior

Text replies on needs_decision/urgent cards create durable follow-up requests without marking the decision answered. The existing UI and Telegram choice/OK checks therefore stay usable before and after progress/results. Provider approval/question superseding stays unchanged; typed words never become approval.

A successfully forwarded choice/OK closes all outstanding requests and cancels unsent notifications on that card. Failed forwarding retains the requests and reopens the decision. Only a direct user Dismiss in PPM or Telegram closes requests atomically; manager withdrawals, bulk dismissal and restoration retain them. Queued choices retain requests until delivery is confirmed. Close request also dismisses a still-open decision; a previously answered decision keeps its answer history. Late results cannot reopen closed requests.

Telegram decision cards gain a chat-bound Dismiss callback using the existing CardPress code store and server dismiss operation, carrying the card revision and recording the Telegram channel. Stale revisions are refused; conflicts use plain wording. Assistant close remains protected by a user approval card; its description and approval warning explain the dismissal.

## Repair and limits

Schema version 9 runs after `backup_before_migrations`. Idempotent repair considers only answered needs_decision/urgent cards created within the existing 24-hour fresh-reply window, with an active durable reply, an existing project and its current manager/chat session. The answer must be the exact system-generated text-reply marker with only known text-reply metadata/history fields. Choice, OK, approval/denial, dismissal/withdrawal and unknown answer fields are excluded. Other states, closed requests, old cards and missing managers are excluded.

Only the synthetic answer marker is removed; follow-up history remains. Outbound is preserved: repair does not queue Telegram buttons again. The repair uses an IMMEDIATE transaction. Both result and blocked reply states remain eligible.

Synthetic fixture: 2 qualifying text-only cards out of 12 reopen on the first run, 0 on the second. This models the two reported symptoms, not production data. No live database or backup was accessed; an actual or "typical database" count cannot be established from source alone.

## Validation

Pre-rebase gate PASS: 130 card tests, 41 reports, 75 Telegram, 8 waiting, 6 policy and 28 provider_lint (288 total). Clippy with baseline invisible_characters/never_loop allowances and plain build passed. Focused web tests: 20 passed / 156 assertions. All 16 changed-file hashes matched the checked Mac source. Rebase validation and final artifacts are pending.

The original TS reply trace remains preserved; a Rust v9 expectation records the intentional difference in decision-card reply behavior.

No merge or install performed. Unresolved questions: none about the requested behavior; production repair count is intentionally unmeasured.

Rebased onto ppm/349 release d2eb6724f without conflicts; its web changes remain untouched. Near-miss tests also cover an existing non-manager chat and a differently worded note. No live-ID query is needed or performed; the installer will compare reopened cards through the normal Waiting API after install.

Review regression coverage includes queued choice delivery, withdrawal/bulk dismissal/restore with an open reply, real Telegram LiveActions revision checks, and storage open at v8 repairing versus v9 skipping repair. Final gate and final-tip artifacts are recorded separately in D:/ppm-wt/ppm350-build/final-report.md.
