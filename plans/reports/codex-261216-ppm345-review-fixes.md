# ppm345 review fixes — B1 and S1–S7

Branch `feat/ppm345-card-reply-result`, following `bcc24ea0e`. No rebase, merge or install.

| Finding | Change | Regression |
|---|---|---|
| B1 | Capture counts only pending, non-failed requests. Ambiguous captures retain actual text as progress. | Legacy blocked/stopped/failed rows do not poison a new result; ambiguous text is retained. |
| S1 | Legacy unanswered rounds migrate as closed history. | Migration does not fill Waiting or manager context. |
| S2 | Failed forwarding exhausts both automatic reminder steps. | Failed delivery remains blocked with no due reminders. |
| S3 | Manager context pairs each reply ID with a bounded JSON-quoted excerpt, newest first. | Two IDs match their respective words; embedded newline stays quoted. |
| S4 | Removed the short-length acknowledgement rule. One new card for a sole request is linked as a result. | English/Vietnamese short answers complete; new card links even without chat text. |
| S5 | Outbox expires notifications after a hard 24-hour age limit, even with the bridge absent or during quiet hours. Stored card results remain. | Expired event does not reappear after reopening storage. |
| S6 | Internal stopped outcome persists; PPM stops do not enqueue, Telegram stops retain stopped formatting. Fallback sender also refuses PPM stops. | Both origins tested, plus reachable-chat fallback suppression. |
| S7 | Retry cannot mutate completed results. | Result state and its unsent event remain intact after retry. |

N2 documented: if the manager remains busy until thirty minutes, PPM skips its wake and escalates once to the user. N1 remains an idempotent INSERT OR IGNORE in the existing schema-open path; it now imports closed history only.

## Validation

- Focused Rust: 125 card + 41 report + 13 Telegram + 8 Waiting + 6 policy = 193 passed.
- provider_lint: 28 passed. Total 221, zero failed.
- Original clippy --all-targets: fails on baseline socket.rs:3179 (invisible_characters) and cli/lifecycle.rs:2304,2486 (never_loop). Both files match base 64d304936. Failure log preserved.
- Clippy --all-targets with only `-A clippy::invisible_characters -A clippy::never_loop`: exit 0, warnings remain. After Mac reconnect, reran from cache to collect a definite exit status.
- Plain cargo build -p ppm-server: exit 0 on Mac.
- Rust format check and diff whitespace check passed. All 44 source/test hashes matched the Mac snapshot.
- Web build passed on Mac. Frontend unchanged since the initial 18 tests / 132 assertions and TypeScript check passed.
- No heavy Windows jobs or live database reads. No merge or install.

Logs: `D:/ppm-wt/ppm345-build/validation/ppm345-review-*.log`.
Mac worktree `/Users/hienlh/ppm-wt-ppm345`, own target `/Users/hienlh/ppm345-target`; jobs=4, RUST_MIN_STACK=16777216, one cargo slot, disk floor 5 GiB.

## Artifacts

Web: `D:/ppm-wt/ppm345-build/artifacts/web.tar.gz`, SHA256 `45bb6059f2ecb533c695a64e661b0a3df1da4cd0aa542c89bb1a0065df126422` verified on Windows. Built with COPYFILE_DISABLE=1; 2353 entries, no AppleDouble files.

Windows exe is produced after the code commit, with PPM_BUILD_SHA set to that exact commit. Final artifact manifest and hashes will be saved outside the source tree at `D:/ppm-wt/ppm345-build/artifacts/manifest.txt`, avoiding a circular commit/hash reference.

Resumable SFTP helper: `D:/ppm-wt/ppm345-build/Receive-Ppm345Artifact.ps1`. Hidden worker is launched by Win32_Process.Create so it survives the tool turn; reget resumes a partial file, SHA256 is checked before rename. The web transfer completed through this worker. A direct Start-Process worker did not survive the earlier turn; do not use it for the exe transfer.

## Remaining review

Claude re-check of B1 and S1-S7 before any install. No unresolved design question.
