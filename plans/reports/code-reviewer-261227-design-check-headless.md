# Code review: design_check headless fallback + hidden variants

TL;DR: ppm/532 (hidden variants) is good to merge. ppm/528 part 1 should not merge yet: on current Chrome the sandboxed iframe very likely leaves the request guard, and the time budget can still end in the MCP timeout this change is meant to remove.

- Range: `52f2706a4..1cf1aaa6f`, `ppm-server` + `src` (14 files). Docs-only plan commit ignored.
- Method: static read of the diff, callers, bridge JS, web client, contract tests, and Chromium `main` source. Nothing was run. Items marked "runtime check needed" are not proven here.

## Ranked findings

### 1. CRITICAL (runtime check needed): the iframe leaves `install_request_guard`
`ppm-server/src/design_mcp/headless.rs:36,161`; `design_shots/capture.rs:203-264`

Evidence, Chromium `main`:
- `kIsolateSandboxedIframes` is `FEATURE_ENABLED_BY_DEFAULT` (`blink/common/features.cc`). An iframe with `sandbox="allow-scripts"` (no `allow-same-origin`) gets its own process, so its own DevTools target.
- `devtools_instrumentation.cc`: Fetch interception runs for the frame's own agent host, then for browser-level hosts. The parent page's session is not consulted.
- The guard enables Fetch only on the wrapper page's session and drops events of other sessions. There is no auto-attach. `browser.rs::base_args` does not disable the feature.

Expected result: the frame's first navigation is intercepted (it starts from the initial about:blank, still in the wrapper's process). Everything after the page commits is not.

What that exposes:
- The served CSP still limits subresources, fetch, WebSocket and nested frames. `sandbox` blocks popups; an opaque origin cannot register a service worker.
- CSP does not limit the frame navigating itself (`location = ...`, meta refresh). The page can GET any loopback, LAN or internet address from the PPM machine, unattended.
- The new path has no equivalent of `render_guarded`'s final `location.href` check (`capture.rs:377-389`). A page that answers `check-run` and then navigates to an internal page without frame protection can have that page pictured and returned to the chat, with no approval card.

Fix:
- Enable Fetch on the browser-level session (`Fetch.enable` with no `sessionId`; Chromium creates a FetchHandler for browser sessions) and accept events whose `session_id` is `None`, for this one-page browser. Alternative: `Target.setAutoAttach` with `waitForDebuggerOnStart`, and guard each child before resuming it.
- `--disable-features=IsolateSandboxedIframes` alone is weaker: it relies on a flag staying available.
- Count the iframe's `load` events. Refuse the report and the picture if there was more than one, checked after the capture.
- Correct the comments that claim coverage: `headless.rs:5-7`, `capture.rs:201-202`.

Test needed: real browser, a page that does `location = "http://127.0.0.1:<other listener>/"` after load. Assert the listener gets zero requests and no picture is returned. Also assert a normal page still works, so the guard is not blocking everything.

### 2. HIGH: the call can outlast the 45 s MCP timeout, with no useful message
`headless.rs:113-118`, `mod.rs:141`

- The gate wait is outside `DEADLINE` and has no limit. `design_screenshot` holds the same gate for up to 120 s.
- Uncontended worst case: 8 s canvas + up to 15 s browser start (plus a 5 s pipe hello on Unix) + 25 s + close. That is already over 45 s.
- Several `file` checks sent in parallel run one after another. The new tool text invites this, and the 2-per-session limit covers only the canvas phase.
- The client then sees a bare timeout, and the chat is back to starting its own browser. That is the bug being fixed.

No deadlock: one lock, no nesting, released on drop.

Fix: one overall deadline from the start of `check` (about 40 s) covering gate, launch and measure. On a gate timeout return "PPM's browser is busy with another render; call design_check again".

### 3. MEDIUM: a page can panic the request handler
`headless.rs:300-301`

`report` comes from page script, which can read the nonce from its own `?n=` and forge `check-result`. If `counts` is a string, number or array and there is at least one runtime issue, `report["counts"]["runtime"] = ...` panics (serde_json `IndexMut` only creates keys on null or an object). `seen + added` can also overflow (panic in debug, wrap in release).

The release profile unwinds, so the server survives, but the tool call dies without an answer. The canvas path is safe because `parseLayoutCheckReport` validates first.

Fix: replace `counts` with `{}` unless it is an object, use `saturating_add`, add a unit test.

### 4. MEDIUM: page-controlled text reaches the model unfenced and uncapped
`headless.rs:49,64` -> `run` line 78

`check-error.message` is copied into the tool error. A page can forge it at any length, outside the "untrusted page content" fence that `report::render` uses. The canvas path never forwards this text.

Fix: return a fixed sentence, or cap it at 300 and pass it through the same fence and `neutralize`.

### 5. LOW: inner timeouts exceed the outer one
`headless.rs:22,59-63`: 10 + 10 + 0.6 + 10 s is more than the 25 s `DEADLINE`, before the picture. A slow page often gets the generic "took longer than 25 s" instead of the specific reason. Shorten the inner waits, for example 8 / 5 / 5.

### 6. LOW: tokens outlive the check
`design_preview/mod.rs:319`: scope is right (one design dir, one slug, one token per call; refresh needs an authenticated mint). But each check leaves a 30 min token in the 128 ring, which evicts the oldest entry even if a user's open canvas is using it. Unlikely in practice, since checks run one at a time. Removing the token when `measure` ends closes it.

### 7. LOW: stale comment
`mod.rs:42-43` still says a check "waits up to 20 s for a browser".

### 8. LOW (runtime check needed): full-height picture may be taken early
`headless.rs:240-247` waits two frames in the wrapper. If the iframe is in another process, that does not prove the iframe has painted at its new height. Check with a tall page that has a distinct colour at the bottom.

## Questions asked, answered

- **`file` validation: sound.** It must equal a name from design.json. `variant_file_ok` limits those to top-level HTML files, hidden ones must exist as regular files, the URL is percent-encoded, and `serve` re-checks confinement. No traversal found.
- **FRAME_SCRIPT messages: sound.** Source and nonce checks match the web client. `ready` before or after `load` both work. A foreign page that receives `check-run` gets no nonce, so it cannot answer.
- **Report shape: fits `report::format`.** Data URL cap matches (546168); 1280x3000 is inside 4096x8192. A page over 100000 px gives "could not read", as the canvas path does.
- **`fold_runtime_issues` parity: matches the TS** for well-formed reports (skipped kinds, stable order, cap 30, count before the cap). Truncation counts chars, not UTF-16 units, but `report::text` cuts to 300 units afterwards.
- **8 s canvas wait: no leak.** `Waiting` removes the entry on return, and a late POST gets the 404 the web client ignores. Cost: a canvas that would have answered between 8 and 20 s is now checked twice, and the reply is for the entry page, not the variant on screen.
- **Old error text: no dependents** in `src/`, `tests/`, `docs/` or `ppm-server/`. `p9-design-mcp` and `p8-allowed-tools` answer the canvas request, so they do not reach the fallback.
- **`parse_variants`: identical** for the canvas; the cap warning is still last.
- **`hidden_variants` second read: harmless.** At worst a name is listed twice or missing for one call; serving re-checks files.

## Tests

- Proven: fold order, cap and skipped kinds; variant naming; unknown-variant refusal; the real-browser happy path.
- Not proven: the guard on the iframe (#1; the existing guard test uses a fake browser and a top-level page), the `check()` fallback itself (tests call `check_page_at` directly), `file` argument validation in `handle`, gate contention (#2), malformed page reports (#3), picture height and content (#8).
- The real-browser test prints "skipped" and passes where no browser exists. The Mac run is the only evidence for that path; confirm its log does not contain the skip line.

## Repo rules

- No plan, phase or finding codes in code comments. File names fine.
- `headless.rs` at 306 lines: splitting is optional. `FRAME_SCRIPT` into a `.js` asset is the one worthwhile cut.

## Before merge

1. Fix #1 with its test.
2. Fix #2, #3 and #4 (small).
3. #5 to #8 can go in the same pass or be left.

## Unresolved questions

- Does the Chrome/Edge on user machines isolate this iframe? Quick proof: list `Target.getTargets` after the frame loads and look for a target of type `iframe`.

## Sources

- [Chromium features.cc](https://raw.githubusercontent.com/chromium/chromium/main/third_party/blink/common/features.cc)
- [Chromium devtools_instrumentation.cc](https://raw.githubusercontent.com/chromium/chromium/main/content/browser/devtools/devtools_instrumentation.cc)
- [Chromium browser_devtools_agent_host.cc](https://raw.githubusercontent.com/chromium/chromium/main/content/browser/devtools/browser_devtools_agent_host.cc)
- [Chromium render_frame_devtools_agent_host.cc](https://raw.githubusercontent.com/chromium/chromium/main/content/browser/devtools/render_frame_devtools_agent_host.cc)

---

# Round 2 (tip `6f8b5441e`)

TL;DR: no remaining defect blocks merge. The rework closes findings 1 and 2; the rest are closed or down to small leftovers. Static review only; the Mac results are the author's, not re-run.

## Earlier findings

| # | State | Why |
|---|---|---|
| 1 guard escape | Closed | The design is now the top-level page, so its own navigations go through the guarded session. |
| 2 timeout | Closed | `OVERALL` starts before the gate wait, so 6 + 32 = 38 s plus the lookups. |
| 3 panic | Closed | `counts` and `findings` are normalised before folding. No test covers it. |
| 4 page error text | Closed enough | 300 chars, fences neutralised. Still outside the "untrusted" fence. |
| 5 inner waits | Closed | |
| 6 token | Closed, one gap | See L2. |
| 7 comment | Closed | |
| 8 early picture | Closed | The rAF wait now runs in the page being pictured. |

## Can the page see or forge more than on the canvas?

Forge: no meaningful gain. Hook and runner share the page's JS world, so a page can find the `__ppm...` property (`Object.getOwnPropertyNames`), edit `state`, or override `setTimeout`/`Promise`. That only gives it control of the report, which it already had through the nonce. Rust treats the answer as untrusted.

- It cannot fake the address check: `location` and `location.href` are not overridable, and `pushState` cannot leave the token prefix.
- One small difference: a forged error reaches the model as up to 300 unfenced chars. The canvas never forwards that text.

See: no. The hook exposes only per-call random values. The helper is an empty about:blank frame.

Escape through frames: none found. The page can navigate the helper or add frames, but `default-src 'none'` (no `frame-src`) blocks network URLs in any child frame, whoever starts the navigation. `srcdoc` frames inherit the CSP. Popups and modals stay blocked by `sandbox`.

## Can the page break out of or starve the gate/budget?

No. An endless loop or a load that never ends is cut at 32 s; dropping the future kills the browser and frees the gate. The gate is a fair queue, so repeated checks delay others but cannot lock them out. Waiting checks get the "busy" answer after 8 s.

## Remaining defects, all LOW, none blocking

- **L1. The navigation test can pass without testing anything** (`headless_tests.rs`, `a_page_that_navigates_to_another_local_server...`). The result is discarded with `let _ =`, so a failed browser launch also passes. Assert the result is a report or a navigation-type error, not a launch error.
- **L2. The token is not revoked if the request is cancelled** (client disconnect drops the future before `revoke`). It then lives its 30 min. A drop guard fixes it.
- **L3. A good result can be thrown away by slow cleanup.** `browser.close()` runs inside the 32 s timeout and can take several seconds. Keep `out` once `measure` returns and let cleanup finish on drop.
- **L4. The address check runs before the picture** (`design_screenshot` checks after). No leak, since the guard blocks the request, but a page that leaves in between is pictured as a browser error page. Move or repeat the check after the capture.
- **L5. The report size is not limited before it reaches Rust.** The canvas POST is capped at 768 KB; `returnByValue` is not capped here. A hostile page could make the server hold a very large value for a moment. `design_screenshot` has the same class of problem already.
- **L6. Missing unit tests:** malformed `counts`/`findings`, and the gate-busy answer.

## Taste

- `headless.rs` header says there is "no frame to put in another process". The page may still add `srcdoc` frames; it is the CSP that makes that safe. Worth saying so, because the guard alone does not.
- Squash the three `wip:` commits before merge.
- The bare TCP connection with no request bytes also occurs in the existing path: not a blocker for this change.

**Status:** DONE_WITH_CONCERNS (no blockers; L1 is the one worth fixing before merge)
