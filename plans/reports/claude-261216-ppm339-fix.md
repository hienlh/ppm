# ppm/339 fix: one copy of the prompt after refusing accounts

Branch `fix/ppm339-quadruple-delivery`, tip `3d18ed200` (code), from `af6c75ce6`. Not merged, not installed.

## Cause
A retry on another account resumes the session and sends the prompt again, but the refused attempt had already written its prompt (and the API's error record) to the transcript. On 15/12, three accounts refused with "org's monthly spend limit", so the model read every prompt four times and was billed for each copy. The spend limit arrives as `error: "rate_limit"`, so it was retried at every turn instead of being held.

## Fix
- `accounts/retry.rs` `classify`: a spend limit on an API error record (never in a model's prose) is `Failure::Limit` with the reset it names. `parse_reset` now also reads "resets Dec 17, 4pm". `park` stores a reason and logs `claude account <id> on hold until <t>: <reason>`.
- `accounts/claude_accounts.rs` list: `limitUntil` and `limitReason` while a hold is ahead. The account card (`account-card.tsx`) shows "On hold until …: … Chats skip this account until then."
- `chat/socket.rs`: before each prompt send the transcript's length is marked (`transcript_mark`). A retry before any output (not steered, not a CLI-opened turn) closes the CLI, then `rewind_refused_attempt` truncates the file back to the mark, or removes it on a first turn. It refuses, logs a WARN and leaves the file alone if the file got shorter or the tail holds a real answer.
- Why rewind and not fork: it needs no CLI flag, works on a chat's first turn (nothing to fork from), and leaves no dead branch in history. It uses the same close-then-rewrite order as the image strip.

## Tests (Mac, CARGO_BUILD_JOBS=4)
- Focused: `cargo test -p ppm-server --bin ppm-server -- refused_attempt accounts::retry claude_accounts picks_tests prompt_cache_tests`: 19 passed, 0 failed.
- Regression `three_accounts_refusing_with_a_spend_limit_leave_one_copy_of_the_prompt_and_are_held`: 3 refusals, 3 switches, answered request holds 1 copy, 3 accounts held with the spend reason. With the rewind switched off it fails with `left: "4"`, the live symptom.
- Plain `cargo build -p ppm-server`: exit 0.
- Windows: `cargo +1.100.1 build --locked --release -j 4 --target x86_64-pc-windows-gnu -p ppm-server` (LTO off, 16 codegen units): exit 0.

## Artifact
- `D:\ppm-rs-339-stage\ppm-rel-3d18ed200.exe`, sha256 `6453f52f0d846075bb1f3bcbb6a5d2eee34654e0aa2f133d46b8a8671ec75b4c`.
- The web changed too (one line on the account card), so stage web from this commit.

## Not done
- No full `cargo test`, no web test or tsc for the two-line card change, no rules gate (installer's step).
- Mac leftovers to delete after merge: `~/ppm-wt-ppm339`, `~/ppm339-target`, `~/ppm339-wincross`, `~/ppm339-logs`.

## Open questions
- The spend-limit hold uses the reset the refusal names, which is the weekly limit's. The org's monthly spend limit may last longer, or end sooner if an admin raises it. With no reset named, the hold is 1 hour. There is no "release hold" button on the card yet.
