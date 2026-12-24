# ppm/468 — Snooze ("Nhắc lại sau") cho thẻ Waiting on you

Nhánh `feat/ppm468-card-snooze` tách từ `b2d536b9a` (rust-beta4/0.28.0-train). Mới là kế hoạch, chưa code.
Mẫu giao diện: design `ppm468-card-snooze` (3 trang: máy tính, điện thoại, Telegram).

## TL;DR
- Hẹn giờ **không đổi trạng thái thẻ**: thẻ vẫn `open`, chỉ thêm cột `snoozed_until`. Nhờ vậy chat đang chờ vẫn chờ, trả lời/duyệt/rút thẻ chạy y như cũ.
- Mọi chỗ đếm và liệt kê "đang chờ" bỏ qua thẻ đang hẹn (giống cách thẻ báo cáo "hết hạn" đã bị bỏ khỏi bộ đếm, `report_cleanup.rs:54-61`).
- Một vòng hẹn giờ trong server: tới giờ thì xoá hẹn, đánh dấu `resurfaced_at`, báo mọi màn hình và gửi lại Telegram. Bật PPM lên là quét bù ngay.
- Thẻ bị rút, bị thay, được trả lời ở chat → trạng thái rời `open` → hẹn tự mất, không hiện lại.
- Thẻ có hạn (approval/question có `expiresAt`) hoặc khẩn: menu báo trước; chọn giờ sau hạn thì hỏi lại một lần.
- Telegram: nút "⏰ Later" đổi bàn phím tại chỗ thành các mốc; sau khi chọn còn nút "Show now".
- Miu: `chats_attention` thấy thẻ đang hẹn; tool mới `card_snooze` (hẹn / mở lại).

## 1. Code hiện có (đã đọc, nhánh train)

Lưu thẻ
- Bảng `assistant_cards`: `ppm-server/src/assistant/schema.sql:10-28` (status `open|answered|dismissed|resolved|gone|info`, cột `outbound`, `wake`, `telegram_refs_json`).
- Thêm cột kiểu cũ: kiểm `pragma_table_info` rồi `ALTER` (`storage.rs:631-633`, ví dụ `outbound_error`). Không có file migration riêng; `SCHEMA_VERSION = 12` (`storage.rs:18`).
- Đổi trạng thái compare-and-set: `card_store::cas_in` (`card_store.rs:107-144`). Báo màn hình + listener: `announce` (`:216-225`) → sự kiện WS `assistant:card`, `assistant:waiting_changed` (`:341-346`), kênh `changes()` (`:33-36`) cho Telegram và hàng đợi wake.
- Loại thẻ chờ quyết `WAITING_CARD_KINDS` (`card_store.rs:14`), báo cáo `REPORT_CARD_KINDS` (`:18`), danh sách SQL `WAITING_KINDS_SQL` (`cards.rs:25`).

Danh sách và bộ đếm "Waiting on you"
- `report_cleanup::list_waiting` (`report_cleanup.rs:74-86`) — dùng bởi `GET /api/assistant/cards/open` (`cards.rs:239-257`), bộ đếm `/api/assistant/waiting` (`mod.rs:297-303` → `waiting_summary::summarize`), `chats_attention` (`hub_tools.rs:335`), bàn thẻ Telegram `/cards` (`telegram/backend.rs:124`, `telegram/bridge.rs:629`).
- Đếm riêng theo manager: `managers.rs:79`. Gửi bù thẻ chưa đi Telegram: `card_relay.rs:1643`.

Dismiss
- Route `POST /api/assistant/cards/{id}/dismiss` (`cards.rs:17`, handler `:91-95`) → `card_actions::dismiss_card_as` (`card_actions.rs:438-460`), kiểm `rev` cũ bằng `stale_press`, chỉ cho `DISMISSABLE_CARD_KINDS` (`:431`: needs_decision, urgent, done, failed, budget).
- Restore/Undo: `card_store::restorable`/`restore` (`card_store.rs:172-189`).
- Web: nút ở thanh trên thẻ `src/web/components/assistant/waiting/waiting-detail-bar.tsx:33-36`, gọi ở `waiting-window.tsx:150-155,245-247`; menu thẻ `cards/card-menu.tsx:34-60` (chuột phải / nhấn giữ); API `src/web/lib/assistant-cards-api.ts:40`; store `src/web/stores/assistant-open-cards-store.ts:46-48,116,128`; bộ đếm `assistant-waiting-store.ts:64,89`.

Telegram
- Nút chỉ mang mã ngẫu nhiên `a:` + 16 ký tự, sống 24h, mất khi restart (`telegram/buttons.rs:7-9,29-61`).
- Dựng bàn phím thẻ `card_relay.rs` `build_message` (~`:649-733`): Dismiss cho needs_decision/urgent (`:719-723`), "OK (read)" cho done/failed (`:724-727`).
- Bấm nút: `inbound.rs` `press_action` (`:1440`), thẻ ở `:1472-1501` → `card_replies.rs:419-429`.
- Sửa bản tin cũ: `changed()` bỏ nút (`card_relay.rs:1341-1377`), `updated()` sửa kèm nút mới (`:1382-1413`).
- Cổng gửi (giờ yên lặng, gửi lại): `card_outbound.rs` — `on_created` (`:137-160`), `on_restored` (`:196-204`, không xét giờ yên lặng), `on_changed` (`:206-228`), `flush` (`:255-277`), `catch_up` (`:281-307`), bộ chia sự kiện (`:318-325`).
- Menu chọn mốc nhiều bước có sẵn để chép kiểu: thẻ task vừa tạo, menu hạn (`telegram/task_created.rs:34-40,392-421,553-647`), múi giờ `tasks_deck.rs:28,43`.

Nhắc thẻ quá lâu: `waiting_cards::mark_overdue` (`waiting_cards.rs:147`), bộ hẹn `manager_signals.rs:322-344`.

Hạn của thẻ: approval/question có `payload.expiresAt` (`waiting_cards.rs:73,105`; `manager_signals.rs:316`).

Thẻ bị rút/thay: `report_tools.rs:1290` (`withdraw_cards_in_db`), `supersedes` (`:387`) → thẻ sang `dismissed` với `answer.withdrawn`.

Tool Miu: `hub-tools.json` (`chats_attention`, `card_dismiss_reports`…), danh sách quyền `tool_policy.rs:25-72`, mẫu "mức bảo vệ" `report_cleanup.rs:337-396` (`call_dismiss` chỉ chạy trong lượt anh có nói; `call_restore` chạy mọi lượt).

Snooze của task (ppm/17) để chép kiểu
- Mốc: `src/web/lib/ppm-tasks/task-snooze-choices.ts:32-48` ("Tomorrow", "1 week", "Pick a date…", "Unsnooze"), chữ tiếng Anh, chỉ theo ngày.
- Máy tính popover 320px / điện thoại `BottomSheet` "Snooze until…" (`task-snooze-menu.tsx:34-68`), mục "Snoozed" gập được có nút "Unsnooze" (`task-snoozed-section.tsx:20-55`), toast có "Unsnooze" (`task-snooze-toast.ts:13-17`).
- Server task: tính lúc đọc, không có bộ hẹn (`tasks/schema.sql:91-94`, `digest_sections.rs:233-300`). Thẻ cần giờ chính xác và phải gửi Telegram đúng lúc, nên **không dùng lại được phần server**; chỉ dùng lại kiểu giao diện và chữ.

Nút và sheet: `src/web/lib/control-size.ts` (`TEXT_BUTTON`, `TEXT_CONTROL_HEIGHT` :11-19, `ICON_CONTROL_SIZE` :27), `components/ui/mobile-bottom-sheet.tsx` (`BottomSheet` :34), `components/ui/adaptive-context-menu.tsx`.
Lưu ý: nhánh Rust không có `docs/design-guidelines.md`; luật §3 lấy theo `src/web/CLAUDE.md:8` và `control-size.ts`.

## 2. Lưu trạng thái hẹn

Thêm cột vào `assistant_cards` (không tạo bảng mới: lọc ngay trong cùng câu truy vấn, xoá thẻ là mất theo):

| cột | ý nghĩa |
|---|---|
| `snoozed_until INTEGER` | ms, NULL = không hẹn |
| `snoozed_at INTEGER` | lúc bấm hẹn |
| `snooze_by TEXT` | `user` / `assistant` |
| `snooze_channel TEXT` | `ppm` / `telegram` / `chat` |
| `resurfaced_at INTEGER` | lúc tự hiện lại (để đưa lên đầu, chip "Reminder") |
| `snooze_count INTEGER NOT NULL DEFAULT 0` | số lần hẹn |

Migration: thêm vào `CREATE TABLE` trong `schema.sql` (DB mới) và một vòng `pragma_table_info` + `ALTER` trong `storage.rs` ngay sau `:633` (DB cũ). Index một phần `CREATE INDEX IF NOT EXISTS idx_assistant_cards_snoozed ON assistant_cards(snoozed_until) WHERE snoozed_until IS NOT NULL` đặt **sau** ALTER trong `storage.rs` (đặt trong `schema.sql` thì DB cũ chưa có cột sẽ lỗi). Không cần tăng `SCHEMA_VERSION`. Import từ TS (`import_ext/assistant.rs`) không bị ảnh hưởng vì cột cho phép NULL.

`render` (`cards.rs:191-223`) trả thêm `snoozedUntil`, `snoozedAt`, `snoozeBy`, `resurfacedAt`.

Mọi lần đổi trạng thái trong `cas_in` (`card_store.rs:126`) xoá luôn `snoozed_until` (đặt NULL) → thẻ đã trả lời/rút/thay không bao giờ hiện lại; Restore một thẻ bị rút cũng không mang hẹn cũ về.

## 3. Hẹn, mở lại (server)

Module mới `assistant/card_snooze.rs` (<200 dòng), phần tính mốc tách riêng `assistant/card_snooze_choices.rs`.
- `snooze(db, id, until, by, channel, rev, now)`: chỉ khi `status='open'` và `until > now + 1 phút`; ghi bằng `UPDATE … WHERE id=? AND status='open'` (CAS). Kiểm `rev` như Dismiss (`stale_press`). Trả thẻ mới; báo `announce(card, waiting_moved=true, "snoozed")`.
- `unsnooze(db, id, now)` ("Show now" / Undo): xoá hẹn, đặt `resurfaced_at=now`, báo `"resurfaced"` nhưng **không** rung Telegram lại (anh vừa tự bấm) — dùng `"unsnoozed"`.
- Cho mọi loại thẻ đang chờ: needs_decision, urgent, approval, question, rules_change, budget, done, failed. (Dismiss không cho approval/question/rules_change, nhưng hẹn thì được vì không trả lời gì.) Không cho thẻ nhắc đăng nhập MCP (`mcp_sign_in_notice::is_notice`) vì không có gì chờ anh.
- Bộ chọn: thẻ đang chờ quyết / báo cáo xếp như cũ; thẻ có `resurfaced_at` (chưa xử lý) lên đầu, mới nhất trước.

Route mới trong `cards.rs`:
- `POST /api/assistant/cards/{id}/snooze` body `{choice}` (id mốc) hoặc `{until}` (ms), kèm `{rev, confirmPastDeadline?}`.
- `POST /api/assistant/cards/{id}/unsnooze`.
- `GET /api/assistant/cards/snooze-choices?card={id}` → danh sách mốc tính theo múi giờ của anh và cảnh báo hạn của thẻ đó (xem §6).
- `GET /api/assistant/cards/open?snoozed=1` → thẻ đang hẹn, giờ hẹn sớm nhất trước (mục "Snoozed").

Mốc tính ở **server** (một chỗ cho cả web lẫn Telegram, đúng múi giờ `assistant.timezone`, đúng DST nhờ `jiff`):
`1h`, `3h`, `evening` (19:00 hôm nay), `tomorrow` (09:00 mai), `monday` (09:00 thứ Hai tới), cộng "Pick a date and time…" (web gửi `until`). Mốc đã qua hoặc còn dưới 30 phút thì ẩn; `monday` ẩn khi trùng `tomorrow` (hôm nay là Chủ nhật).

## 4. Đánh thức đúng giờ, sống qua lúc PPM tắt

Vòng `card_snooze::wake_loop` khởi ở `startup.rs` (cạnh các `tokio::spawn` ~`:889-1062`), chép kiểu `mcp_sign_in_notice.rs:428-439`:
1. Đọc `MIN(snoozed_until)` của thẻ `open` có hẹn.
2. Ngủ tới lúc đó, **tối đa 60 giây mỗi lần** (máy ngủ đông/đổi giờ hệ thống vẫn bắt kịp), hoặc dậy sớm khi có hẹn mới (`tokio::sync::Notify`).
3. Với mỗi thẻ tới hạn: `UPDATE … SET snoozed_until=NULL, resurfaced_at=?now, outbound='pending' WHERE id=? AND status='open' AND snoozed_until<=?now` (CAS, đua với trả lời/rút thì bên kia thắng, không hiện lại). Rồi `announce(card, true, "resurfaced")`.

Nhắc bù: lần quét đầu khi PPM bật lên chạy ngay, nên thẻ tới hạn lúc PPM tắt hiện lại liền. Phần Telegram bền nhờ `outbound='pending'`: nếu bridge chưa chạy, `catch_up` (`card_outbound.rs:281`) gửi khi kết nối — mở rộng câu `card_relay.rs:1643` để lấy cả thẻ có `resurfaced_at` (kể cả done/failed), gửi dưới một tiêu đề "Reminders you set: N".

Giờ yên lặng: thẻ hiện lại trong giờ yên lặng thì giữ (`held`) tới hết giờ như thẻ mới; thẻ `urgent` vẫn rung ngay (`rings_now`, `card_outbound.rs:113`).

## 5. Thẻ bị rút hay bị thay lúc đang hẹn

- Rút / thay (`supersedes`) / trả lời trong chat / approval hết hạn / chat mất (`sweep_gone_request_cards`, `card_store.rs:582`) đều đi qua `cas` → status rời `open` + xoá hẹn (§2) → vòng hẹn bỏ qua.
- Thẻ thay thế là thẻ mới: mặc định **hiện ngay** (nội dung mới) — cần anh chốt (câu hỏi 3).
- Manager sửa thẻ (`report_update`, sự kiện `"updated"`): giữ hẹn; nếu bản sửa đổi sang `urgent` thì mở hẹn ngay.

## 6. Hẹn không phải trả lời; thẻ khẩn / có hạn

- Không đụng `status`, `answer_json`, `assistant_card_replies` → chat vẫn bị chặn ở approval, manager vẫn chờ. Ghi rõ trên thẻ: "The chat keeps waiting".
- Nhắc "quá lâu" (`waiting_cards::mark_overdue`, `waiting_cards.rs:147`) bỏ qua thẻ đang hẹn; hết hẹn thì bộ đếm quá hạn chạy lại từ đầu.
- Thẻ có `payload.expiresAt`: `snooze-choices` trả thêm mốc "10 min before it expires", và đánh dấu `afterDeadline` cho các mốc sau hạn. Chọn mốc sau hạn: web hỏi lại một lần (mẫu 03), Telegram có nút riêng; server từ chối nếu thiếu `confirmPastDeadline: true`.
- Thẻ `urgent`: menu có dòng vàng "Marked urgent by the … manager", không hỏi thêm.

## 7. Telegram

- `build_message` (`card_relay.rs:~649`): thêm nút `⏰ Later` vào hàng nút chung (cạnh Reply/Dismiss, hoặc cạnh "OK (read)" của done/failed). Chỉ khi thẻ `open` và chưa hẹn.
- Bấm "Later": sửa bàn phím tại chỗ thành mốc (3 nút một hàng, "‹ Back"), chép `task_created.rs:553-647` (nhóm mã mới mỗi lần vẽ lại). Mốc lấy từ cùng hàm server (§3). Thẻ có hạn: mốc "trước hạn 10 phút" lên đầu, mốc sau hạn ghi "after expiry" và bấm là hẹn luôn (bấm nút sau hạn đã là xác nhận).
- Sau khi hẹn: method mới `Sink::snoozed(card)` sửa mọi bản sao — giữ chữ, bỏ nút trả lời, thêm dòng "⏰ Snoozed until 16:30 today. The chat keeps waiting." và một nút "Show now". Bàn thẻ ghim `/cards` không còn thẻ này.
- Tới giờ: `CardOutbound` thêm nhánh `"resurfaced"` → như `on_created` (xét giờ yên lặng), gửi **tin mới có chuông** với tiêu đề "⏰ Reminder you set"; bản cũ sửa thành "⏰ Reminded again below", bỏ nút. `"unsnoozed"` (anh tự bấm Show now): chỉ sửa bản cũ lấy lại nút, không gửi tin mới.
- Giới hạn có sẵn: mã nút mất khi restart và hết hạn sau 24h → nút "Show now" của thẻ hẹn tới thứ Hai sẽ báo hết hạn; khi đó mở PPM hoặc nhắn Miu. Không sửa trong việc này.
- Thêm `CardPress.op = "snooze" | "snooze_menu" | "snooze_back" | "unsnooze"` (`card_replies.rs:36-50`, xử lý ở `:419`).

## 8. Web (máy tính, điện thoại)

- `waiting-detail-bar.tsx`: nút "Snooze" (icon đồng hồ, phím `Z`) giữa Open chat và Dismiss, `TEXT_BUTTON`; dưới `@max-[40rem]` chỉ icon 22px. Không `min-h-11`, không `::after`.
- Component mới `waiting/card-snooze-menu.tsx`: máy tính Popover ~300px; điện thoại `BottomSheet` "Remind me again…" + màn chọn ngày giờ. Kèm `card-snooze-past-deadline-confirm.tsx`.
- `card-menu.tsx` (chuột phải / nhấn giữ) thêm mục "Snooze…".
- Mục "Snoozed" cuối `WaitingListPane`, gập được (nhớ theo máy như task), mỗi dòng: tiêu đề, dự án, "back at 16:30 today", nút "Show now". Bấm dòng mở thẻ, vẫn trả lời được.
- Store: `isWaitingCard` loại thẻ có `snoozedUntil`; sự kiện `assistant:card` chuyển thẻ giữa danh sách chờ và "Snoozed". Toast "Snoozed until …" có "Undo" (= unsnooze).
- Chip "Reminder" và viền trái cho thẻ vừa hiện lại.
- Chữ trên PPM giữ tiếng Anh như mọi thẻ dựng sẵn (luật đã có).

## 9. Tool của Miu

- `chats_attention` (`hub_tools.rs`): thêm `snoozed: [{id, title, project, kind, until, snoozedAt, by}]` và `waitingCounts.snoozed`; thẻ đang hẹn không nằm trong danh sách chờ.
- Tool mới `card_snooze` trong `hub-tools.json` + `tool_policy.rs:25-72`:
  - `{cards: [id…], until | choice}` → hẹn. **Mức bảo vệ: trực tiếp, chỉ trong lượt anh có nói** (như `call_dismiss`, `report_cleanup.rs:339-345`): hẹn không quyết gì và mở lại được, nhưng lượt PPM tự chạy không được giấu thẻ của anh. Thẻ có hạn trước mốc: từ chối trừ khi `pastDeadline: true` và anh đã nói rõ.
  - `{cards: [id…], unsnooze: true}` → mở lại ngay. **Trực tiếp, mọi lượt** (như `call_restore`).
- Thêm vào `instructions/read-tools.md` và `card_lookup` hiện giờ hẹn. Tool của `ppm-assistant` chỉ cần tên dễ đọc (ngoại lệ trong CLAUDE.md), nhưng phải có trong `ASSISTANT_TOOL_DEFINITIONS` để test phủ thẻ (`tests/unit/web/ppm-tool-card-coverage.test.ts`) qua.

## 10. Test

Rust (chạy trên Mac theo luật, worktree + `CARGO_TARGET_DIR` riêng):
- `card_snooze` trên DB trong bộ nhớ (`card_store::memory_db`): hẹn/mở lại; CAS khi thẻ đã đổi; `rev` cũ bị từ chối; không hẹn thẻ đã đóng hay thẻ MCP.
- `list_waiting`, `waiting_summary`, `managers.rs:79`, `card_relay.rs:1643` bỏ thẻ đang hẹn; `?snoozed=1` liệt kê đúng thứ tự.
- Đổi trạng thái xoá hẹn (trả lời, rút, thay, gone, restore).
- `wake_loop`: chỉ thẻ tới hạn; thẻ rút giữa chừng không hiện; khởi động với hẹn đã qua thì hiện ngay (nhắc bù); `outbound='pending'` rồi `catch_up` gửi khi bridge sẵn sàng.
- Mốc: múi giờ London/Saigon, ngày đổi giờ mùa hè, sau 18:30 ẩn "This evening", Chủ nhật ẩn "Monday", mốc trước hạn / sau hạn.
- `CardOutbound`: `snoozed` sửa bản sao; `resurfaced` trong giờ yên lặng thì giữ, urgent thì rung; `unsnoozed` không gửi tin mới.
- Telegram: dựng bàn phím có "⏰ Later", bấm → menu → chọn → sửa tin (theo kiểu test có sẵn trong `inbound.rs`/`card_relay.rs`).
- `mark_overdue` bỏ qua thẻ đang hẹn.
- Tool: từ chối khi lượt không có anh nói; từ chối qua hạn khi thiếu `pastDeadline`; `chats_attention` có `snoozed`.

Web (`bun test tests/unit`, HIEN-PC, kiểm >10 GB commit trước):
- Store: thẻ hẹn rời danh sách, vào "Snoozed", về lại khi `resurfaced`.
- Menu: hiển thị mốc từ API, cảnh báo hạn, hỏi lại khi qua hạn.

E2E (Playwright, HIEN-PC, desktop + 390px, server PPM nháp với `PPM_RS_HOME` và `HOME` mới):
- Hẹn một thẻ → mất khỏi list và bộ đếm → có trong "Snoozed" → "Show now" đưa về.
- Hẹn bằng `{until: now+5s}` → tự hiện lại lên đầu có chip "Reminder".
- Tắt server khi đang hẹn, bật lại sau giờ hẹn → thẻ hiện lại.
- Telegram dùng bridge giả (không gọi bot thật).

### Test viết trước (fail-first, đã có trên nhánh, CHƯA chạy)
- Khung API, thân `unimplemented!`: `ppm-server/src/assistant/card_snooze.rs`, `card_snooze_choices.rs` (khai báo trong `assistant/mod.rs`).
- `card_snooze_tests.rs` (13 test): rời list/bộ đếm nhưng vẫn open; không đụng reply chat đang chờ; loại nào hẹn được; từ chối (đóng, không có, <1 phút, `rev` cũ); hạn trước mốc cần xác nhận; rút/thay/restore xoá hẹn; trả lời trong chat thì không hiện lại; tới hạn lên đầu + `outbound='pending'`; nhắc bù sau khi PPM tắt; Show now không rung; hẹn lại thẻ vừa hiện; thứ tự mục Snoozed; tool `card_snooze` + `chats_attention` nói về snoozed.
- `card_snooze_choices_tests.rs` (9 test): mốc London thứ Năm, ẩn tối nay khi <30 phút, Chủ nhật bỏ "Monday", múi giờ Saigon, đổi giờ mùa hè, mốc trước hạn / sau hạn, hạn quá gần, `resolve`, múi giờ hỏng.
- `card_outbound.rs` (4 test mới trong `card_outbound_trace`): `snoozed` sửa bản sao, `resurfaced` rung tin mới, giờ yên lặng giữ (urgent rung), Show now không gửi, nhắc bù khi bridge lên. Cần thêm `Sink::snoozed` và sửa `FakeDeps::unsent_waiting` cùng `LiveDeps::unsent_waiting`.
- `waiting_cards.rs`: thẻ đang hẹn không bị nhắc quá lâu (bản thật `startup.rs:155` phải trả `snoozedUntil`).
- Web `tests/web/waiting-card-snooze.test.tsx`: store, store Snoozed mới, chữ "back at …", phím Z, API, nút trong thanh, menu mốc, hỏi lại khi qua hạn, mục Snoozed + Show now.
- Chưa có: test bàn phím Telegram (`build_message`, `press_action`) và test route HTTP — viết lúc code, theo test có sẵn của hai file đó.
- Worktree chưa có `node_modules` nên chưa chạy test web; Rust chưa chạy vì Mac đang dựng 0.28.0. Lần chạy đầu có thể lộ lỗi biên dịch nhỏ trong test.

## 11. Các bước làm (sau khi QL báo)

1. Cột + migration + `render` + xoá hẹn trong `cas_in`; lọc ở mọi chỗ đọc "đang chờ" (grep `status='open'` trên `assistant_cards`, xếp loại từng chỗ: đếm/nhắc → bỏ thẻ hẹn; chat vẫn bị chặn như `restart_scan.rs:685` → giữ).
2. `card_snooze_choices.rs` + `card_snooze.rs` + route.
3. `wake_loop` + nhắc bù + `CardOutbound` (`snoozed`/`resurfaced`/`unsnoozed`).
4. Telegram nút và menu.
5. `chats_attention` + `card_snooze` tool + chỉ dẫn Miu.
6. Web: nút, menu/sheet, mục Snoozed, toast, store.
7. Test Rust (Mac), unit web, e2e; review chéo bằng model khác.

## Đã chốt (QL, 24/12 15:29 UK, theo đề xuất)
- Tên nút PPM "Snooze"; Telegram "⏰ Later".
- Thẻ mới thay thẻ đang hẹn: hiện ngay.
- "Mốc hay bấm lên đầu": để sau (thứ tự cố định).
- Hẹn rơi vào giờ yên lặng: giữ tới hết giờ yên lặng; urgent vẫn rung.
- Approval có hạn: cho hẹn quá hạn sau khi hỏi lại một lần.
- Còn chờ anh: câu 1 (danh sách mốc) và duyệt mẫu.

## Câu cần anh quyết (bản gốc)
1. Danh sách mốc: 1 giờ, 3 giờ, tối nay 19:00, sáng mai 09:00, sáng thứ Hai 09:00, chọn ngày giờ. Giữ vậy hay đổi giờ (ví dụ tối 20:00, sáng 08:00)?
2. Tên nút trên PPM: "Snooze" (cùng chữ với task) hay "Remind later"? Telegram: "⏰ Later".
3. Manager thay một thẻ đang hẹn bằng thẻ mới: thẻ mới hiện ngay (đề xuất) hay hẹn tiếp tới cùng giờ?
4. "Mốc hay bấm đưa lên đầu": để sau (đề xuất, thứ tự cố định dễ quen tay) hay làm luôn?
5. Hẹn trùng giờ yên lặng: giữ tới hết giờ yên lặng (đề xuất), hay vẫn rung đúng giờ anh hẹn vì chính anh chọn giờ đó?
6. Approval có hạn: cho phép hẹn quá hạn sau khi hỏi lại (đề xuất), hay cấm hẳn?

## Rủi ro
- Bỏ sót một chỗ đọc "đang chờ" → thẻ hẹn vẫn bị đếm hoặc bị nhắc. Giảm: bước 1 grep toàn bộ, thêm test cho từng chỗ.
- Telegram mất mã nút khi restart: có sẵn, chỉ ghi chú.
- Vòng hẹn ngủ sai khi máy ngủ đông: giới hạn 60 giây mỗi lần ngủ.
