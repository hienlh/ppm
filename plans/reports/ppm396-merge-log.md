# ppm/396 — nhật ký gộp `rust-rewrite` vào nhánh tích hợp

Nhánh `merge/ppm396-rust-rewrite`, worktree `D:\ppm-wt\ppm396-merge`.
- Gốc: `ba1a23bae` (commit phát hành 0.28.0, chỉ đổi số phiên bản trên `b2d536b9a`) → không cần rebase về sau.
- Bên Thăng: `origin/rust-rewrite` tip `ce884da84` (fetch 24/12 22:30 giờ VN, chưa thêm commit).
- Gốc chung: `617b2da05`.

Mỗi dòng: chỗ chọn bên, lý do, cái bị bỏ. "Chưa biên dịch" = chưa qua Mac (QL cấm job Mac tới khi bản 0.28.0 dựng xong).

## Đợt 0 — số schema (commit `56d4a9b89`, chưa biên dịch)

| Chỗ | Chọn | Lý do | Bỏ gì |
|---|---|---|---|
| `SCHEMA_VERSION` | **20** (`storage::once::MERGED_SCHEMA_FIRST`) | Trên cả 12 (train) và 13 (Thăng); số 5–12 hai bên nghĩa khác nhau | Không bỏ gì; số cũ của hai bên chỉ còn dùng để nhận diện DB cũ |
| Cổng migration một lần | Bảng `schema_once(name, ran, at)`; mỗi migration quyết **một lần** theo tên | Không còn so `user_version == 10` → DB máy Thăng ở 10 không chạy nhầm | Cổng theo số của train (`version < 5`, `< 9`, `== 10`, `1..12`) chỉ còn dùng cho DB train **chưa gộp** |
| Nhận diện dòng DB cũ | Có bảng `run_outcomes` (Thăng tạo ở bản 6) hoặc version > 12 → DB Thăng; ≥ 20 → DB đã gộp; còn lại → DB train | Phải đọc **trước** khi tạo bảng (bản gộp tạo `run_outcomes` cho mọi DB) | DB Thăng ở đúng bản 5 (trước `run_outcomes`) bị xem là train bản 5: kết quả giống nhau cho mọi migration, chấp nhận |
| DB Thăng nhận migration nào | Chạy: sửa khoá dự án Windows (`normalize_project_keys`), sửa thẻ (`card_reply_repair`, rỗng vì Thăng không có bảng reply), giữ ngưỡng RAM 15/10 + tắt ngân sách không người trông (`keep_running_choices`), giữ ghi âm tiếng Việt (`keep_voice_language`), **và** bật cờ Nxsys-chỉ-Business (`keep_business_only`) | Bản Thăng chạy ngưỡng cố định 15/10 (`memory_guard/config.rs:5-6`), không có ngân sách, mặc định `vi` (`speech/mod.rs:177`). Bản Thăng **không có** luật Nxsys, nhưng QL chốt (24/12 22:33): luật là của anh, DB Thăng phải được bật như mọi DB train cũ để hành vi nhất quán. (Bản đầu của commit này bỏ qua nửa này; đã sửa.) | — |
| `keep_language_and_business_only::keep` | Tách hai nửa thành 2 cờ (`keep_voice_language`, `keep_business_only`); `keep` cũ chỉ còn cho test | Mỗi nửa một tên, để sau này quyết riêng được; hiện cả hai dòng DB cũ đều nhận cả hai nửa | Hai nửa không còn chung một transaction (mỗi nửa vẫn chỉ điền chỗ trống, chạy lại an toàn) |
| DB 0.28.0 (bản 12) | Không migration nào chạy, ghi `ran=0` | Giống hệt hành vi train | — |
| Test giả DB cũ | `once::make_pre_merge(db, version, rewrite)` (xoá `schema_once`, thêm/bỏ bảng đánh dấu) | Test cũ chỉ hạ `user_version`; giờ cờ đã ghi sẽ chặn | — |
| DDL (bảng/cột) | Không đổi: cả hai bên đều `IF NOT EXISTS` + kiểm `pragma_table_info`, chạy lại ở mỗi lần mở đầu tiên của tiến trình | — | — |

Việc kèm theo cho các đợt sau:
- Đợt 1 (learn, overnight) và đợt 3 (antigravity) mang vào các lệnh `learn::schema::ensure`, `learn::ensure_schema`, `overnight::ensure_schema`, `antigravity::ensure_accounts_table` của `storage.rs` bên Thăng, và chuyển test "a_version_N_database_gains…" của Thăng sang `make_pre_merge(…, true)`. Mỗi đợt thêm DDL thì tăng `SCHEMA_VERSION` thêm 1 (21, 22…), không bao giờ xuống dưới 20.
- Phần không phải tính năng của `storage.rs` bên Thăng (`with_resolved_parent`, `check_test_home` trong `resolve_data_home`, test dùng đường dẫn thật trên macOS) đi cùng `live_home_guard.rs` (add/add) ở đợt 4.

## Quyết định QL (24/12, chưa làm hết)

| # | Chỗ | Bên thắng | Đợt |
|---|---|---|---|
| 1 | TTS | Thăng | 2 |
| 2 | heavy_gate | **Bên mình** (luôn bật, một việc nặng mỗi lúc) | 5, sau cùng, phối hợp chat a5862f9c (ppm467) |
| 3 | Daily guard | Logic Thăng + giữ quota Codex bên mình | 3 |
| 4 | Giới hạn theo ngày, Antigravity | Lấy | 3 |
| 5, 12 | Nâng cấp 0.27, Console Host | Cộng hai bên | 6 |
| 6 | child_alerts / child_check | Giữ `child_alerts`, đưa ca thiếu của `child_check` vào; không chạy cả hai | 4 |
| 7 | Gợi ý tin nhắn | Bên mình + sửa ppm/153 | 4 |
| 9 | Hàng đợi tin nhắn khi CLI bị thay | Gốc bên mình + ca ppm/203 | 5 |
| 8 | Trình phát video | **Giữ bản hiện tại** (`native-video.tsx`); ppm/141 của Thăng **chưa lấy** (QL 24/12 22:34) | — |
| 10 | Model Claude mặc định | **Giữ bên mình** (Opus 5.6 + 1M); lấy thêm danh sách model từ CLI của Thăng nếu không đổi mặc định (QL) | 3 |
| 11 | Mic web | **Tự chọn theo máy**: có Whisper dùng Whisper, chưa có dùng nhận dạng trình duyệt + gợi ý cài Whisper (QL). Không phải bản nào của hai bên → viết mới khi gộp ppm/156 | 7 |

Các chỗ trùng khác: QL giao tự chọn bản tốt hơn, ghi lý do ở đây; chỉ báo QL lựa chọn sản phẩm thật sự.

## Đợt 1 — tính năng chỉ bên Thăng (cherry-pick `-x`, chưa biên dịch)

Cách làm: cherry-pick từng commit của tính năng theo thứ tự rr; mỗi xung đột lấy bên mình + đúng phần của tính năng đó. Phần của tính năng **khác** chưa gộp (learn, next-step…) mà commit kéo theo làm ngữ cảnh thì bỏ, tính năng đó tự mang vào khi tới lượt.

| Tính năng | Commit rr | Commit ở đây | Chỗ chọn / bỏ |
|---|---|---|---|
| Xem trước .xlsx/.csv (ppm/115) | 9641cd97d, 50cff5d79 | sạch | Thêm dep `quick-xml` (Cargo.toml); `Cargo.lock` phải sinh lại trên Mac |
| Duyệt nhánh (ppm/238) | 5514faa34, 8cb5ba5c8 | sạch | — |
| Rail ghim + More (ppm/164) | 24bda51be, 8e0a0bd4a, f64b3d941 | a59332b5a, 2fadcd0fe, f06a12905, **722e4c41f** | (1) Nút Assistant trên rail: **bỏ**. Bên mình đã chốt 18/12 (`3b4e8c003`) Assistant chỉ còn một chỗ là viên trên thanh trạng thái, bỏ nút rail và nhãn "new"; rail ghim của Thăng (15/12) đưa lại → `w:assistant` bỏ khỏi `rail-model.ts`, `nav-rail-pinned.tsx`, test sửa theo. (2) `ui_prefs_tests` của Thăng (gồm test `recentOpen` mà bên mình có code nhưng chưa có test): lấy |
| find_references (ppm/245) | fa885e1a9, e97039a72, 83ecd759a, e7d51c097 | 6bd1ad128, 914aa2a3a, 5b4dc4585, 6818b184f | Lấy công cụ + `user_scope.rs` (Thăng tách logic scope systemd ra module chung). **Giữ** `speech/tts/runner.rs` bên mình (TTS là đợt 2; bản Thăng ở đó dùng `user_scope`). Danh sách tool: hợp của `usage_breakdown` (mình) + `find_references`; `next_step` chưa vào. Shutdown giữ trình tự bên mình (+ `references.stop()`), không lấy `shutdown_unclean` của Thăng. Contract test: danh sách intro "chỉ ppm-rs" lấy hợp (id chưa có thì không lọc gì) |
| Hộp next-step (ppm/155, 191, 280) | — | **dời sang đợt 4** | Fallback của nó gọi `suggestions/live.rs` và nút gợi ý Telegram của kiến trúc gợi ý bên Thăng; đợt 4 lấy gợi ý **bên mình** làm gốc, nên next-step phải nối vào đó |
| Học từ lượt chạy (ppm/154) | 37 commit lọc `ppm/154` (14516e62a … 9a6e12c62) + 61042d75a; **bỏ** 804e0cfc4 (ppm/168, chỉ nhắc 154) | e55d9246f..2fff9ece4 (xen với ppm/162) + **1f7a88cd9** (sửa tên hàm cho nhánh này) | (1) Schema: `SCHEMA_VERSION = MERGED_SCHEMA_FIRST + 1` (21, một lần cho cả learn + overnight); `learn::schema::ensure` sau `assistant/schema.sql`, `learn::ensure_schema` + `overnight::ensure_schema` sau `tasks/schema.sql`, đúng chỗ như rr; không lấy số 6–10 của rr. Không bảng learn nào có khoá ngoại tới `run_outcomes`, nên `make_pre_merge(.., false)` vẫn xoá được nó. (2) Lượt gọi Haiku của người duyệt: rr gọi `suggestions/live.rs` (bên mình đã xoá, kiến trúc gợi ý bên mình thắng) → file đó **giữ xoá**; thêm `learn/one_shot.rs`: giữ đúng kiểu rr (`Provider`, `OneShotInput`, `OneShotError.usage`) nhưng chạy qua `suggestions::runtime::claude_one_shot` của mình (mở `pub(crate)`; vốn đã gửi effort low + no thinking). Giá: bọc `estimate_usd` (rr nhận f64, mình u64). Model mặc định: `suggestions::settings::DEFAULT_SUGGESTION_MODEL`. (3) `card_store`: bên mình không có hàm ghi thẻ chung → lấy `ASSISTANT_CARD_KINDS` + `insert`/`NewCardRow` của rr (có `lesson`). Danh sách kind trong CHECK của mình trùng rr nên `allow_lesson_cards` dựng lại bảng thẻ DB cũ được. (4) `CardPress` của mình (giữ `confirmed`, `rev`) thêm trường `lesson`. (5) `main.rs`: chỉ thêm `learn::triggers::start`, `learn::effects::start` sau `card_followup`; bỏ `suggestions::live::start`, `next_step::live::start`, `ShutdownSignals` của rr. (6) Bỏ phần next-step đi kèm: `NextStepBox`, `next_step_fallback` (choices, kiểu setting TS, client intro), `RUST_ONLY_TOOLS = ["next_step"]`; bỏ dòng gợi ý `suggestions::live::for_greeting` trong greeting; bỏ intro `open-for-user` rr chèn vào `intros.json`. (7) Contract p1/p8/p89: giữ danh sách của mình (đã hợp từ đợt ppm/245) → **1e42527fd** (rr lấy 2 lần, trùng 408a5044c) và **62e2e083b** rỗng, `--skip`. (8) Test bên mình đã xoá giữ xoá: `command-palette-built-in-items.test.tsx`. (9) `basic/turn_usage.rs`: test của rr gộp vào module test sẵn có. (10) Test storage: bản rr ở 77d6e4088 tự `CREATE TABLE learn_effects` → hỏng trên schema gộp; viết lại thành `overnight_tables_reach_a_database_at_versions_6_7_8_and_9` (tên ở tip rr, từ ppm/170): xoá mọi bảng `learn_*`/`overnight_*`, `once::make_pre_merge(&db, older, true)`, mở lại phải có lại đủ bảng và cột, version = `SCHEMA_VERSION`. (11) Tên hàm khác ở nhánh này (1f7a88cd9): `redact_log_text_keeping_chats`→`redact_log_text_keep_chats`, `test_fake_script::write_fake_script`→`test_fakes::write_fake`, `turn_usage::record(.., cold, Extra)`→`TurnFacts`. (12) Rail: Learning đã có trong rail ghim (`w:learning`, đợt ppm/164); rail cũ thêm nút chân như rr |
| Overnight (ppm/162) | 27 commit lọc `ppm/162` (c3ca204a9 … ce3d106d7) + 61042d75a (hard-limits: sqlite3 trên `ppm-rs.db` là DB của PPM) | cùng dải e55d9246f..2fff9ece4 + 1f7a88cd9 | (1) Schema chung số 21 (dòng trên). (2) Tool `overnight_propose`: `allowed_tools` 44→45, danh sách test `assistant/mcp.rs`, cổng `SessionToolGate::enabled` của mình (`\|\| overnight::tools::is_tool`), thẻ tool `overnightPropose` trong `ppm-tool-summaries-sessions.ts` (cạnh thẻ `design_share_*` của mình). Không thêm vào `tool-names.json` (rr cũng không: chỉ chat quản lý, không có công tắc). (3) `schedules::providers::insert_provider_session` `pub(super)`→`pub(crate)` và `pub(crate) mod providers` (night.rs gọi); không lấy dòng re-export của rr. (4) `accounts/retry.rs`: chặn đổi tài khoản của chat đêm đặt trước `pick_excluding(.., fable)` của mình. (5) `socket.rs`: `overnight::hook::chat_env` thêm vào `child_env` của mình, nên cả env lẫn dấu vân tay CLI giữ lại đều có; bỏ dòng hooks `with_native_suggestions` của rr. (6) Thẻ báo cáo sáng (`outcome-card.tsx`): giữ khung mình (`useCardWindow`, `ReportActions`), thêm pill theo `overnight.outcome`, Open chat chỉ khi có `sessionId`, dòng "Written by PPM Overnight."; không lấy nút Dismiss riêng của rr. (7) Bấm thẻ Overnight (ae46903ec): lấy `overnight_pressable` + `answer_overnight` (sau `stale_press` của mình). `card_ok.rs`, `card_relay.rs` giữ bản mình: mình không có `card_ok_shown`/`no_manager`, `okOffered` chỉ xét độ vừa nên thẻ đã bấm được. Web: mình không có cổng "no manager" → chỉ thêm `isOvernightCard` (ẩn ô trả lời, không đếm dòng trả lời). `decision-set-no-manager.test.tsx` (mình đã xoá) giữ xoá → mất ca Overnight rr viết trong đó. (8) Chỉ nhận bấm từ tab đang mở (67c0a3073): rr dùng `open_for_user.globals`, bên mình đã tách sang `user_devices::TABS` → thêm `Tabs::is_live`, `actor_of` lọc `clientId` theo nó; khối `UserDevices`/`GlobalClients` rr chèn vào `open_for_user.rs` không lấy; test dùng `TABS.register`. (9) `cards.rs` press: thêm `raise::apply_now`, giữ `shown(&s, ..)` của mình. (10) Plan doc chỉ rr có: lấy bản rr |
| Giao diện chat (ppm/152) | 72874d599, 06516b5fe, db245084b, 845362bdc, 8920c0015, ae05404e8, 1e7e459bd, 718ada641, 2875234cd, e68c76c8e, b8878ea1e, 13dbeb6cd | eb5110c6e..7e25fde93 + **489c289c3** (test fake CLI dùng helper nhánh này) | (1) Esc dừng lượt: `chat-tab` giữ `queuedEdit` của mình + thêm hook; `message-input` giữ chọn ngôn ngữ mic của mình (không lấy `useVoiceInput()` trống của rr). (2) Banner hạn mức từ 75%: chỉ prop `topBanner`; bỏ `onQuickReply` (next-step). (3) Tìm trong chat: menu ··· giữ "Learn from this turn" của mình + thêm Find; `globals.css` giữ viền focus "Waiting on you" + thêm highlight tìm; Mod+F không trùng phím nào. (4) Run in background: `chat/mod.rs` giữ `background_wake` + thêm `background_tool`; `socket.rs` nhánh `background_tool` đặt trước `suggestion_feedback`/`set_permission_mode` của mình, `tab_tx` đặt cạnh `answering_client`. (5) Trích chọn / hỏi bên lề, dòng tool gọn, khối Bash kiểu terminal, thẻ kết quả không phải chữ: sạch |

Rủi ro biên dịch (đợt 1, phần learn/overnight/chat UI; chưa chạy `cargo check`/`tsc`):
- `learn/one_shot.rs` (mới, tự viết): gọi `suggestions::runtime::claude_one_shot(&Server)` (mới mở, dùng `s.weak`), dựng `OneShotRequest { prompt, system, model, timeout_ms }`, re-export `suggestions::OneShotResult`; test `Scripted` trong `learn/runner.rs` cài trait này.
- `assistant/card_store.rs`: `insert`/`NewCardRow` lấy từ rr, dựa vào `uuid`, `params`, `Value` đã import sẵn.
- `assistant/cards.rs`: `actor_of(_s, ..)` + `user_devices::TABS.is_live`; `overnight_tab_check` dùng `card_store::read`, `api::db`, `Failure`. `user_devices::Tabs::is_live` mới (gọi `is_closed` trên `UnboundedSender`).
- `assistant/card_actions.rs`: `answer_overnight` dùng `Transition`, `Sent`, `already_answered`, `Actor.fetch_site/telegram_chat_id` của mình (tên khớp, chưa biên dịch).
- `chat/socket.rs`: `learn::chat_sink(turn.server, turn.project, turn.provider.as_str(), turn.id, turn.events, turn.state)` trên `Turn` của mình; `trace.set_scores`/`note_hard_limit` vào `session_trace::Recorder` của mình (áp sạch, chưa xem chữ ký); `child_env` thành `mut`; `background_tool::spawn(.., tab_tx)` với `device_tx` (`mpsc::Sender<String>`).
- `basic/turn_usage.rs`: `Totals`, `turn_part`, `totals_before` của rr thêm vào file mình; test scorecard gọi `record(.., &TurnFacts { cold_reason, ..Default::default() })`.
- `overnight/night.rs` gọi `schedules::providers::insert_provider_session` (chữ ký mình: 4 tham số, khớp) và nhiều API server khác (tên đều có, chữ ký chưa kiểm hết).
- Test `overnight/e2e_tests.rs`, `overnight/mod.rs`: `TABS.register` trả `(TabSlot, Receiver)`, giữ bằng `mem::forget`.
- TS: `outcome-card.tsx` (`CardLook`, tone `need`/`info`); `decision-set*.tsx` (`isOvernightCard`); `chat-tab.tsx` truyền `UsageLimitBanner` từ biến của mình (`servingAccount`, `preparation.pending`, `handleSelectAccount`); `chat-footer-tools.tsx` (`openUsageSignal` dùng setter của mình); `use-chat.ts` (`run_outcome`, `background_tool_result` trong bộ xử lý của mình); `message-input.tsx` (`escapeStops`, `topBanner`).
- Test web có thể lệch: `tests/web/overnight-report-card.test.tsx` render `OutcomeCard` của mình (có `useCardWindow`, `ReportActions`); các test learn/overnight rr viết trên `card-shell`/decision-set của rr.

## Kiểm theo luật QL (24/12 23:10) — áp cho mọi đợt

Luật 1: mỗi tool MCP mới của PPM có thẻ trong cùng thay đổi (CLAUDE.md "Every PPM tool gets a card"; `src/web/lib/ppm-tool-summaries-*.ts`; chặn bởi `tests/unit/web/ppm-tool-card-coverage.test.ts`).
Luật 2: mọi tính năng hay setting mới từ nhánh Thăng có setting Assistant đọc và đổi được (`assistant/settings_*.rs`), kèm mức bảo vệ (Direct / Card).

### Đợt 1 — luật 1 (thẻ)
| Tool | Thẻ | Trạng thái |
|---|---|---|
| `find_references` (ppm-tabs) | `ppm-tool-summaries-references.ts`, nối ở `ppm-tool-call.ts` | Có, chưa chạy test phủ thẻ |
| `overnight_propose` (ppm-sessions) | `ppm-tool-summaries-sessions.ts` (`case "overnight_propose"`) | Có, chưa chạy test phủ thẻ |

### Đợt 1 — luật 2 (Assistant) — **còn thiếu, đợt 7 làm**
| Tính năng / setting | Assistant hiện có? | Việc đợt 7 | Mức bảo vệ đề xuất |
|---|---|---|---|
| Công tắc tool `find_references` | Có: `ai.ppm_tools.*` sinh từ `chat/tool-names.json` | — | Bật = Card, tắt = Direct (sẵn có) |
| Công tắc tool `overnight_propose` | **Không**: tên không có trong `chat/tool-names.json` | Xem nó có phải tool bật/tắt được không; nếu có, thêm vào `tool-names.json` (và test liên quan) | như trên |
| Học từ lần chạy: hàng `learn` (`reflector`, `scorecard`, `daily_usd`, `model`, `effects`, `daily_card`, `auto_save`, `archive_offers`, `auto_archive`; `learn/settings.rs`) | **Không** | Thêm entry `learn.*` | Tốn tiền hoặc ghi không người trông (`reflector`, `auto_save`, `auto_archive`, tăng `daily_usd`) = Card; tắt/giảm = Direct |
| Qua đêm: cài đặt theo dự án (`enabled`, `autonomy`, giờ, `max_items`, `max_children`, `providers`, danh sách nguy hiểm; `overnight/settings.rs`) | **Không** | Thêm entry đọc được; mọi thay đổi cho đêm làm **nhiều hơn** đi qua thẻ như thiết kế của Thăng (`overnight/raise.rs`) | Nâng = Card (bắt buộc), hạ = Direct |
| Rail: `railPlacements`, `railClassic` (ui-prefs, server có kiểm) | **Không** trong `UI_PREF_WRITES` | Thêm vào `assistant/settings_misc.rs` | Direct |
| Chat ppm/152: `escapeStopsTurn`, `compactToolRows` | Chưa rõ: có vẻ chỉ lưu ở trình duyệt | Xác nhận; nếu chỉ thuộc thiết bị thì ghi "không áp dụng" | — |
| xlsx/csv, duyệt nhánh | Không có setting | — | — |

Brief các đợt 2–6 phải có hai luật này và tự lập bảng như trên cho đợt mình.

## Kiểm trên HIEN-PC sau đợt 1 (tip 5ade45365, 24/12 23:20)
- `tsc --noEmit -p tsconfig.json`: **0 lỗi**.
- Test web của đợt 1 (19 file thêm/sửa + `ppm-tool-card-coverage`): **166 pass, 0 fail**.
- Toàn bộ `tests/web` + `tests/unit/web` trong một tiến trình: 684 pass, 4 fail, 2 lỗi "window is not defined". Bốn file hỏng (`card-reply-result-controls`, `miu-inline-waiting-cards`, `previous-card-section`) chạy riêng đều **xanh** → do trạng thái dùng chung giữa các file khi chạy gộp, không phải do gộp nhánh. Chưa so với nền 0.28.0 chạy gộp cùng kiểu.
- Rust: chưa biên dịch (chờ Mac, lịch 21:25 UK).

## Đợt 2 — Giọng nói (nhánh `merge/ppm396-w2`, gốc `754ecfe84`, chưa biên dịch Rust)

Cách làm: 35 commit rr cherry-pick `-x` theo thứ tự rr (lô H của ppm/89 xen với ppm/156, 177, 211); 1 commit rr (`62a0f3119`) **không lấy**, viết mới. `docs/ts-sync.md` xung đột ở gần mọi commit docs → giữ bản mình lúc cherry-pick, gom dòng giọng nói vào **một** commit docs ở cuối (`77c1f2667`). `Cargo.lock` giữ bản mình (không sửa tay): phải sinh lại trên Mac. rr tip vẫn `47c59f516` (`ls-remote` 25/12 04:00 giờ VN).

| Tính năng | Commit rr | Commit ở đây | Chọn bên / bỏ / lý do |
|---|---|---|---|
| Native `__tts_synth__` (sherpa-onnx dlopen), cài có thử + khoá model | fe9f51d31, 0e1b61e2c | e40f8d73f, 2db86fe90 | **Bên Thăng** cho `speech/tts/{catalog,install,mod,runner}.rs` (add/add: lấy bản rr nguyên). `main.rs` thêm nhánh `__tts_synth__` + `tts::install::recover_at_start`; `speech/mod.rs` thêm `SpeechState.tts_job`. `tts_stub.rs` bên Thăng xoá: bên mình không có file này. |
| Voice reply (Listen, Auto-listen, stream, spoken text, index, audio) | 574455a41, 67fcd8d7b, 03de02165, 31f64bb08, 0a3fa4d4e | 647d3e2ce, 591f9fa44, ea70e918e, 8193eeb12, e10120832 | **Bên Thăng**: `speech/voice_reply/*`. `main.rs` xung đột: `speech::tts::start` (bên mình) → `speech::voice_reply::follower::start`, giữ `suggestions::start` của mình. `tab_tools/mod.rs`: giữ `references` của đợt 1 + `session_history` thành `pub(crate)`. |
| Telegram voice note | 9c42af3cb, 4aa94d77c | 871c352a0, 7862cda04 | **Bên Thăng**: `telegram/voice_reply.rs`, `sendVoice` có `duration`, `note_answer_turn`, `SenderBlocks`. `chat/rollout.rs` xung đột: giữ dòng `ai_messages::block` của mình và đặt nó ở đầu `decode_message_blocks`. |
| systemd scope cho tiến trình đọc | 8348804dc | 5c4d8941f | Lấy rồi **thay bằng bản tip rr** (`git checkout 47c59f516 -- speech/tts/runner.rs` trong 3ea8bcfac): dùng `crate::user_scope` như QL dặn. |
| ppm/156: giọng trình duyệt mặc định cho Listen/Auto-listen, đọc cả câu trả lời, Haiku theo 3 mảnh | 22cdfd8a3, a1179b9fd, ff6a7afd3, ea062bb8a, 26e8b948e, f639c3a76, 56f3c2853 | f822e0363, 691de41bf, bfa0d5b28, 01c51a02f, 32ad952bb, 7439b5d95, 619d0abd9 | Lấy nguyên. `message-input.tsx`: giữ `cn` của mình + thêm `noteDictated`. `p8-assistant-settings.mjs`: giữ danh sách `RUST_ONLY_INTROS` (hợp) + thêm `OWN_TEXT_INTROS`. |
| **Mic web mặc định (#11)** | 9f8579731 (lấy), **62a0f3119 (bỏ)** | 547fe76df; viết mới **057223955**, 5b781d9bf | 9f8579731 hiện lại bộ chọn Browser / PPM. 62a0f3119 (trình duyệt cho mọi máy) **không lấy**. Viết mới `speech-to-text-mode.ts`: máy chưa chọn → Whisper nếu host đã cài, chưa cài → nhận dạng trình duyệt + gợi ý (toast một lần mỗi lần mở trang, nút mở Settings → Voice Input; một dòng trong mục Speech to text); đã chọn rõ → giữ; engine không dùng được thì lùi sang cái kia (Firefox, Whisper đã gỡ). `voiceEngine` trong store thành `VoiceEngine \| null`; mục Settings có nút "Choose automatically"; bỏ chỗ ép về "browser" khi Whisper gỡ (lùi qua hàm thuần). Test `tests/web/speech-to-text-mode.test.ts`: ca có Whisper / không Whisper / đã chọn rõ + ca lùi + máy chủ không đọc cài đặt này. |
| Whisper nghe theo ngôn ngữ đã đặt, nhớ ngôn ngữ nghe được cho voice reply | 2839bce78 | 1dad8364f | **Giữ bên mình**: `voice_settings.rs` lấy nguyên bản mình (`chosen_language`, `keep_voice_language`, `language` null = theo trình duyệt); bản Thăng (`is_voice_language`, mặc định `auto`/`vi` theo hàng cũ) bỏ. **Lấy thêm** từ commit: `-oj` của Whisper CLI đọc ngôn ngữ nghe được (`TranscribeResult.language`), `VoiceMessageOutput.lang` + `lang` trong phản hồi, `lang_memo::remember` sau khi có transcript (bên mình chỉ nhớ khi ngôn ngữ ≠ auto). Giữ `ran_on`, log thời gian, GPU của mình. |
| ppm/177: nhiều model cùng lúc (Supertonic 3, VieNeu, Korva), txn cài, khoá model, chọn model trong Settings, int8 cần VNNI | 3d8ca6658, 101f76f68, 29446b3c1, ca85b4a2d, a7b059b1a, 60c206c23, e5716f1fc, 9751561da, 18080af16, 142e316f9, 476699d47, 2d4575448, 5f12012a1, b73d4e95b | 29db93fa5 … 179411709 (14 commit, cùng thứ tự) | Lấy nguyên. `Cargo.lock`: giữ bản mình. `ppm-server/Cargo.toml`: thêm `ort =2.0.0-rc.15` (load-dynamic), `tokenizers 0.22` (fancy-regex), `sea-g2p-rs` (path `../vendor/sea-g2p`). |
| ppm/211: Listen báo "trình duyệt không có giọng" + mở Settings → Voice Input | 9cf1cd385 | 5a61b3b05 | Lấy nguyên. |
| `docs` | 676f466cf | f39ee2d9f (+ 77c1f2667) | `deviations.md`: bỏ dòng `ppm __tts_synth__` (đã có lệnh). `ts-sync.md`: giữ bản mình, thêm hàng H + 9 hàng khác biệt có chủ ý + hàng mic mới; bỏ 2 dòng cũ về `tts_stub` và "không có intro voice-replies". |

**Bỏ phía mình (QL: TTS lấy bản Thăng):** 9 file `speech/tts/{audio,follower,index,paths,reply_keys,reply_settings,spoken,spoken_strip,stream}.rs` (đường chạy `bun <app>/scripts/tts-synth/main.js` trong `runner.rs` cũ); 2 lời gọi `tts::index::delete` ở `basic/sessions.rs` (×2) và `assistant/sessions.rs` (Thăng đã gọi `voice_reply::index::delete_all`); `Client::send_voice` cũ (không có `duration`) + `send_voice_reply_to_session` / `send_voice_reply` trong `telegram/bridge.rs`. Commit gom: **3ea8bcfac**. **Không còn ai gọi** đường bun trong Rust. `scripts/tts-synth/*.ts` và `scripts/npm-packages.ts` giữ nguyên (máy chủ TS dùng; ppm-rs không gọi).
**Giữ của mình, không đổi:** `speech/ogg_opus.rs` (giải mã Ogg/Opus thuần Rust), log thời gian các bước giọng nói (`speech/voice.rs`), `voice_settings::chosen_language` + migration `keep_voice_language`, Whisper GPU (`speech/gpu.rs`).
**Sửa tên cho nhánh này:** `test_fake_script::write_fake_script` → `test_fakes::write_fake`; `redact_log_text_keeping_chats` → `redact_log_text_keep_chats` (1fe3d6cf4).

**Giấy phép `vendor/sea-g2p`:** `Cargo.toml` `license = "Apache-2.0"`, `LICENSE` là Apache 2.0 nguyên văn của upstream (pnnbao97/sea-g2p v0.11.0, `b98ca19…`), `PPM-PATCH.md` ghi mọi thay đổi (chỉ `Cargo.toml`: bỏ PyO3, `crate-type = rlib`, khai `license`). Apache-2.0 cho phép phân phối kèm với điều kiện giữ LICENSE và ghi thay đổi: **đạt**. Từ điển 63 MB (`sea_g2p.bin`) không nằm trong repo, tải lúc chạy như component có SHA-256. Model VieNeu có chú ý riêng trong `catalog.rs` (NOTICE, caveats). Không cần dừng phần nào.

### Đợt 2 — luật 1 (thẻ)
Không có tool MCP mới của PPM trong đợt này (cả 35 commit lấy không thêm tool vào `ppm-sessions`, `ppm-tabs`, `ppm-db`, `ppm-design`, `ppm-assistant`). `ppm-tool-card-coverage` không cần chạy lại cho đợt này.

### Đợt 2 — luật 2 (Assistant)
| Tính năng / setting | Assistant hiện có? | Làm trong đợt / việc đợt 7 | Mức bảo vệ |
|---|---|---|---|
| `voice_reply.enabled`, `when`, `sid`, `speed`, `quality` | Có sẵn (`voice.reply.*` trong `settings_voice.rs`) | Đợt 2 chuyển đọc sang `speech::tts::settings::read` (bản Thăng) | Direct (như cũ) |
| `voice_reply.engine` (`browser` / `host`, mặc định `browser`) | Không → **đã thêm** `voice.reply.engine` | — | `browser` = Direct; chuyển sang `host` = **Card** (mỗi câu trả lời một lần Haiku + một tiến trình đọc trên máy) |
| `voice_reply.model` (Supertonic 3, VieNeu, VieNeu int8, Korva) | Không → **đã thêm** `voice.reply.model` | — | Direct (chọn trong số model đã cài; bản này chọn model chưa cài thì route trả lỗi) |
| `voice.reply.voice` (số giọng) | Có, tối đa 9 | Nâng `max` lên 24 (VieNeu có 25 giọng); `normalize` cắt theo model | Direct |
| **Cài / gỡ model giọng đọc** (tải 0.3–2 GB, `/api/speech/tts/install`, `/uninstall`) | **Không** (`settings_install` chỉ có component `whisper`) | **Đợt 7:** thêm component `tts:<model>` vào `settings_install` (kèm đồng ý giấy phép) | Cài = **Card** (tốn băng thông + đĩa, có điều khoản giấy phép); gỡ = Direct |
| Mic web "tự chọn theo máy" (`voiceEngine`, bộ chọn giọng trình duyệt theo máy) | **Không áp dụng**: thuộc thiết bị (localStorage, hạt `persistDevicePref`), Assistant không thấy máy khách | — | — |
| `voice-replies-2026-12` (câu hỏi tính năng) | Qua `bootstrap/choices.rs` (`voice_replies` → `voice_reply.enabled`) | — | như `voice.reply.enabled` |

### Kiểm TS (HIEN-PC, 25/12 03:40–04:10 giờ VN, không tsc nào khác chạy, commit trống 19–20 GB)
- `bun install --frozen-lockfile` trong worktree: 1053 gói.
- `tsc --noEmit -p tsconfig.json`: **0 lỗi** (code web ở `057223955`, sau đó chỉ sửa test và Rust).
- Test web từng file: `speech-to-text-mode` 5/5, `browser-voice` 12/12, `spoken-text-strip` 4/4, `voice-language` 5/5 (sau khi sửa dòng đọc mã nguồn cho khớp composer mới), `voice-reply-refusal` 3/3, `listen-no-voice` 2/2, `voice-model-settings` 10/10. Không có tool mới nên không chạy `ppm-tool-card-coverage`.
- Rust: **chưa biên dịch** (QL gom job Mac).

### Rủi ro biên dịch (đợt 2) — ưu tiên theo độ dễ lỗi
1. **`Cargo.lock` giữ bản đợt 1**: thiếu `ort`, `tokenizers`, `sea-g2p-rs` và các crate kéo theo (`memmap2`, `fancy-regex` 0.13 + 0.14, `bit-set`…) → `cargo` phải sinh lại; không dùng `--locked` ở lượt đầu. `ort =2.0.0-rc.15` `load-dynamic` và `tokenizers 0.22` không `onig`.
2. `speech/tts/vieneu/**` (rr: ~3 500 dòng, spike + parity chạy trên Linux với Python reference), `ffi.rs` (`dlopen`), `synth.rs`: Thăng viết, chưa chạy ở nhánh này. Test parity thật (`parity.rs`) đã `#[ignore]` (tải VieNeu ~760 MB, cần `PPM_RS_TTS_SPIKE_HOME`, `PPM_RS_TTS_GOLDEN_ARRAYS`): không chạy trên Mac mặc định. Phần còn lại dùng `tests/fixtures/tts/*` (có trong commit); Mac nên chạy `cargo test -p ppm-server speech::`, `assistant::telegram`, `bootstrap::choices`, `assistant::settings_voice`.
3. `speech/voice.rs`: `transcript.language` (trường mới trong `TranscribeResult`), `said`, `lang_memo::remember`, `VoiceMessageOutput.lang` (4 chỗ dựng). `transcribe.rs`: `build_args` thêm tham số `json_base` (2 chỗ gọi + 2 test).
4. `assistant/telegram/bridge.rs`: `voice_reply::spawn(queue.clone(), backend.clone())`, trường `Running.voice_replies` (abort khi stop) — tên biến `queue`, `backend` lấy từ bridge của mình, auto-merge sạch nhưng chưa xem kiểu. `client.rs`: `Upload.duration` thêm vào cả 4 chỗ dựng `Upload` (+ `fake`); `send_voice` bản mới 6 tham số. `own_answers.rs`: `AnswerTurn::key`, `note_answer_turn`, `anchor_answer_turn`; `mirror.rs`: gọi `note_answer_turn`.
5. `chat/rollout.rs`: `decode_message_blocks`, `SenderBlocks` (mới) — `strip_message_blocks` giờ gọi `decode_message_blocks(text).0`; dòng `ai_messages::block` của mình nằm đầu hàm mới.
6. `assistant/settings_voice.rs`: hàng mới `voice.reply.engine` (dùng `.reason(..).when(..)`, bất biến "có `card_when` thì có `card_reason`"), `voice.reply.model` (`values` lấy từ `catalog::MODELS`); test `the_rows_read_their_defaults…` thêm ca engine/model.
7. `bootstrap/choices.rs`: `voice_replies` + `askable` + test `auto_listen_waits_for_voice_messages…` (dùng `add_chat`, `settle_decided_in_settings`, `set`, `catalog` của file mình).
8. `main.rs`: `speech::tts::synth::main()` chạy trước các sentinel khác; thứ tự khởi động `recover_at_start` → `follower::start` → `suggestions::start`.
9. `tests` dùng `crate::test_fakes::write_fake` (warm-up chạy script một lần với `--ppm-warm-up`): các fake trong `tts/install.rs`, `runner.rs`, `parity.rs`, `voice_reply/audio.rs`, `speak.rs` đọc stdin hoặc `touch` marker — dòng guard của `write_fake` thoát trước code fake nên không ảnh hưởng; nếu test nào đếm số lần chạy, xem lại.
10. Test `ts-parity` (`tests/contracts/p89-feature-intros.mjs`: "tts status: RS answers as TS" với `settings.engine`, `models`…): cần máy chủ TS tham chiếu; chưa chạy.

### Câu hỏi còn mở (đợt 2)
- `docs/release-0.28-checklist.md` không có trên nhánh này, nên dòng ghi chú phát hành của `62a0f3119` ("mic web dùng trình duyệt mặc định, audio đi tới hãng trình duyệt") **không** thêm. Bản gộp có chính sách khác (theo máy); ai viết ghi chú phát hành cần dòng mới.
- Thẻ Assistant cài model giọng (bảng luật 2, dòng "Cài / gỡ model") để đợt 7.
- Tên `voice.reply.engine` là tên **mới** bên mình (rr không có hàng Assistant nào cho giọng đọc): nếu muốn khớp một quy ước khác, đổi trước khi đợt 7 gắn thêm.

## Theo dõi `origin/rust-rewrite` (luật QL 25/12: fetch và so với `ce884da84` trước mỗi đợt và trước merge cuối)
| Lúc (giờ VN) | Tip rr | Commit mới | Ghi chú |
|---|---|---|---|
| 25/12 00:38 | `ce884da84` | 0 | QL đã nhắn Thăng nhờ tạm dừng (17:37 UK), chưa trả lời |
| 25/12 01:39 | `47c59f516` | **84** (61 commit thường + 23 merge), fast-forward từ `ce884da84` | Thăng báo đây là đợt đẩy cuối rồi dừng. **Chưa gộp gì**: chờ QL đọc ước lượng bên dưới |

### 84 commit mới (`ce884da84..47c59f516`): phân loại, chưa gộp

Mọi commit thường đều có nhãn ppm/NNN. Merge `829c6cff8 "Merge branch 'main'"` chỉ là nhánh chính của rr (cha `e7b37ab46`), không kéo code TS.

**Schema:** không commit nào đổi `SCHEMA_VERSION` (bên Thăng vẫn 13), không có DDL mới ngoài fixture test. Cách nhận diện "> 12 → DB Thăng, ≥ 20 → DB gộp" vẫn đúng; nhánh gộp ở 21 nên máy Thăng không bị lùi.

| Nhóm | Commit (ppm/…) | File | File có nguy cơ xung đột* | Dòng thêm | Thuộc đợt | Giờ thêm |
|---|---|---|---|---|---|---|
| Giao diện tool/chat mới: mọi tool và agent call thành một dòng trong một khung, **bỏ hai kiểu cũ** (kể cả dòng gọn của ppm/152 vừa gộp); kiểu "Claude Code" quay lại thành lựa chọn; "Thought for Ns"; khối code có thanh tiêu đề; Wrap giữ dòng đang đọc | 289, 313, 319, 286, 298 (21) | 106 | 26 | +7,6k | **Đợt 1b mới** (sau check đợt 0+1, trước đợt 4/5); chồng ppm/152 | 5–7 |
| Lõi chat: tin của session Claude Code khác, chế độ quyền giữ khi tin chờ, hạ quyền có hiệu lực ngay, Antigravity dừng vì đổi chế độ, khởi động lại thấy việc nền, Design chat Bypass thật + hard limit luôn hỏi, CLI thoát nói lý do, Codex resume/fork/edit, vault làm sạch transcript Codex | 285, 295, 297, 300, 288, 303, 287, 291, 292, 304 (20) | 36 | 17 | +4,5k | Đợt 5 | 4–5 |
| Khoá dự án Windows: `project_key.rs` sửa lại hàng TS khoá theo thư mục viết thường (tasks, journal, rules, memory), **chạy mỗi lần khởi động**, có backup; tên dự án theo thư mục | 284, 294, 282 (10) | 47 | 20 | +2,2k | Đợt 4 | 3 |
| Trình duyệt AI không mất khi trang treo; tab cũ sau redeploy được bảo tải lại; hộp Permissions nói đúng Bypass hỏi gì | 271, 290, 293 (8) | 17 | 8 | +1,0k | Đợt 7 | 1,5 |
| Next-step giữ hộp tới cuối lượt; decision set không có "Send all" khi không thẻ nào nhận | 315, 213 (3) | 17 | 6 | +0,5k | 315 → đợt 4; 213 → đợt 1b | 1 |
| Listen báo trình duyệt không có giọng, mở Settings → Voice Input | 211 (1) | 2 | 0 | +0,1k | Đợt 2 | 0,5 |

\* "Nguy cơ" = file bên mình cũng đã sửa (train từ gốc chung, hoặc đợt 0/1 đã gộp): 65/209 file. 28 file chạm đúng chỗ đợt 0/1 vừa gộp (`chat/socket.rs`, `main.rs`, `api.rs`, `tab_tools/*`, `use-chat.ts`, `chat-tab.tsx`, `message-list.tsx`, `tool-cards.tsx`, `tool-row.ts`, `settings-store.ts`, `globals.css`…).

**Tổng thêm: ~15–18 giờ** → kế hoạch còn ~63–76 giờ (trước là 48–58).

Chỗ cần chọn bên khi gộp (chưa quyết):
1. **ppm/284 vs `normalize_project_keys` bên mình**: cùng sửa một lỗi (khoá dự án viết thường từ TS trên Windows). Bản Thăng rộng hơn (tasks, journal, rules, memory, gộp trang) và chạy mỗi lần khởi động; bản mình là migration một lần (cờ `normalize_project_keys`) và cố ý **giữ viết thường** ở `approval_rules`, `approval_pattern_tallies`. Đề xuất: lấy bản Thăng, bỏ cờ của mình, nhưng phải giữ hai bảng viết thường đó. Đợt 4 kiểm.
2. **ppm/289 bỏ kiểu dòng tool cũ** (gồm dòng gọn ppm/152): là thay đổi giao diện chat. Hỏi QL/anh đã duyệt chưa (xem câu hỏi gửi QL).

### Quyết định QL về 84 commit (25/12 01:41)
1. **ppm/289 (khung tool một dòng mới): lấy bản Thăng làm kiểu mặc định**, không giữ kiểu cũ làm lựa chọn (ppm/152 cũng của Thăng, chính Thăng thay). Điều kiện trước khi đợt 1b được gộp về:
   - Luật "Every PPM tool gets a card" vẫn đúng: tên đọc được, một dòng tóm tắt, trạng thái running/done/failed/stopped, nút mở task/chat, mở rộng xem đủ input/output; cả tên Claude lẫn Codex.
   - `tests/unit/web/ppm-tool-card-coverage.test.ts` xanh.
   - Thẻ riêng vẫn hiện: create_session, tab, device, database, vault, overnightPropose.
   - Nút theo design-guidelines §3 (chữ 28/26, icon 24/22).
   - Ảnh chụp desktop + 390px (lưu file trong plans/reports, không Artifact).
   - Khung mới làm mất thứ nào ở trên → sửa trên khung mới, không quay về kiểu cũ. Anh xem khi dùng beta.
2. **Khoá dự án Windows (ppm/284/294/282): lấy bản Thăng**, giữ `approval_rules` và `approval_pattern_tallies` cố ý viết thường, có test cho hai bảng đó; bỏ cờ `normalize_project_keys` của mình khi bản Thăng thay (đợt 4).
3. Lượt A giữ phạm vi, +ppm/211 vào đợt 2. Đợt 1b chạy khi một chat lượt A xong hoặc đầu lượt B. Tối đa 3 chat code cùng lúc, tính cả ppm/465, 467, 468 của QL.

## Đợt 1b — Khung tool một dòng (nhánh `merge/ppm396-w1b`, gốc `9526ae8de`, chưa biên dịch Rust)

25 commit rr (ppm/286, 289, 298, 213, 313, 319) cherry-pick `-x` theo thứ tự rr: `2ca94482a`..`08c28cf7f`; không bỏ commit nào. Thêm 3 commit của nhánh: `0b5fc68a8` (móc nối), `9fb08a641` (cỡ nút rule 3), `2a2ecef51` (test phủ thẻ + 2 lỗ nó tìm ra).

| Tính năng | Commit rr | Chọn bên / bỏ, lý do |
|---|---|---|
| Khối code có thanh tiêu đề (ppm/286) | 4befd27bd, 33703749b | Lấy khung rr (`code-block.tsx`); Send to terminal, Run, Run in terminal của mình rr cũng có. Bỏ prop `projectName` của `CodeBlockRunOutput` (thuộc "Add to current chat" của rr, chưa gộp). `ChatTabIdContext` (rr ở tính năng khác) thêm vào `markdown-context.ts` + provider trong `chat-tab.tsx` (`0b5fc68a8`) |
| Bảng, trích, sơ đồ kiểu chat (ppm/289) | 8bed33058 | sạch |
| Ghép call với result theo id (ppm/289) | ad6465b1a | `message-bubble`/`message-rows`: chỉ thêm `turnRunning`, `LateResultsContext`; bỏ phần bookmark lượt (tính năng rr khác). `use-chat`: `splitMidTurn: true` vào cả hai nhánh tách giữa lượt của mình |
| Mọi tool/agent call một dòng (ppm/289) | 37811891f | `tool-cards.tsx`: lấy bản rr (bản mình = gốc + ppm/152 cũng của Thăng, không có gì riêng). Thẻ `session-collab`: khung `ToolLine` rr + giữ của mình: pick model/effort, nhãn kind Codex, cảnh báo "routed" (dự trữ Codex). Mang theo phụ thuộc của khung: `command-title.ts` (ppm/188), `textBlocksOf`/`PREVIEW_CHARS` (ppm/175), trường `quiet`. Test rr `bash-title`, `shell-output-toggle`, `tool-row-output-size` lấy (thử khung mới); `next-step.test` giữ xoá (đợt 4) |
| Một khung, bỏ hai kiểu cũ (ppm/289) | 6b143e1c6 | Xoá `tool-row.tsx`, `bash-block.tsx`, setting `compactToolRows` (QL: kiểu mới là mặc định). `task-tracker` giữ import `shared/claude-task-items` của mình. `ts-sync.md`: thay 2 dòng ppm/152 bằng bản "Replaced by ppm/289" + dòng ppm/188; giữ các dòng TTS của mình |
| Stopped chỉ khi có bằng chứng (ppm/289) | a26af1d4a, 42901ad5e | **Rust**: `codex_events.rs`, `codex_history.rs` (agent Codex bị ngắt → `interrupted`). `codex_history/tests.rs`: chỉ lấy test của tính năng này; bỏ 3 test của tính năng rr khác (header index, mcp reopen) |
| Sửa nhỏ ppm/298 | f5d8d9010 … 025add0de | sạch |
| Decision set (ppm/213) | 004cf9200, 8b37f34ef | Bên mình không có "thẻ không manager" → helper mới `cardTakesAnswer` (`decision-set-model.ts`): thẻ nhận trả lời khi có ô trả lời (mọi thẻ trừ Overnight) hoặc có nút chọn. Không thẻ nào nhận → ẩn "Send all" và gợi ý phím chọn. `decision-set-no-manager.test` (mình đã xoá) giữ xoá; test mới `tests/unit/web/decision-set-takes-answer.test.ts` |
| "Tool calls in chat": Blocks / Claude Code (ppm/313) | 544dc549d … e5b14b32c | Lấy; thẻ collab kiểu Claude Code cũng mang pick/kind/routed. `chat-find-bar`: chỉ thêm `takePlace` |
| "Thought for Ns" (ppm/319) | 851751a1e … 3b5f555dc | **Rust lấy cả phần server của tính năng** (không ai khác mang): `basic/thinking_block.rs` (mới), `jsonl_parse.rs`, `subagent_stream.rs`, `chat/claude_messages.rs`, `chat/history.rs`, `session_trace.rs`, `android/h2_grpc.rs` (`pb_read_field`/`PbVal` → `pub(crate)`), `chat/socket.rs` (chỉ biến `thinking_open` + 2 chỗ phát dấu kết thúc + `mod narration_tests`). Test `socket_narration_tests.rs` cần `rig_with` → thêm vào `socket_notify_done_tests.rs` (`0b5fc68a8`: `rig` gọi `rig_with(FAKE_CLI, ..)`, `seed`, `Rig` và field `pub(super)`). `deviations.md`, contract `basic-lib.mjs` (`withoutBlockMarks`), `p5-chat`/`p6-controls`: chỉ thêm dòng ppm/319 |

### Đợt 1b — điều kiện QL
| # | Điều kiện | Bằng chứng |
|---|---|---|
| 1 | Luật "Every PPM tool gets a card" trên khung mới | `tests/unit/web/ppm-tool-card-coverage.test.ts` (mới, xem #3) vẽ **mọi** tool PPM qua `ToolCard` ở 4 trạng thái với input lạ: trạng thái `data-tool-status` đúng (running/done/error/stopped\|no-result), không "undefined", không tên thô. Nó tìm ra 2 lỗ (có từ trước đợt này), đã sửa trên khung mới: nhóm `memory_*` chỉ có tên → reader mới `ppm-tool-summaries-memory.ts` (+ test `ppm-tool-summaries-memory.test.ts`, output thật của `tab_tools/memory.rs`, lỗi, input lạ); thẻ DB với input không đọc được hiện tên thô → hiện nhãn (`Database query`…). Nút mở task (`ppm/512`, 26px trên phone) và "Open session" thấy trong ảnh |
| 2 | Tên Claude và Codex | Test trên chạy cả `mcp__ppm-<s>__<t>` lẫn `ppm_<s>:<t>` với `{server, tool, arguments}` |
| 3 | `ppm-tool-card-coverage.test.ts` xanh | **Nhánh Rust không có file này** (chỉ ở TS main, đọc danh sách tool từ service TS). Viết bản cho nhánh này: đọc danh sách tool server Rust cho phép (`ppm-server/src/chat/allowed_tools.rs`) cho ppm-sessions, ppm-tabs, ppm-db, ppm-design, ppm-assistant (gồm `overnight_propose`, `find_references`). **306 pass, 0 fail** (cùng test memory) |
| 4 | Thẻ riêng vẫn hiện | Ảnh: create_session (Created … opus · high, Open session), open_file (Opened … Open), db_query, vault_list, find_references, overnight_propose (test phủ). Định tuyến trong `ToolCard` giữ đủ: tab, collab, vault, settings, db, device |
| 5 | Nút rule 3 | `9fb08a641`: bỏ mọi 44px của khung mới (phone và `pointer: coarse`); nút chữ 28/26 (`.tl-act`, Run, Show more, `md-frame-act`, Open/Stop waiting dùng `TEXT_CONTROL_HEIGHT`, bộ chọn kiểu dùng `TEXT_BUTTON`), nút icon 24/22 (`.code-block-btn`, nút của Run output). Đo trong trình duyệt: desktop `tl-act` 28, `code-block-btn` 24; 390px `tl-act` 26, `code-block-btn` 22. Hàng tool giữ 29px như Thăng (hàng, không phải nút); hàng thẻ kiểu Claude Code 40px như trước. 44px **có sẵn từ trước** trong `chat-scroll-nav`, `message-list`, `plan-approval-card`, `activity-chip`… không đụng |
| 6 | Ảnh desktop + 390px | `C:\Users\PC\ppm\plans\reports\261225-ppm396-w1b-tool-frame-desktop.png`, `…-390.png` (Blocks, mặc định); thêm `…-desktop-claude-code.png`, `…-390-claude-code.png`. Trang tạm render `InterleavedEvents` qua Vite dev (cổng 5199, đã tắt đúng PID, đã xoá trang), Playwright + Chrome; 0 lỗi trang |

### Đợt 1b — luật 1 (thẻ)
Không tool MCP mới. Thêm dòng riêng cho `memory_search/read/write/forget` (trước chỉ có tên).

### Đợt 1b — luật 2 (Assistant)
| Setting | Assistant? | Mức |
|---|---|---|
| "Tool calls in chat" (`shellCommandStyle`: `card` = Blocks mặc định, `terminal` = Claude Code) | **Không áp dụng**: pref thiết bị, chỉ ở localStorage (`persistDevicePref`, không đẩy lên server), server không đọc được | Nếu muốn Assistant đổi: phải đưa vào `ui-prefs` trước (đợt 7 quyết); khi đó Direct (chỉ đổi giao diện) |
| `compactToolRows` (ppm/152) | Đã xoá cùng kiểu cũ | — |
| `escapeStopsTurn` (ppm/152) | Không áp dụng, cũng pref thiết bị | — |

### Kiểm TS (HIEN-PC, 25/12 04:20–05:10 giờ VN, commit trống 16–21 GB)
- `bun install --frozen-lockfile`; `tsc --noEmit -p tsconfig.json`: **0 lỗi** (lần đầu 1 lỗi `ChatTabIdContext`, đã sửa). Lần tsc cuối chạy trùng lúc với một tsc khác trên máy (mình kiểm và khởi động cùng lệnh, thấy muộn); xong bình thường.
- Test web chạy theo file (51 file + 2 file unit mới): **tất cả xanh**. `reply-field-pictures.test.tsx` fail 1 lần trong lần chạy đầu, chạy lại 3 lần đều 4/4 xanh (file không bị đợt này đụng).

### Rủi ro biên dịch (đợt 1b) — ưu tiên theo độ dễ lỗi
1. `chat/socket_narration_tests.rs` + `socket_notify_done_tests.rs` (`rig_with`, `Rig` `pub(super)`): test unix, dùng `message`, `rig_with`, `rig.events`.
2. `basic/subagent_stream.rs`: `StreamBlock::Thinking(String, Option<String>)`, `s.read_string(SIGNATURE_MAX)` trả `(value, truncated)` — kiểm chữ ký `read_string` ở nhánh này.
3. `basic/thinking_block.rs` (mới): dùng `android::h2_grpc::{pb_read_field, PbVal}` (vừa mở `pub(crate)`), base64.
4. `chat/socket.rs`: `thinking_open`, `crate::basic::thinking_block::{plain_end, live_end}`, `self.emit(..)` trên `Turn` của mình; `is_none_or` (Rust ≥ 1.82).
5. `chat/history.rs`, `chat/claude_messages.rs`, `session_trace.rs` (áp sạch, chưa xem chữ ký).
6. `chat/codex_events.rs`, `codex_history.rs` (`Mapped::Subagent { interrupted }`), `codex_history/tests.rs` (`include_str!` fixture `tests/fixtures/codex-calls-without-results.json`, `RolloutTailParser::feed_line(..).events[].ev`).
7. `basic/jsonl_parse.rs` + `jsonl_narration_tests.rs` (`Options { before_uuid, one_segment, session_dir }`, `parse(lines, &opts)`).

### Câu hỏi còn mở (đợt 1b)
- Tool `ppm-specs` (Spec mode: `spec_status`, `task_start`…) chưa có thẻ, hiện tên thô (`SERVERS` trong `ppm-tool-call.ts` không có `ppm-specs`); luật "Every PPM tool gets a card" chỉ kể 5 server nên test phủ chưa tính. Có muốn thêm ở đợt 7?
- "Tool calls in chat" là pref thiết bị: có cần Assistant đổi được không (phải chuyển sang `ui-prefs`)?
