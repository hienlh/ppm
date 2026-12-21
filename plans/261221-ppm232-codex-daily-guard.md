# ppm/232 — Codex Daily guard: log, lỗi lượt đầu tới chat cha, ngày theo giờ local

Nhánh: `fix/p232-codex-daily-guard` từ main `337228a8`, worktree `~/.cache/p232/ppm-rs`. Chưa có code. Rust trước; TS (ppm/227) viết SAU khi Rust được duyệt nhưng GIAO CÙNG ĐỢT với Rust (contract so TS↔RS), ở worktree riêng.

## Sự cố gốc (21/12, đã điều tra)
Tài khoản Codex duy nhất (plan prolite, chỉ có bucket tuần, reset Chủ nhật 27/12 07:28:49Z = 14:28 VN) → guard chia tuần thành slot 24h tính từ giờ reset, weekday theo UTC của đầu slot. Slot đầu (CN 20/12 07:28Z → T2 21/12 07:28Z) là "Chủ nhật" → cap 0% → 3 phiên Codex mở 03:17Z (= 10:17 T2 VN) bị `run_failed` "Daily guard reached: 8% used; weekday 0/5 allows 0%" trước khi spawn app-server. Không log; `send_to_session`/`create_session` trả "started".

## (a) Log WARN mỗi lần Daily guard chặn
- `accounts/codex_daily_guard.rs`: `DailyGuardState` giữ nguyên (day, cap, used, blocked). `accounts/codex_accounts.rs` `GuardBlock` thêm `guard: Option<(i64 day, f64 cap, f64 used)>` (None khi là usage cap).
- Log đúng chỗ **từ chối**, không ở `guard_blocked()` (hàm đó cũng chạy ở listing/one-shot pick/status, sẽ ồn):
  1. `accounts.rs::session_login_for` ngay trước `return Err(api::bad(...))` (mọi tài khoản bị chặn);
  2. `accounts.rs::codex_turn_guard` khi trả `Some(message)` (chat sống bị chặn);
  3. nhánh one-shot pick từ chối (accounts.rs ~l.759) — cùng định dạng.
- Từ chối vì **usage cap** (`GuardBlock.cap`) cũng log cùng dòng (`reason=cap`, nhãn cap như `usage_caps::describe` đã dùng, không label tài khoản) — đó cũng là một lần từ chối im lặng.
- Dòng: `log_warn!("codex", "session={8 ký tự đầu} refused by daily guard: account={8 ký tự đầu của id} used=8% cap=0% weekday=0/5")`. Không email/label/token/home. Thiếu session (one-shot) → `session=-`.
- Test: unit bắt dòng log (nếu `plog` có sink test; nếu không, test hàm dựng dòng `guard_log_line(...)` thuần) + kiểm không chứa label/email.
- Rủi ro: rất thấp.

## (b) Lỗi lượt đầu của phiên con tới chat cha
Hiện: `deliver_collab` (`chat/socket.rs:3943`) chỉ `handle.submit(...)` vào actor rồi trả; guard chạy SAU trong actor (`socket.rs:~8614` hoặc `session_login`), nên `send_to_session`/`create_session` không thể biết đồng bộ. Hai lớp:

**b1. `lastError` trong status (mọi đường, kể cả lỗi muộn).**
- `chat/socket.rs::collab_status` thêm `lastError: {message, at}` **chỉ khi lỗi thuộc lượt mới nhất** (gate CHANGES #2): `state["turnStop"]`/`state["lastError"]` là của lượt TRƯỚC cho tới khi lượt mới bắt đầu, và `send_to_session` nhúng status ngay sau khi giao. Điều kiện cả nhánh live lẫn trace: `phase == "idle"` **và** `at` > thời điểm `user_message` cuối của phiên (live: so với thời điểm tin vừa nhận của handle; trace: `run_failed`/`error` có `seq` lớn hơn `user_message` cuối, như `last_answer_for_traces` làm cho `lastAssistantText`). Phase khác idle → không có `lastError`.
- Mốc so sánh phải có TRƯỚC khi đọc status (gate APPROVE, điều kiện): `deliver_collab` chỉ `submit` vào actor rồi trả, nên actor có thể chưa ghi nhận tin mới. Ghi thời điểm nhận tin vào handle ĐỒNG BỘ trong `deliver_collab` trước khi trả; `collab_status` so `at` với mốc đó. Test b1 đọc status NGAY sau send, không chờ actor.
- Test: chat có lỗi lượt trước → `send_to_session` mới → status trả về KHÔNG có `lastError` và `sentAwaitingReply` vẫn true; chat idle mà lượt cuối là lỗi → có `lastError`.
- `collab/mod.rs::status` đưa `lastError` vào mỗi phần tử `sessions[]` — **chỉ khi có** (khoá vắng khi không lỗi → payload cũ không đổi, contract p7/p8 so TS↔Rust không vỡ).
- `session_status` hiện nó; `send_to_session` và `create_session` đã nhúng `status` của phiên đích nên tự mang theo khi lỗi đã xảy ra lúc đọc.

**b2. Pre-flight đồng bộ cho đích Codex (bắt đúng ca guard/cap).**
- Hàm mới `accounts::codex_first_turn_refusal(s, project, session) -> Option<String>`, **theo cả hai nhánh mà lượt thật sẽ đi** (gate CHANGES #1), **không dời round-robin cursor và không ghi gì**:
  - **Chat đang ấm** (`preview.warm`, đọc qua handle của `s.chats`, đặt true ở `chat/socket.rs:7932/9351`): lượt thật đi `codex_turn_guard` (socket.rs:8614 → accounts.rs:396) và TỪ CHỐI khi CHÍNH tài khoản đang gắn bị chặn dù tài khoản khác còn trống → pre-flight gọi `codex_turn_guard(s, session)` y hệt.
  - **Chat nguội / chat mới**: luật `session_login_for` — chỉ từ chối khi mọi tài khoản usable đều bị guard/cap giữ (mẫu `codex_login_for_listing`, chỉ-đọc).
  Trả lời lời từ chối đúng chữ của lượt thật.
- `collab/send.rs`: trước `deliver_collab`, nếu đích là Codex và pre-flight trả lời → trả **tool error** (`isError: true`) `"Not started — Codex account refused it: <message>. Nothing was sent; send it again once the cap lifts."` thay vì `delivered:"started"`. Hoàn lại budget như nhánh `Err(e)` hiện có (đã làm `collab_budget` −1) — test refund.
- `collab/create.rs` (gate CHANGES #3): với đích Codex, chạy pre-flight (nhánh nguội — chat mới không ấm) **trước thẻ duyệt (create.rs:478-490) và trước khi insert hàng (l.531-558)**. Bị từ chối → trả tool error, **không tạo gì** (không hàng `chat_sessions`/`codex_sessions`, không thẻ, budget không trừ, không `chat_spawns`), để chat cha retry không đẻ chat mồ côi và người dùng không duyệt một việc chắc chắn hỏng. Chỉ lỗi muộn (sau khi tạo) mới đi `task_note` + `status.lastError`.
- Shape đổi: (1) `sessions[].lastError?: {message: string, at: string}` (mới, tuỳ chọn, chỉ lượt mới nhất); (2) `send_to_session`/`create_session` đích Codex bị chặn trả tool error thay vì `delivered`/`sessionId`. Không thêm giá trị mới cho `delivered`.
- Test (b): pre-flight chat ấm (account gắn bị chặn, account khác trống → từ chối) và chat nguội (cùng cảnh → cho qua; mọi account bị chặn → từ chối); send bị từ chối: không submit, budget hoàn; create bị từ chối: không hàng, không thẻ, budget không đổi.

**Card (CLAUDE.md "Every PPM tool gets a card"; `src/web/lib/session-collab-tool-call.ts`, `SessionStatus` ở `src/shared/session-collab.ts`):** không tool mới → không cần card mới; nhưng reader phải hiện lỗi:
- `readStatus` đọc `lastError`; card `session-collab-tool-card.tsx` hiện dòng đỏ ngắn với message khi `status.lastError` có; tool error của send rơi vào đường "failed" sẵn có (không "undefined": fallback dòng từ input).
- `sentAwaitingReply` (l.208) phải trả `false` khi `result.status?.lastError` có (không còn "đã giao, chờ trả lời").
- Test: unit reader (lỗi thật, JSON lạ), `ppm-tool-card-coverage` giữ xanh; contract: p7/p8 session-status không đổi khi không lỗi.
- Rủi ro: thấp–vừa (đụng collab tool shape + 1 card). Pre-flight không dời cursor để không đổi vòng xoay tài khoản.

## (c) "Ngày" của Daily guard theo giờ local của máy
**Quy tắc:** múi giờ = múi giờ hệ điều hành của máy chạy PPM (ở đây Asia/Ho_Chi_Minh, không DST). Với `started_at = resets_at − 7 ngày` và `now`:
`day = min(5, số ngày T2–T6 (theo lịch local) D thoả  ngày_local(started_at) ≤ D ≤ ngày_local(now))`; `cap = day/5`; `blocked = used ≥ cap` (như cũ).
- Ngày bắt đầu tuần = ngày local **chứa** `started_at` (kể cả khi chỉ còn một phần ngày; ngày đó, nếu là T2–T6, tính ngay từ lúc tuần bắt đầu — giống slot đầu cũ).
- Cap tăng lúc **0h00 local** của mỗi ngày T2–T6, không còn theo giờ reset. T7/CN giữ nguyên cap.
- Luôn đủ 5 nấc: 7–8 ngày local liền nhau chứa ≥5 ngày T2–T6; ngày T2–T6 thứ 6 (nếu tuần bắt đầu giữa tuần) giữ cap 100%.
- Dùng `NaiveDate` từ `chrono::Local` → không giả định ngày 24h, an toàn DST.
- `resetsAt` làm tròn về **phút** trước khi tính `started_at` (Codex đọc lệch vài giây giữa các lần; sát 0h local thì `day` nhảy ±1). Test: `resetsAt` ±3 s quanh ranh 0h local cho cùng `day`.
- Hàm ngày được **tiêm qua clock của `s.account_codex`** (đã có `now_ms()`; thêm `local_date(ms)`), không `cfg(test)`: production = `chrono::Local`, test chọn múi rõ ràng (UTC, +07, DST); không có nhánh riêng cho test. Thay mục "dưới `cfg(test)` host_date = UTC" ở phần Code Rust bên dưới.

**Ví dụ tuần hiện tại** (reset CN 27/12 07:28:49Z; `started_at` = CN 20/12 07:28:49Z = 14:28 VN):
| Thời điểm (VN) | Ngày T2–T6 đã bắt đầu | cap |
|---|---|---|
| CN 20/12 14:28 → 23:59 | 0 | 0% |
| **T2 21/12 00:00** (= CN 17:00Z) | 1 | **20%** (sáng T2 10:17 VN, used 8–9% → chạy được; cũ: bị chặn tới 14:28) |
| T3 22/12 | 2 | 40% |
| T4 23/12 | 3 | 60% |
| T5 24/12 | 4 | 80% |
| T6 25/12 → CN 27/12 14:28 | 5 | 100% |
Tuần bắt đầu T4 14:28 local: T4 1, T5 2, T6 3, T2 4, T3 5, T4 tiếp theo giữ 5 (không nấc thứ 6). Tuần bắt đầu T7: T7/CN 0, T2 1.

**Code Rust:**
- `codex_daily_guard.rs`: `state(bucket, now_ms, date_of: &dyn Fn(i64) -> NaiveDate)`; `verdict`/`guard_blocked`/`guard_refusal` lấy `date_of` từ clock `s.account_codex` (production `chrono::Local`, test đặt múi). Bỏ `elapsed_slot`/slot UTC. Test `accounts.rs` đặt clock UTC để giữ "weekday 1/5 allows 20%".
- Web hiển thị (`src/web/.../codex-accounts-section.tsx`, `account-card.tsx` gọi `dailyGuardState` trong **trình duyệt** → sai múi khi trình duyệt khác máy): `GET /api/codex-accounts/usage` (codex_accounts.rs `usage()`) thêm `dailyGuard: {day,cap,used,blocked,message}` mỗi tài khoản — **chỉ khi guard áp dụng** (weekly-only, 168h, đang chạy); không thêm `{}`/null. Cộng thêm, không đổi khoá cũ; web ưu tiên `u.dailyGuard`, rơi về hàm shared khi server cũ không có. Contract `p5-accounts.mjs:30` so deepEqual `/api/codex-accounts/usage` TS↔RS: TS thêm cùng key, cùng điều kiện, trong cùng đợt; thêm một account weekly-only vào fixture p5. Mô tả "weekday" trong tooltip card nếu có chữ UTC thì sửa.
- Message giữ nguyên chữ.

**Test cũ phải đổi (Rust, `codex_daily_guard.rs`):** chuyển sang `state_with` + closure UTC để giữ nguyên kỳ vọng:
- `the_cap_rises_by_a_fifth_on_each_weekday` (đổi chữ gọi hàm; thêm bản chạy ở +07 cho cùng ngày).
- `a_weekend_start_allows_nothing_until_monday` (đổi chữ gọi hàm; thêm: ranh giới T2 00:00 local, không phải 14:28).
- `only_a_running_168h_window_is_paced`, `a_plan_with_a_five_hour_window_is_not_paced`: chỉ đổi chữ gọi hàm.
- `accounts.rs` guard tests (MONDAY = 2026-12-07 10:00Z, "weekday 1/5 allows 20%"): `guard_server` đặt clock múi UTC → không phụ thuộc máy; kỳ vọng không đổi.

**Test mới:** (1) sự cố 21/12: reset `2026-12-27T07:28:49Z`, util 0.08, now `2026-12-21T03:17:00Z`, +07 → day 1, cap 0.2, không blocked; now `2026-12-20T16:59:59Z` (CN 23:59) → day 0 blocked; `…17:00:00Z` → day 1. (2) tuần bắt đầu giữa tuần có 6 ngày T2–T6: cap kẹt 100%, không hơn. (3) tuần bắt đầu T6 23:50 local: T6 tính ngay. (4) closure có DST (đổi offset giữa tuần) → vẫn 5 nấc. (5) khớp `chrono::Local` thật bằng cách tính kỳ vọng qua `Local` (không so với hằng). (6) `usage()` trả `dailyGuard`. (7) log: dòng đúng, không rò label/email.
Contract `tests/contracts/account-daily-guard.mjs`: regex đã chấp nhận `1/5 allows 20` và `0/5 allows 0`; **`assert.deepEqual(rs, ts)` đỏ** trong các khung giờ mà ngày local ≠ ngày UTC (T6 17:00–24:00Z, CN 17:00–24:00Z) cho tới khi TS đổi cùng quy tắc → **TS vào CÙNG đợt, không sau** (gate). Runner contract đặt **cùng `TZ`** cho cả hai server (bun và `chrono::Local` đều đọc `TZ`), nếu không kết quả phụ thuộc máy. `bun test` ép `TZ=UTC`: test TS phải tự truyền `dateOf` hoặc đặt TZ.

## TS (ppm/227) — viết SAU khi Rust được duyệt, nhưng GIAO CÙNG ĐỢT với Rust (contract account-daily-guard và p5 so TS↔RS); worktree riêng (không đụng checkout `~/Projects/ppm`)
Repo `~/Projects/ppm`, nhánh `local/test`, worktree mới `~/.cache/p232/ppm-ts`. File:
- `src/shared/codex-daily-guard.ts` — `dailyGuardState` theo quy tắc trên (`getDay/getFullYear…` local; tham số tuỳ chọn `dateOf` cho test).
- `tests/unit/shared/codex-daily-guard.test.ts` — đổi 6 test hiện có (UTC → ép `TZ` hoặc truyền `dateOf`), thêm test sự cố 21/12.
- `src/server/routes/codex-accounts.ts` — `usage` answer thêm `dailyGuard` mỗi tài khoản (như Rust).
- `src/web/components/settings/accounts/codex-accounts-section.tsx` (l.157) và `account-card.tsx` — dùng `dailyGuard` của server.
- Không đổi: `src/providers/codex-app-server/codex-provider.ts`, `src/services/codex-account.service.ts` (chỉ gọi `dailyGuardState`/`dailyGuardMessage`).
(a) và (b) chỉ ở Rust (TS không có đường log/collab status này theo cùng cách; nếu cần, tách việc sau).

## Thứ tự, kiểm chứng, giới hạn
1. Plan → Opus gate `f329b21e` APPROVE. 2. Code Rust theo (a) → (c) → (b), mỗi bước một commit. 3. Test: `cargo test` các module đụng (`accounts`, `accounts::codex_daily_guard`, `collab`, `chat::socket` liên quan, usage route) bằng `scripts/locked-cargo-12g.sh` copy, `flock ~/.cache/ppm-rs-12g-test.lock` TRƯỚC build-copy lock, `CARGO_INCREMENTAL=0`, codegen-units=256, debug=0, symlink `node_modules`, `env -u PPM_RS_CLAUDE_SDK_HOST`, chạy bằng `systemd-run --user --slice=app.slice` ghi log; web: `bun test` cho reader + `ppm-tool-card-coverage`; contract `account-daily-guard` + p7/p8 session-status. 4. Gửi SHA + log cho gate.
Không merge main, không deploy, không push, không đổi settings/DB live (không tắt Daily guard).

## Rủi ro tóm tắt
(a) rất thấp. (b) thấp–vừa: field mới tuỳ chọn + send có thể trả tool error cho đích Codex bị chặn; pre-flight không đổi round-robin. (c) vừa: đổi chính sách pacing (anh đã chọn trên thẻ 34017c85); lệch TS↔Rust trong contract tới khi TS đổi; múi giờ máy ≠ múi người dùng (web dùng verdict của server).
