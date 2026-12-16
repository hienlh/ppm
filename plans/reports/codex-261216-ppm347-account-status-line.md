# ppm/347 account selection status

Branch: fix/ppm347-account-status-line. Base: eac602472. Built source: 234b9ef6832ddfc7b87404996838c663d8c6c8b7 (includes dd883ff00 and the Claude review follow-up).

## Cause and change

The routing message was stale, not evidence that every turn was waiting for account selection. socket.rs emitted Checking account availability before session_login_for but sent no completion event afterwards. use-chat.ts retained statusMessage on text/thinking events, and ThinkingIndicator prioritised it over the normal phase. Warm CLI turns could therefore show the routing message while the model was already producing output. This diagnosis is from code, not measured production selection latency.

The server now emits a ready status immediately after a successful pick. The UI clears transient status on ready and top-level text/thinking/tool events; the server also clears its accountStatus snapshot on progress without suppressing the existing text preview/tool handlers. Selection elapsed milliseconds are logged for future latency diagnosis. A failed pick reports its reason, including the earliest release time when all otherwise available accounts are held.

Claude review found no blockers and requested preserving the cap-switch notice. Commit 234b9ef68 removes the second ready event after that notice; the notice now survives initialization until the first top-level CLI output. The optional nit about generic selection errors being labelled Waiting for an account remains deferred.

## Validation on final source

- 4 focused Rust tests: account_status 2, account_switch 2; all passed.
- 28 provider_lint tests passed.
- 3 web regression tests, 12 assertions passed: completion/CLI progress clears status; wait reason survives; cap-switch notice persists until top-level output.
- Clippy passed with existing invisible_characters/never_loop allowances (repository warnings remain), 1m07s.
- Plain cargo build -p ppm-server passed, 2m16s.
- Web production build passed; package created with COPYFILE_DISABLE=1.
- Windows x86_64-pc-windows-gnu release-fast build passed with Rust 1.100.1, 7m44s.
- All cargo used CARGO_BUILD_JOBS=4 and RUST_MIN_STACK=16777216, task-owned targets and the shared concurrency/disk limits.
- No real-browser entry test claimed. No merge, push, install or live database access.

## Artifacts

Both artifact SHA256 values were independently verified with Get-FileHash on Windows after transfer on 16 December 2026. Exe size: 184983373 bytes; web package: 28702315 bytes.

- Exe: D:/ppm-wt/ppm347-artifact/ppm-server.exe
- Verified SHA256: fd8c4c72ef9df3ed39c289c7946d81adfcc20a29c53de0a4386d8f7ce7b244cc
- Web: D:/ppm-wt/ppm347-artifact/ppm347-web.tar.gz (dist/web)
- Verified SHA256: 102e9da9946ab3c79be44707897882fb8a0ad1f57a44038fde1feaa158ddacb8

Logs on Mac: /tmp/ppm347-test.log, ppm347-clippy.log, ppm347-build.log, ppm347-web-test.log, ppm347-web-build.log, ppm347-winbuild.log. Both gate exit files reported 0. No cargo remained at completion.

Unresolved questions: none in the required fix; optional generic-error wording deferred as above.
