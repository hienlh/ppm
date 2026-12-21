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

---

# Phần 2 (PM, 21/12 "Giống hết" + ppm/233): Daily guard cho Claude và Antigravity, thẻ chung, ảnh before/after

Làm SAU (a) → (c) → (b), cùng nhánh, cùng đợt Rust + TS. Gate duyệt phần này TRƯỚC khi code nó. **Hai đợt, mỗi đợt nhánh con + gate riêng (gate CHANGES #1):**
- **Đợt A** — guard server cho ba provider + hợp đồng API (P2.7) + `DailyGuardRow` dùng chung + Codex đọc `dailyGuard` của server (P2.1, P2.2, P2.3-tối-thiểu, P2.5) + ảnh trước/sau của khối guard.
- **Đợt B** — P2.6: hợp nhất thẻ (Codex và Antigravity sang `AccountCard`, viết lại 666 dòng agy), mỗi provider một commit, ảnh trước/sau cả ba thẻ.

## P2.1 Quy tắc chung: guard áp cho MỌI tài khoản báo hạn mức tuần (anh chọn, thẻ bb23ef37, 21/12 04:23Z)
- **Điều kiện áp (mọi provider, kể cả Codex Plus và Claude dù có cửa sổ 5h):** tài khoản có bucket tuần đang chạy (168h, `resetsAt` ở tương lai, `utilization` đọc được) VÀ công tắc bật. Không có bucket tuần → **thẻ ẩn hẳn mục Daily guard**, server không áp (không chặn, không log, không `dailyGuard` trong usage answer, không công tắc). Cùng một hàm quyết định cho thẻ (qua `dailyGuard` của server) và cho chặn.
- **BỎ loại trừ cũ** "Plus (có 5h) không bị pace": xoá nhánh `session` null trong `verdict`; test `a_plan_with_a_five_hour_window_is_not_paced` đổi thành `a_plan_with_a_five_hour_window_is_paced_on_its_weekly_bucket` (Plus + weekly → bị pace khi bật); sửa cả test Rust trong `accounts.rs` đang dựng `plus` (không bị pace) và TS `dailyGuardBlockedIds`/`codex-provider`/`codex-account.service` (không còn `usage.session == null`) + test TS tương ứng. Lý do ghi vào `docs/deviations.md`.
- **Mặc định TẮT cho tài khoản MỚI ở cả ba provider**: lúc tạo ghi tường minh `dailyGuardEnabled: false`. Bản ghi CŨ thiếu khoá: Codex giữ nghĩa cũ (thiếu = bật, `!= false`) để không đổi hành vi của tài khoản Codex đã có (các bản ghi Codex hiện có đều ghi tường minh); Claude/agy thiếu = tắt. Điểm này PM/anh xác nhận nếu muốn Codex cũ thiếu khoá cũng tắt.
- Công tắc ghi `dailyGuardEnabled` vào record như Codex.

## P2.2 Server (Rust): một guard chung theo provider
- `git mv accounts/codex_daily_guard.rs accounts/daily_guard.rs`; `state(bucket, now, date_of)` đã provider-neutral (đếm ngày T2–T6 local) → giữ nguyên. Thêm `applies(provider, record, quota) -> Option<&Value /*weekly bucket*/>` gom điều kiện P2.1 (Codex: `session` null + enabled-default-on; Claude/agy: enabled-explicit + bucket tuần). `verdict`, `message`, `refusal_log` dùng chung, chữ thông điệp giữ nguyên (Codex contract) — Claude/agy cùng chữ.
- **Claude:** `usage_caps::block_for(db,"claude",record,now,fable)` là điểm chung mà `session_login_for`, `pick_for`, `account_capped` (CLI đang chạy bị dừng khi chạm cap), danh sách và status đều đọc. Thêm guard như **một nguồn chặn nữa trong chính đường đó** (biến thể `Window::Pacing` mang thông điệp guard) → Claude thừa hưởng mọi điểm gọi (chọn tài khoản, dừng lượt, refuse_capped, log) không chép code. Chốt (gate #2): (a) Pacing dùng **reading mới nhất nguyên trạng**: không chiếu theo tốc độ tăng (`projected`), không `reread_claude_near_line`, không bao giờ `unchecked`; thiếu reading/bucket tuần → không áp (như Codex). (b) `CapBlock` thêm `pacing: Option<DailyGuardState>`; `describe`/`refusal` của khối pacing in **đúng chữ guard** (`message()`), và mốc "frees up" = 00:00 local của ngày T2–T6 kế tiếp, hoặc lúc reset tuần nếu sớm hơn — không dùng mốc của cap. (c) Subtype lượt bị từ chối: Claude qua đường cap ra `error_accounts_capped` (ghi vào P2.7); Codex giữ lỗi thường như hiện nay. (d) `block_for` cũng chạy cho one-shot (git message, journal, Logs AI, org guard, proxy): **guard chặn cả các đường đó**, nhất quán với Codex (`codex_one_shot_pick` hiện chặn); có test cho Claude one-shot bị/không bị chặn. (e) Guard KHÔNG bật chip "Cap reached"/`capState` — server lọc khối `pacing` ra khỏi `capState`; người dùng thấy dòng đỏ của `DailyGuardRow`. Một nơi báo, không hai.
- **Antigravity:** agy usage (`antigravity/usage.rs`) CÓ bucket tuần: `weekly` của nhóm chính (Gemini) và `weeklyScoped[]` cho các nhóm khác, khi gói báo `window == "weekly"`. Gói không có bucket tuần → theo P2.1: ẩn và không áp. Với nhóm: **guard theo nhóm mà model của lượt dùng** (`usage_caps::agy_group_of_model`, đúng như caps ppm/229 `agy_block_for`); nhóm không xác định → nhóm chính. **`state()` nhận `(utilization, resets_ms)`** thay vì JSON có `windowHours` (nhóm phụ nằm ở `extra.scoped`, 168 suy từ nhãn — `usage_caps.rs:634`); agy lấy hai số đó từ chính `Sample.weekly` mà caps dùng (`snapshot_samples_of(.., group)`), không đọc JSON usage thô. Chặn theo nhóm của model; **thẻ và hợp đồng hiện theo nhóm như caps**: `dailyGuard` = verdict nhóm chính + `groups?: {gemini?, claudeGpt?}` (cùng shape, chỉ nhóm có bucket tuần). Cắm vào `agy_block_for`. Tài khoản `default` của máy (ppm/229) nhận guard như mọi account. (Phương án đơn giản hơn nếu gate muốn: chỉ nhóm chính — nêu để gate chọn; khuyến nghị theo nhóm vì caps đã per-group và cùng chỗ cắm.)
- **Khác với `usage caps` `dailyWeek`:** cap `dailyWeek` hiện có là "phần của tuần dùng được TRONG MỘT NGÀY" do người dùng đặt; Daily guard là trần tích luỹ 20%/ngày làm việc. Không gộp, không đổi `dailyWeek`; plan ghi rõ khác biệt trong mô tả công tắc.
- **Pre-flight (b2) và lastError (b1) mở rộng:** `codex_first_turn_refusal` thành `first_turn_refusal(s, project, session)` theo provider ghi của chat (`recorded_provider`): Codex như cũ; Claude/agy: nhánh ấm = account gắn bị chặn (Claude: `account_capped` cùng đường), nhánh nguội = mọi account usable bị chặn. Cùng chữ "Not started: …". `lastError` đã provider-neutral (đọc turnStop/trace).
- **API:** PATCH account nhận `dailyGuardEnabled` cho Claude (`/api/accounts/:id`) và Antigravity (`/api/antigravity-accounts/:id`) như `/api/codex-accounts/:id`; GET usage của cả ba trả `dailyGuard` khi áp (cùng khoá, cùng điều kiện). Backup/export: Claude/agy mang `dailyGuardEnabled` đi cùng record (thiếu = tắt). Assistant settings tools (`assistant/settings_accounts.rs`): thêm `accounts.claude.<id>.daily_guard`, `accounts.antigravity.<id>.daily_guard` copy đúng tier của Codex (l.226-229): **tắt guard = Card** (`.when(after==false)`), **bật = Direct**; đọc theo mặc định provider (Claude/agy false, Codex true); test `change_tier` cho cả hai.
- **Test mới:** (1) `applies`: Codex weekly-only on, Codex Plus loại, Claude có 5h vẫn áp khi bật, Claude tắt mặc định, agy không có bucket tuần → không áp, agy nhóm theo model; (2) Claude bật: `session_login_for` bỏ tài khoản bị chặn, mọi tài khoản bị chặn → từ chối đúng chữ + log; Claude tắt mặc định → không chặn dù over cap; (3) agy: lượt model nhóm A bị chặn, nhóm B không; (4) usage answer: `dailyGuard` chỉ khi áp, vắng khi agy không có weekly; (5) PATCH bật/tắt cả ba; (6) pre-flight Claude/agy ấm/nguội; (7) settings tool catalog.

### Test bổ sung (gate vi)
Claude Pacing không chiếu/không đọc lại/không `unchecked` khi thiếu reading; one-shot Claude bị/không bị chặn (d); chữ + subtype lượt Claude bị từ chối + mốc frees-up (b)(c); agy nhóm phụ lấy từ `extra.scoped` không có `windowHours`; usage answer agy có `groups`; p5 với record Claude/agy; backup/export round-trip `dailyGuardEnabled` (thiếu = mặc định provider); tier settings tool (Card/Direct); tài khoản `default` agy nhận guard; Plus (5h) bị pace khi bật; `capState` không có khối pacing.

## P2.2b docs/deviations.md
Một mục: (1) Daily guard có cho Claude và Antigravity, mặc định tắt, ẩn khi không có hạn mức tuần; (2) quy tắc ngày theo lịch local của máy (không còn slot UTC theo giờ reset); (3) Codex Plus (có 5h) giờ cũng bị pace khi bật — bỏ loại trừ ppm/227; (4) usage answer có `dailyGuard` (khoá cộng thêm); (5) `session_status.lastError` và từ chối trước khi giao là thêm so với TS.

## P2.3 Web: một thẻ chung, một khối Daily guard
- Tách khối Daily guard của `account-card.tsx` (l.~314-400) thành `daily-guard-row.tsx` (một component: tiêu đề, tooltip, trạng thái "Weekday d/5 cap x%", công tắc). `AccountCard` dùng nó; **Đợt A (tối thiểu):** Antigravity (vẫn `AccountCardShell`) và Codex (vẫn shell hiện tại) chỉ thay khối guard tự dựng bằng đúng `DailyGuardRow` đó, prop `dailyGuard` lấy từ `usage[id].dailyGuard` của server (không tính trong trình duyệt); Claude: `AccountCard` + công tắc mới. Việc chuyển hẳn Codex/agy sang `AccountCard` là **Đợt B** (P2.6).
- Vắng `dailyGuard` trong usage → không render khối (P2.1). Công tắc giống hệt ở cả ba (cùng aria-label, cùng vị trí, trạng thái đỏ khi `enabled && blocked`).
- Tooltip mới (bỏ "use UTC weekdays" và "Daily slots start at the reset time"): "Spreads the weekly quota across the five weekdays, 20% more each Monday to Friday from 00:00 by the server's calendar. Weekends keep the previous cap; what you do not use carries forward. Turn it off any time to use the remaining quota freely." Cùng chữ cả ba provider; sửa cả 2 chỗ chứa câu cũ.
- `src/shared/codex-daily-guard.ts` (Rust repo, dùng bởi web): thành `daily-guard.ts` chỉ còn kiểu `DailyGuardState` (account-card.tsx:31 import nó); hàm `dailyGuardState` tính ở trình duyệt **bị xoá** — bundle đi cùng binary nên không cần đường lui cho server cũ, và không còn lệch múi giờ phía trình duyệt. Test web: reader/hiển thị (có/vắng khoá, enabled+blocked đỏ, công tắc gọi đúng PATCH) cho cả ba provider.

## P2.4 Ảnh before/after (không dùng live)
- Scratch server (ppm-rs dùng **`PPM_RS_HOME`**, không phải `PPM_HOME`; mẫu `tests/e2e/account-usage-caps-e2e.mjs:26/50`): `env -i` với `PPM_RS_HOME=$(mktemp -d)` **và `HOME` scratch** (không thì server đọc đăng nhập thật trong `~/.claude`, `~/.codex`, `~/.gemini` và `sync_default_account` gọi agy thật), `PPM_RS_PORT` lạ (kiểm `ss -ltn` trước; KHÔNG 3210/8081/8080), `ANTIGRAVITY_AGY_EXE` trỏ một agy giả; binary "before" chạy CÙNG env đó, không bao giờ trỏ vào `~/.ppm-rs`; binary build từ worktree (`after`) và từ main `337228a8` (`before`, worktree riêng chỉ-đọc hoặc binary live copy). Seed bằng API: 1 Codex (api-key, weekly-only), 1 Claude, 1 Antigravity có weekly + 1 không có weekly (fixture usage), dùng fixture/e2e sẵn có (`tests/e2e/account-usage-caps-e2e.mjs` làm mẫu seed).
- Playwright: desktop 1280×800 và phone 390×844, trang Settings → Accounts, ba provider, trạng thái: guard tắt, bật chưa chặn, bật đang chặn, agy không weekly (không có khối). Lưu `~/.cache/p232/shots/{before,after}-{codex,claude,antigravity}-{desktop,phone}.png`; chụp trước không có Claude/agy guard (before) → khối chỉ ở Codex. Không dùng Playwright MCP trên live; không đụng `~/.ppm-rs`.

## P2.5 TS (ppm/227, worktree riêng, cùng đợt)
Danh sách file xác nhận ở bước TS-0 (grep): `src/shared/codex-daily-guard.ts` → `daily-guard.ts`; `src/services/codex-account.service.ts` (`dailyGuardBlockedIds`, pick); `src/services/account-pick.service.ts` / `account.service.ts` (Claude), `antigravity-account.service.ts`; `src/server/routes/codex-accounts.ts` + routes Claude/agy (PATCH + usage `dailyGuard`); `src/providers/codex-app-server/codex-provider.ts`; web `account-card.tsx`, `codex-accounts-section.tsx`, `claude-accounts-section.tsx`, agy section; tests `tests/unit/shared/codex-daily-guard.test.ts`.

## P2.6 (ppm/233) Thẻ tài khoản giống hệt nhau ở cả ba provider
Hiện: Claude dùng `AccountCard` (account-card.tsx, đã có slot `bucketRows`, `afterBuckets`, `resetCreditAction`, `usageCaps`, `capState`, `dailyGuard`, `reauthHint`…); Codex (`codex-accounts-section.tsx`, `AccountCardShell` + `CodexUsageRows` + khối guard + `CodexResetCreditButton` tự dựng) và Antigravity (`antigravity-accounts-section.tsx`, `AccountCardShell` + `AntigravityBucketRows`) dựng bố cục riêng.
- **Cả Codex và Antigravity chuyển sang `AccountCard`.** Không còn `AccountCardShell` dựng tay trong hai section đó (shell chỉ còn nằm bên trong `AccountCard`). Cùng bố cục, cùng thứ tự: tên/nhãn + chip trạng thái (Active, Disabled, Sign in again, **Cap reached**) → hàng usage → hàng caps (`AccountUsageCapsRow`, trần vẽ thành vạch trên thanh) → khối Daily guard (`DailyGuardRow`) → ghi chú đọc lần cuối/làm mới → nút (đổi tên, bật/tắt, xoá, xuất, đăng nhập lại) → footer.
- **Một mô hình dữ liệu cho các hàng usage:** `UsageRow[] = {key, label, util, resetsAt, windowHours, scope?}` dựng bởi hàm thuần mỗi provider (`claude-usage-rows.ts`, `codex-usage-rows.ts` đã có, `antigravity-usage-rows.ts` mới) rồi `AccountCard` vẽ MỘT kiểu thanh. **Không có dữ liệu thì ẩn dòng** (không 5h → không hàng 5h; không weekly → không hàng weekly, không Daily guard; không nhóm → không hàng nhóm), không dựng bố cục thay thế. `bucketRows` (slot cho kiểu riêng) bị bỏ khỏi hai section; Antigravity vẽ nhóm bằng `UsageRow.scope` (nhãn nhóm) trong cùng danh sách hàng.
- **Phần chỉ một provider có = mục tuỳ chọn của thẻ chung:** Claude Fable (`afterBuckets` → `extras.fable`), Codex reset credit (`resetCreditAction` → `extras.resetCredit`: chip + nút), Antigravity unread/`showUnread` (→ `extras.unread`). Mỗi provider truyền `extras` của mình; thẻ chung không biết provider nào.
- Chip "Cap reached", vạch trần, nút sửa trần, reset giờ, thẻ vô hiệu dùng đúng một component cho cả ba; Antigravity giữ caps theo nhóm qua cùng `AccountUsageCapsRow` (đã dùng chung ở cả ba).
- **Test web:** snapshot/DOM test cùng một bộ fixture usage cho ba provider khẳng định cùng cây phần tử (vai trò: tên, chip, hàng usage, caps, guard, nút) và ẩn đúng dòng khi thiếu dữ liệu; không còn import `AccountCardShell` trong `codex-/antigravity-accounts-section.tsx` (test nguồn). Ảnh chụp: desktop 1280×800 + phone 390×844, trước/sau, ba provider × các trạng thái ở P2.4 (+ Cap reached, + Fable/reset credit/unread, + thiếu 5h, + thiếu weekly).
- Rủi ro: vừa–cao về web (viết lại hai thẻ, 666 dòng agy). Giảm: làm sau (a)(c)(b) và guard server; một commit cho mỗi provider; ảnh trước/sau đối chiếu; không đổi API ngoài `dailyGuard`.

## P2.7 Hợp đồng API cho Android (ppm/234 — Android do chat khác làm, KHÔNG làm ở đây)
Tên field GIỐNG NHAU ở cả ba provider để Android chỉ cần một thẻ. Chỉ thêm, không đổi/xoá khoá cũ.
1. **Usage mỗi tài khoản** — `GET /api/accounts/usage` (Claude), `GET /api/codex-accounts/usage`, `GET /api/antigravity-accounts/usage`: trong usage của từng tài khoản có khoá `dailyGuard` **chỉ khi tài khoản báo hạn mức tuần** (và, riêng Codex, là gói chỉ-weekly): 
   `dailyGuard: { enabled: boolean, day: 0..5, cap: 0..1, used: 0..1, blocked: boolean, message: string }`.
   - `enabled` = công tắc của tài khoản (Claude/agy mặc định false, Codex mặc định true).
   - `blocked` = `used >= cap` (trạng thái thô); **đang chặn thật = `enabled && blocked`**.
   - `message` = đúng câu server từ chối bằng ("Daily guard reached: …").
   - **Khoá vắng ⇒ tài khoản không có hạn mức tuần ⇒ ẩn mục Daily guard và server không áp guard.** (Không bao giờ `null`/`{}`.)
   - Antigravity: verdict của nhóm chính; theo nhóm mà model dùng khi chặn (server-side), không cần client tính.
   - **Android không tự tính gì**: `day/cap/blocked` do server tính theo lịch local của máy chủ.
2. **Bản ghi tài khoản** — `GET /api/accounts`, `GET /api/codex-accounts`, `GET /api/antigravity-accounts`: mỗi tài khoản có `dailyGuardEnabled: boolean` (luôn có mặt, không để thiếu; thiếu ở dữ liệu cũ → server điền mặc định theo provider).
3. **Bật/tắt** — `PATCH /api/accounts/{id}`, `PATCH /api/codex-accounts/{id}`, `PATCH /api/antigravity-accounts/{id}` với body `{"dailyGuardEnabled": true|false}`; trả bản ghi tài khoản đã cập nhật (như Codex hiện tại). Idempotent; bật cho tài khoản chưa có hạn mức tuần được lưu và chưa áp (công tắc đã ẩn nên Android không gửi).
4. **Session status** — `session_status` / `send_to_session` / `create_session` (`sessions[]`/`status`): khoá tuỳ chọn `lastError: { message: string, at: ISO-8601 }`, chỉ khi lượt MỚI NHẤT của phiên kết thúc bằng lỗi và phiên đang idle (xem b1); vắng khi không lỗi. Thông điệp lỗi guard là chữ của `dailyGuard.message`.
5. **Từ chối trước khi giao** (b2): `send_to_session`/`create_session` có thể trả tool error `"Not started: the <Provider> account refused it. <message> …"` (văn bản, `isError: true`) thay vì `delivered`/`sessionId`.
6. **Subtype lượt bị từ chối** theo provider: Claude/agy qua đường cap/pacing ra `resultSubtype: "error_accounts_capped"` (cùng `turnStop.message` = chữ guard); Codex giữ lỗi thường (`error_during_execution`). Android dựa vào `lastError.message`, không vào subtype.
7. **Antigravity theo nhóm:** `dailyGuard.groups?: { gemini?: {...}, claudeGpt?: {...} }` — mỗi nhóm cùng shape `{enabled, day, cap, used, blocked, message}`, chỉ nhóm có bucket tuần; `dailyGuard` top-level = nhóm chính. Chặn thật theo nhóm của model của lượt.
8. **Tính lúc đọc:** `dailyGuard` được tính mỗi lần server trả usage theo lịch local của máy chủ → Android phải đọc lại sau 00:00 local (và sau mỗi reset tuần) thay vì giữ giá trị cũ.
9. **Bản ghi:** `dailyGuardEnabled` luôn có mặt trong `GET /api/accounts` và `GET /api/codex-accounts` (và agy); p5-accounts.mjs:30 so deepEqual TS↔RS → TS thêm cùng khoá cùng đợt; fixture p5 thêm record Claude + agy.
10. **Thẻ chung** Android đọc cùng bộ khoá usage hiện có (`fiveHour`, `weekly`, `weeklyScoped`, `usageCaps`, capState…) — P2.6 không đổi tên chúng; hàng nào thiếu thì ẩn (cùng quy tắc web).
Ghi chú: tài liệu hợp đồng này nằm trong plan để chat Android (ppm/234) đọc; test contract/unit phía Rust khẳng định đúng các khoá trên (xem test P2.2 (4)(5)).

## Điều kiện khi code phần 2 (gate APPROVE v2, 21/12 04:25Z)
1. **Mốc "frees up" của Pacing** = 00:00 local của ngày T2–T6 ĐẦU TIÊN có `cap > used` (không phải ngày kế tiếp bất kỳ), hoặc lúc reset tuần nếu tới trước. Test: used 70% khi hôm nay cap 40% → ngày kế cap 60% vẫn chặn, mốc là ngày cap 80%.
2. **Không thoát sớm khi không đặt cap:** `usage_caps::block_for` và `agy_block_for` (usage_caps.rs:787-792, `if !caps.any() return None`) hiện bỏ qua tài khoản không có cap; guard bật mà không có cap nào vẫn phải đọc reading và vẫn chặn. Test: guard bật + không cap → chặn.
3. **Model agy không nhận ra → KHÔNG áp guard** (cùng luật với caps: `agy_group_of_model(model)?` → không chặn); không model thì vẫn là nhóm chính (Gemini) như hiện nay. Một luật cho cả hai. (Sửa P2.2 "nhóm không xác định → nhóm chính".)
4. **Codex Plus đang có:** khoá `dailyGuardEnabled` của tài khoản Plus có thể đang là true (mặc định cũ) dù công tắc từng bị ẩn; bỏ loại trừ thì chúng bị chia nhịp ngay sau nâng cấp. Ghi rõ trong `docs/deviations.md` và trong nháp thông báo #j97; PM xác nhận trước khi đẩy sang hienlh. (Live: một tài khoản Codex prolite weekly-only → không ảnh hưởng.)
Gửi SHA + log gate của **đợt A** khi xong.
