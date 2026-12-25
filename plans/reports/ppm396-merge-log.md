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

## Đợt 3 — Tài khoản và giới hạn dùng (nhánh `merge/ppm396-w3`, gốc `754ecfe84`, chưa biên dịch)

Commit rr lọc `ppm/(227|229|232|273|235|237|242)`: 32, đúng danh sách QL giao. Ở đây: `a6e959986..ff19c863d` (31 commit: 28 cherry-pick `-x`, 3 commit sửa của nhánh này). Thông điệp mỗi cherry-pick có giải xung đột thêm một dòng `Merge (ppm/396): …` ghi chỗ chọn bên.

| Tính năng | Commit rr | Commit ở đây | Chỗ chọn / bỏ |
|---|---|---|---|
| Giới hạn dùng theo tài khoản (ppm/273) | 7efb39587, 1d68e880c, 2a7f4ae3d, fff8ad824 | **bỏ** 7efb39587, 1d68e880c (rỗng); a6e959986, 184dc9bbc | Train đã port ppm/273 (`7f1d819c0`, `277efdb13`): `usage_caps.rs` bên mình **trùng từng byte** với rr@fff8ad824, mọi dòng rr thêm ở 7efb39587/1d68e880c đã có (chỉ khác chỗ bên mình sửa tiếp) → giải hết về bên mình thì rỗng, `--skip`. Test `the_clis_own_followup_on_an_account_at_its_cap_is_stopped` đã có (lấy lại sẽ trùng tên). fff8ad824: lấy `switch_cap_refusal` (đổi tay tính cap Fable cho chat Fable) **sau** hai kiểm của mình (`reauthRequired`, credit hold Codex); giữ cả test bên mình lẫn test rr; test Overnight theo cap (Overnight đã vào đợt 1) |
| Giới hạn theo ngày Claude/Codex (ppm/227) | 4ad6e784b | f159513c7 | Sạch: `usage_caps.rs` bản rr làm gốc (bản mình = rr@fff8ad824 nên không mất hành vi nào của mình) |
| Giới hạn Antigravity theo nhóm model (ppm/227, 229) | f5e55c068, e702d09f1, 337228a8c | 997fadc65, 38dceb3b2, aa1e341aa | (1) Schema: `SCHEMA_VERSION = once::MERGED_SCHEMA_FIRST + 2` (**22**, một lần cho cả `usage_caps` và `daily_guard_enabled` của `antigravity_accounts`); `crate::antigravity::ensure_accounts_table(&db)?` sau `run_once_migrations`, như rr đặt sau migration. Không đụng phần khác của `storage.rs`. (2) Test rr `a_version_11_…` port bằng `once::make_pre_merge(&db, 11, true)` (bỏ `PRAGMA user_version = 11`, version kỳ vọng = `SCHEMA_VERSION`). Test rr `a_version_10_database_gains_approval_rules_removed` **không lấy** (bảng của bên mình, không thuộc tính năng). (3) `chat_misc.rs` đổi tay: thêm tra bản ghi Antigravity cạnh kiểm `reauthRequired`/credit của mình; nhưng bên mình chọn provider của chat chỉ Claude/Codex (`known(..).codex`), còn rr đọc `Known.provider` (thay đổi ngoài đợt) → **nhánh Antigravity ở route này chưa chạy**, ghi lại. (4) `settings_accounts.rs`: giữ `lowered` (reserve Codex) của mình, thêm `cap_spec(window)`, `raised_daily_5h`, mục `agy_cap_entry`. (5) deviations: thêm dòng ppm/227; **không** lấy dòng ppm/327 rr chèn kèm (tính năng bên mình, không thuộc đợt). (6) e2e: máy chủ `default` nhận cap (ppm/229) thay câu "default takes none" |
| Kế hoạch ppm/232 | ba436f511, a75dca5b4, 6226ed73a, 9c65c0c2b, 915e2607e | 17ebdeda9..762c5567e | Sạch (chỉ `plans/`) |
| Daily guard lịch địa phương (ppm/232) | 324968672, 1e382d718, 4e8b671eb, 2af4e933a, 06525f63f, 523e09529, c65c63fa3, b1be4a8c9 | 3f8577d9f, 3c684507a, a2366fcce, 8248c302e, 4baa7225c, 2464203dc, 93a37dbf4, 9ede75677 + **5183bdc4b** | Xem mục "Reserve Codex" bên dưới. Thêm: (1) `codex_daily_guard.rs` → `daily_guard.rs` bản rr nguyên vẹn (lịch máy, `host_date`, `frees_up_ms`, `enabled(provider, record)`, `refusal_log`, `usage_json`). (2) **Bỏ `paceWithSession`** (bên mình, 17/12, `1c486681d`): luật rr "mọi tài khoản có cửa sổ tuần đều được giữ nhịp, có cửa sổ 5 giờ hay không" (anh chọn 21/12, plan 9c65c0c2b) bao trùm nó → công tắc thành vô nghĩa; bỏ ở route PATCH, mục Assistant `accounts.codex.<id>.pace_with_session`, câu "Daily guard is on but not applied" (`codex_guard_note`, `inactive_reason`), khoá `paceWithSession`/`notApplied` trong `codex_quota_status`, công tắc "Pace the week" trên web. (3) `codex_quota_status` đọc `daily_guard::enabled("codex", …)` và lịch máy. (4) Session status `lastError`: chỉ lấy `last_error_for_traces` + `iso_ms` từ `session_trace.rs`; **không** lấy `last_answer_for_traces`/`TraceLastAnswer` (tính năng rr khác kéo theo làm ngữ cảnh). `collab_status` giữ các trường bên mình (`accountStatus`, `turnStop`, `queueCount`) + `receivedAt`/`lastError`. (5) `Chats::is_warm` (+ `set_warm_for_test`) thêm vào `socket.rs` (dòng móc nối). (6) `recorded_provider` (rr) → `basic::sessions::row_provider` (bên mình, cùng nghĩa). (7) Claude hết tài khoản: giữ `claude_accounts::unavailable_reason` của mình khi không có cap nào là lý do, thêm log WARN của rr. (8) **Không lấy** `accounts/orphans.rs` và `binding_usable` (ppm/184, tính năng rr khác). (9) `run-p1.sh`: thêm ref TS cho p5-accounts/p10-account-switch (`a6dbd9485`), **không** lấy dòng p8-telegram-path-links rr kèm. (10) p5-accounts `lifecycle`: bên mình không lọc khoá nào; chỉ thêm lọc `dailyGuardEnabled`/`dailyGuard` (Rust-only) |
| Model Claude từ CLI (ppm/235) | 1ad4695c8, 0d12c6b0a, 18140b033, e7f68fd23 | **bỏ** 1ad4695c8 (rỗng); 084beee6a, 2c5a04873, 826129bfe | 1ad4695c8: bên mình đã có Opus 5.6/Sonnet 5.6, giá, `ppm init` (và xếp **Opus 5.6 "recommended" đầu**); bản rr để Opus 5.5 "recommended" → giữ hết bên mình, `prepare.rs` thành dòng trùng → bỏ → rỗng. 0d12c6b0a: lấy `chat/claude_models.rs` (bảng + model CLI báo, nhớ ở `cli-models.json`), `remember` ở cả hai chỗ khởi động CLI trong `socket.rs`, kiểm Settings bằng `claude_models::ids`. **Giữ** `prepare::CLAUDE_MODELS` (bên mình `model_change.rs`, `learn/one_shot.rs` còn đọc). `suggestions/live.rs` giữ xoá. `proxy/agent.rs` giữ bản mình (bản rr gọi `provider_models_response`, tính năng khác; proxy `/v1/models` vẫn đọc bảng cứng). Test Settings ppm/235 port qua handler `models` của mình |
| Thứ tự picker (ppm/237, 242) | 6d5c5ae2b, eb3d8b554, d3aab7ef8, e61c715e8, 4b416e892, c7a77e7dd, 641ca8a7f | 36bc42271, d12b21c4d, 21cae91f8, 0342ea47f, b6f3c24ae, **9aee2ca22**, eb225a239, ff19c863d | **Mặc định giữ bên mình (QL #10)**: rr đặt `DEFAULT_CLAUDE_MODEL = "claude-opus-5-5"` (web + `src/types/claude-models.ts`) → đổi thành **`claude-opus-5-6`** (khớp config mặc định `basic/settings_ai.rs`, 1M bật ở `claude_spawn`); test web `ai-settings-default-model` kỳ vọng Opus 5.6 và đặt 5.5 trước 5.6 trong danh sách để chứng minh chọn theo id. Thứ tự họ Fable → Opus → Sonnet → Haiku (picker không còn lấy hàng đầu làm mặc định nên không đổi mặc định). 9aee2ca22: test thứ tự trong `claude_models.rs` theo bảng của mình (Opus 5.6 đứng đầu họ). `next-message-suggestions-settings.tsx` giữ bản mình (không có đổi provider ở đó), test rr của nó giữ xoá. Không chỗ nào ở server đổi mặc định |

### Reserve Codex (phần "giữ quota cho việc chỉ Codex làm được") đã chuyển ra sao
- Reserve nằm ở file riêng bên mình (`codex_reserve.rs`, `codex_reserve_route.rs`, `chat_work_kind.rs`), rr không đụng → giữ nguyên. Chỗ phải ghép là nơi nó móc vào guard:
- `GuardBlock` mang **cả** `reserve: bool` (mình) và `guard: Option<DailyGuardState>` (rr). `guard_blocked(s, accounts, class)` giữ tham số lớp việc của mình; thứ tự: guard (lịch máy) → cap → reserve (chỉ việc thường, chỉ tài khoản đặt reserve > 0).
- `guard_refusal(s, a, class, session)`: credit hold → Daily guard (lịch máy, log WARN rr) → reserve. `codex_turn_guard` gọi với `UserOwned` như trước (reserve để `session_login` quyết, vì nó dời được chat).
- `log_blocks` (rr) thêm dòng WARN cho lần từ chối do reserve.
- Kiểm trước khi gửi/tạo (rr ppm/232): `codex_cold_refusal(s, session)` đọc lớp việc của chat đã ghi (`class_of_session`); `codex_cold_refusal_for(s, session, class)` mới cho chat **chưa** ghi; `cold_refusal_for(s, provider, child, class)` thêm tham số `class`. `create_session` gọi với `class_of(declared_kind, ORIGIN_AI)` — đúng lớp mà dòng `chat_work_kinds` sẽ được ghi, nên: code/test/review/ops quá vạch reserve → từ chối trước khi tạo; media/script/codex-only → được dùng reserve; chat người mở → không bao giờ bị chặn. Đường định tuyến reserve sang Claude (`route_for_reserve`) chạy **trước** kiểm này như cũ (đã sang Claude thì provider không còn là codex).
- Pace tuần cạnh cửa sổ 5 giờ: nay luôn bật (luật rr), nên công tắc `paceWithSession` bỏ (xem bảng).
- Test: `codex_reserve_tests::the_first_turn_pre_flights_hold_ordinary_work_to_the_reserve` (5183bdc4b): việc thường bị từ chối với lời reserve, việc dành riêng và chat người mở thì không, chat đã ghi đọc lại đúng lớp, dưới vạch không chặn. Test cũ của reserve giữ nguyên.

### Đợt 3 — luật 1 (thẻ)
Không có tool MCP mới trong đợt này (rr chỉ đổi REST/route, setting, chặn lượt). Không cần thẻ.

### Đợt 3 — luật 2 (Assistant)
| Tính năng / setting | Assistant đọc/đổi được? | Mức bảo vệ | Ghi chú |
|---|---|---|---|
| Giới hạn theo ngày `dailyWeek`, `daily5h` (Claude, Codex) | **Có**: `accounts.<provider>.<id>.cap_dailyWeek`, `cap_daily5h` (`settings_accounts.rs`) | Nới (tăng, `daily5h` về null) = **Card**; siết = Direct | Test `the_daily_caps_and_an_antigravity_account_s_group_caps_are_settings_too` |
| Giới hạn Antigravity theo nhóm model (5 giờ, tuần, 2 loại theo ngày), cả tài khoản `default` của máy | **Có**: `accounts.antigravity.<id>.<gemini|claudeGpt>.cap_<window>` | Nới = **Card**; siết = Direct | |
| Daily guard Claude / Codex / Antigravity | **Có**: `accounts.<provider>.<id>.daily_guard` | Tắt = **Card** (cho tiêu quá phần ngày); bật = Direct | Codex có từ trước; Claude, Antigravity rr thêm (4e8b671eb) |
| Reserve Codex | Có từ trước: `accounts.codex.<id>.reserve_percent` | Hạ = Card; nâng = Direct | Không đổi |
| `paceWithSession` | Bỏ (không còn setting) | — | Luật "mọi cửa sổ tuần đều giữ nhịp" |
| Danh sách model từ CLI (`cli-models.json`), thứ tự picker | Không có setting (tự động) | — | Không áp dụng |
| Model mặc định Claude | Có từ trước (`ai.providers.claude.model` qua settings AI) | như cũ | Giá trị mặc định không đổi: Opus 5.6 |

Không còn mục luật 2 nào cho đợt 7.

### Kiểm TS (HIEN-PC)
- `bun install --frozen-lockfile` trong worktree (C: 23,8 GB < ngưỡng 25 của `ak host gate`: chạy với `--min-free-gb "25,C:\=23"`, `node_modules` ở D:).
- Test web/unit chạm file của đợt (`account-usage-caps`, `ai-settings-default-model`, `daily-guard-row`, `machine-guard-settings`, `tests/unit/claude-models-list`): **38 pass, 0 fail**.
- `tsc --noEmit -p tsconfig.json` (heap 4096 MB, commit trống 12,9 GB, không tsc khác): **0 lỗi**.
- `ppm-tool-card-coverage`: không chạy (không có tool mới).
- Rust: chưa biên dịch (Mac, trưởng nhóm gom).

### Rủi ro biên dịch (đợt 3; ưu tiên chỗ dễ lỗi)
1. `accounts.rs`: `codex_cold_refusal_for`, `cold_refusal_for(.., class)` (4 tham số; test helper `first_turn_refusal_for_new` đã sửa), `first_turn_refusal` (`row_provider(..).to_owned()` trong `api::db`), `claude_cold_refusal` gọi `usage_caps::claude_capped_ids`/`log_pacing_refusals`/`refusal_of`; `codex_turn_guard` gọi `guard_refusal(.., UserOwned, &session)` khi closure trước đã mượn `key` (clone) — `session` còn sống.
2. `accounts/codex_accounts.rs`: `GuardBlock` 5 trường ở 3 chỗ dựng; `guard_refusal(s, a, class, session)`; `log_blocks` (closure `short` dùng chung); `StateStore.zone_hours` + `local_date` (`#[cfg(test)] return …; #[cfg(not(test))] daily_guard::host_date(ms)`); đổi tên `codex_daily_guard` → `daily_guard` ở mọi chỗ (`use super::{daily_guard, codex_reserve, store, usage_caps}`).
3. `collab/create.rs`: kiểm `cold_refusal_for(&s, &provider, &child, class)` đặt sau khối model/effort của mình, dùng `declared_kind` (sau đó còn được `clone()`), `task`, `text_result`.
4. `collab/mod.rs` (`status`): biến `trace: Option<Option<rusqlite::Connection>>` trong closure `move |db|`; `session_trace::open(&s.home).ok()`; `last_error_for_traces`.
5. `chat/socket.rs`: `Preview.received_ms` (`#[derive(Default)]`), `collab_status` thành `let mut status … status`, `is_warm`, `set_warm_for_test` (`#[cfg(test)]`), `claude_models::remember` ở chỗ CLI khởi động lại (biến `init` trong phạm vi); `agy_account_capped`, `refuse_capped` trong lượt Antigravity (auto-merge từ f5e55c068).
6. `basic/chat_misc.rs`: `switch_cap_refusal` (`caps::agy_group_of_model`, `agy_block_for`, `agy_group_label`), `antigravity::get_account(..)?` trả `api::Failure` trong closure; test Fable dùng `StatusCode` (đã import).
7. `assistant/settings_accounts.rs`: sau khi bỏ `pace_with_session` và `codex_guard_note`: biến `lines` không còn `mut`; mục `daily_guard` Claude (`r3/w3`), Antigravity (`r4/w4`); `cap_spec(window)`, `cap_value`, `raised_for`.
8. `assistant/codex_quota_tools.rs`: `daily_guard::verdict(&quota, now, &daily_guard::host_date)` (fn item → `&dyn Fn`).
9. `chat/claude_models.rs` (mới, `regex`, `plog!`), `chat/prepare.rs` (`validate_provider(home, …)`, `apply_changes(home, …)` ở mọi chỗ gọi, kể cả 3 test của mình đã thêm `Path::new("/nonexistent-ppm")`), `basic/settings_ai.rs` test gọi `models(State(..), Path("claude".to_owned()))`, `extensions/host.rs` `list_models_reply`.
10. `storage.rs`: test `a_version_11_…`, `a_version_12_…` (`make_pre_merge(&db, 11|12, true)`: tạo bảng đánh dấu rr; DB đã có `run_outcomes` nên `CREATE TABLE IF NOT EXISTS` không đổi gì).
11. `session_trace.rs`: test `the_last_error_is_the_newest_turns_and_only_when_it_failed` dùng `params!`, `json!`, `open` (đều có trong module).

Test Rust nên chạy trên Mac (lọc): `accounts::`, `daily_guard`, `usage_caps`, `codex_reserve_tests`, `antigravity::`, `assistant::settings_accounts`, `assistant::codex_quota_tools`, `collab::create`, `collab::send`, `collab::`, `session_trace::tests::the_last_error`, `storage::tests::a_version_1`, `chat::claude_models`, `chat::prepare`, `basic::settings_ai`, `basic::chat_misc`, `extensions::host::list_models_tests`, `chat::socket_internal_tests` (cap/follow-up).

### Câu hỏi còn mở (đợt 3)
1. **Codex Plus bị giữ nhịp từ nay**: theo luật rr (anh chọn 21/12), mọi tài khoản Codex có cửa sổ tuần và guard đang bật (bản ghi cũ không có khoá = bật) sẽ bị giữ nhịp, kể cả tài khoản Plus có cửa sổ 5 giờ mà trước đây được miễn (bên mình chỉ giữ nhịp khi bật `paceWithSession`). Tài khoản Plus của anh đang tắt `paceWithSession` sẽ bắt đầu bị chặn theo ngày sau khi lên bản này. Cần QL/anh xác nhận (hoặc tắt Daily guard ở các tài khoản đó khi nâng cấp).
2. Contract `run-p1.sh` trỏ ref TS của nhánh Thăng (`a6dbd9485` cho p5/p10, `2541da621` cho basic-chat/basic-settings-access); repo TS tham chiếu của mình có thể không có hai commit này → đợt 7 cần chọn ref TS phù hợp.
3. Route đổi tài khoản tay (`chat_misc.rs::account`) bên mình chỉ phân Claude/Codex, nên chặn theo cap Antigravity ở đó chưa có tác dụng tới khi `Known` mang provider (thay đổi rr ngoài đợt). Đợt 4/5 hay 7?
4. `model_change.rs` (đổi model giữa chat) vẫn kiểm theo bảng cứng `prepare::CLAUDE_MODELS`, không theo model CLI báo; Settings thì đã nhận. Có nên nới ở đợt 5 (lõi chat)?

## Điều phối lượt A (trưởng nhóm)
| Lúc (VN) | Việc | Kết quả |
|---|---|---|
| 25/12 04:02 | Gộp đợt 2 (`merge/ppm396-w2`, tip 75fadf2ec) | merge --no-ff `9526ae8de`, không xung đột |
| 25/12 04:03 | Mở đợt 1b (chat 01a48e69, gốc 9526ae8de) | đang chạy |
| 25/12 04:08 | Gộp đợt 3 (`merge/ppm396-w3`, tip 62c8cc2ce) | merge --no-ff `a6aa2c116`, không xung đột (w2∩w3 chỉ ở `docs/deviations.md`, merge log); schema 22 |

Việc chuyển từ đợt 3:
- **QL chốt 25/12 04:08 (giữ luật Thăng):** bỏ `paceWithSession` (pace tuần cạnh cửa sổ 5 giờ) của Codex daily guard vì luật giữ nhịp mọi tài khoản có cửa sổ tuần của Thăng bao trùm; tài khoản Codex Plus đang bật guard sẽ bắt đầu bị giữ nhịp theo ngày sau nâng cấp. Không tự tắt guard ở tài khoản nào; người dùng tắt được trong cài đặt tài khoản (`daily-guard-row.tsx`, công tắc có sẵn), Assistant tắt = Card.
- Đợt 5: `chat/model_change.rs` nhận model CLI báo (hiện chỉ bảng cứng).
- Đợt 7: ref TS của `tests/contracts/run-p1.sh` (đang trỏ ref TS nhánh Thăng a6dbd9485, 2541da621); chặn cap Antigravity ở route đổi tài khoản tay (`basic/chat_misc::account`, cần `Known` mang provider); câu release notes mic "theo máy"; thẻ cài model giọng (`settings_install`, `tts:<model>`).

## Nháp ghi chú phát hành beta 0.28.1 (gom dần, đợt 7 đưa vào CHANGELOG)
- Daily guard now paces every Codex account with a weekly window, Plus included. (QL 25/12; turn it off per account in Settings → Accounts)
- Voice input on the web picks its engine by machine: Whisper when installed, otherwise the browser's own recognition with a hint to install Whisper. (đợt 2, #11)

## Đợt 6 — Console Host, nâng cấp 0.27 → 0.28, supervisor (nhánh `merge/ppm396-w6`, gốc `754ecfe84`, chưa biên dịch)

48 commit rr được giao. **7 đã có trên train theo patch-id** (`git cherry`), không lấy: 65154ffd5, 889517d49, 5d922a5c2, 7af270820 (= a716aa943), cd1f3c348, 53b87cc6b, 85a5a5ebf. Còn 41: cherry-pick `-x` theo thứ tự rr, `54f3eb098..84ca8009b` (40 commit; 32 pick + 3 commit chuyển ý + 2 commit sửa cho nhánh này).

Phát hiện chính: **train đã port riêng phía PPM của Console Host** (ppm/275, 14/12: `ops/console_host_{pipe,status,files,relay,passkeys,admin_unlock}.rs`, `/ws/console-host-relay`, `PUT /files`, `copied-files`, `restart-machine`), **`ppm_status.remoteDesktop`** (f81636081, a0a1156c0) và **toàn bộ web nhóm M/L/C** qua đồng bộ web TS (c52f56f61) + thiết kế lại cửa Remote Desktop (0df3132bc, 3d4803b1f). Bản rr là port song song của cùng thứ → giữ bản mình (có phần an ninh: Assistant quản passkey, admin qua Tailscale không passkey, chặn Origin-less), chỉ lấy phần bên mình **thiếu**: test, contract cặp, gói viewer ký sẵn, bộ thử Windows VM, các sửa lỗi nhỏ (body rỗng, EISDIR, umask).

| Tính năng | Commit rr | Commit ở đây | Chỗ chọn / bỏ |
|---|---|---|---|
| Một PPM mỗi DB (khoá do OS giữ) | 618d3dffe | 54f3eb098 | Lấy `supervisor/{instance_locks,process_lock}.rs`, khoá start/supervisor trong `lifecycle.rs`, `supervisor/mod.rs`, `watchdog.rs`. **Nửa Telegram bỏ**: train đã có (a7c7cd781, `telegram/read_lease.rs`). `watchdog`: giữ `.watchdog-check-lock` + `stalled_027::finish` của mình, thêm khoá start sau nó; "supervisor còn sống" = theo status.json **hoặc** khoá supervisor đang bị giữ (sau bước finish 0.27). Self-replace hỏng: `swap_back_failed_release` (mình) trước, rồi `reclaim_supervisor_lock` (rr) |
| Stub module TS 0.27 import lúc thoát | 72fc7fc94 | d94af9059 | **Một tên**: giữ `TS_IMPORT_STANDINS` (mình), thêm `src/services/ppm-instance-locks.ts` (`handOffSupervisorInstance`, `reclaimSupervisorInstance`) của rr; bỏ `TS_EXIT_STUBS` và vòng ghi thứ hai; comment `npm-packages-dry-run.sh`, `ts-upgrade-container.sh` đổi theo. Rust không nhắc tên này ở đâu (đã grep `ts_upgrade.rs`, `upgrade.rs`, `autostart.rs`). `ppm restart` trao tay supervisor 0.27 (`restart_from_ts`, `is_ts_supervisor`): lấy |
| Container nâng cấp 0.27/0.26 → 0.28 (T11, kịch bản A–G) | e3d9358dc, c8f006c78, 64f8fda66, 2ecf5b309 | 7edc254d1, d5fda4cf4, 9d8936466, 591faf6b1 | `npm-dist-tags-peer.mjs`: **giữ cả hai** — metadata từng version cho `upgrade_offer` (mình) + `GET /@hienlh/ppm/latest` cho 0.26 (rr). Route `latest` đặt trước (route theo version sẽ đọc "latest" là version); route theo version chỉ chạy khi có `REGISTRY` (container của rr không đặt nó) |
| Trang chờ khi dữ liệu TS < 0.26.52 | 50320125e, c934920ef, 659665c40, 553b6a6e6 | 68c96d243, 9bacd98d0, 4abcdcd02, a1b780d85 | `supervisor/too_old.rs` lấy. `CliContext`: **giữ luật mình "chỉ `ppm start` import"** (ppm/262, `from_profile_importing`), thêm cờ thứ hai của rr: `build(may_import, too_old_ok)`. `for_lifecycle` (status/stop/down/restart/logs) = không import, dữ liệu quá cũ không là lỗi (lỗi `TooOld`, hoặc status.json `state:"waiting"`); `start` = import + quá cũ không là lỗi; lệnh khác vẫn bị từ chối. `ts_upgrade::forget` + `take_over` của mình (không `cfg(unix)`: takeover Windows là của mình); giữ cả test ppm/415 của mình lẫn test `forget` của rr |
| Kênh dev `--from-local`, `--rollback [version]` | f7802fb91, c1ee4a9ff, 79c1533e7, 75ad223b6 | 085012760, 5f07e8936, d99ca4912, 4a58c4d02 | `ops/dev_build.rs` + web chip lấy. **`--rollback` hợp hai nghĩa**: có version, hoặc có `dev-channel.json`, hoặc binary đang chạy mang dấu dev → rollback kênh dev (rr); không thì quay về bản release-folder trước (`cmd_upgrade_rollback`, mình). Nâng cấp thường thành công: giữ nhánh mình (`undo_pending_upgrade`, báo supervisor); `restart_into_installed` chỉ cho kênh dev. Help/`family_help`/2 file cli-reference ghi nghĩa gộp. ts-sync: thêm dòng N, K vào bảng của mình; c1ee4a9ff phần ts-sync (chữ J) là đợt khác → giữ bản mình |
| Remote Desktop cửa sổ riêng (nhóm M) | 6e5dfbd83 | 655302947 | Web **đã có trên train** (c52f56f61 + thiết kế lại cửa). 8 file xung đột → bản mình; file còn lại trùng khít. Chỉ thêm 5 test; `remote-desktop-window-handoff-hook.test.tsx` đổi prop `legacy` → `renderOrdinary` (prop của mình) |
| Script giả chờ ETXTBSY | c1c569a0d | **skip** → e4866f1c7 | rr thay 50 chỗ gọi ở 31 file (vùng đợt khác) bằng helper riêng. Train có helper `test_fakes::write_fake` (warm-up) → chuyển ý vào đó: ghi tên tạm rồi rename, warm-up thử lại khi `ETXTBSY` tối đa 10 s |
| `PUT /api/console-host/files` | 6fce89e5a, ffa896c82 | 60f32c209, **skip** → f9492a7c0 | Train có sẵn (`console_host_files::save_to_downloads`). Bỏ `system_info::downloads_folder`, `files::system::upload_numbered` của rr (chết với bản mình). Lấy contract cặp `p89-console-host-files.mjs` + run. ffa896c82 chuyển ý: body rỗng → 400 "Missing request body" sau tên và thư mục; thư mục trùng tên → `EISDIR` |
| Control pipe, gói viewer ký sẵn, umask | 8967d9ab3, 891f26c9c | 06cefdba0, de83c4d28 | **Lấy**: `native/ppm-console-host/ui*` (viewer 1.0.3 của v0.27.0, ký minisign), `npm-packages.ts` chép vào gói win32 (`console-host/ui`), kiểm trong dry-run; contract `p89-console-host-service.mjs` (bản mình đọc cùng `PPM_CONSOLE_HOST_TEST_PIPES`); `upload_temp` (0o666 trừ umask) vào `stage_upload` của mình + test (đổi sang `console_host_files::save_to`). **Bỏ**: `ops/console_host_service.rs`, CLI `slice_c/console_host.rs`, `system_info::run_program`, `node_base64` pub, deviations |
| Bộ thử Windows VM + relay | e572c5cb3, 1a5b0c7ef, 10c3cd68d | 188de0e6e, d795eab92, **skip** | Lấy `tests/windows-vm/console-host/*`, contract `p89-console-host-relay.mjs`. Relay `.rs` + route: bản mình. Bỏ test main.rs "relay không mở ngoài Windows" (thứ tự 401/404 của bản mình chưa kiểm). 10c3cd68d chỉ là docs của bản port rr → bỏ |
| Shutdown | 11eba9089, 37e750e97 | e8694d04e, 16e0b2268 | **Lấy** `ShutdownSignals` hợp nhất trong `main.rs` (sửa panic tokio ppm/137, handler kép) và `shutdown_unclean` (listener lỗi → crash, exit 1). **Giữ đủ trình tự mình** trong `assistant/startup.rs::shutdown_inner`: `record_clean_stop` (chỉ khi sạch) → `messages_behind_cards::record_on_shutdown` (**cả hai đường**, `spawn_blocking`, trước khi chat nào đi) → join(`terminals.kill_all`, `schedules::stop`, telegram, `memory_host.stop`, **`references.stop()`**) → `stop_command_scopes_sync` → `stop()`. `main.rs`: giữ `learn::triggers/effects`, bỏ `suggestions::live::start`. Test con: `describe_start` thêm đối số `build` của mình |
| curl không bật cửa sổ console | 8100f8db8, d7aa5007b, 29d5ecd69 | **skip** → f3dcc7afa | Chuyển ý: 9 chỗ curl dùng `hidden_spawn::tokio_command` (helper sẵn có), không thêm `platform::curl_command`. `speech/install.rs` để đợt 2. d7aa5007b/29d5ecd69: supervisor đã spawn mọi thứ qua `hidden_spawn` (51a0fa4d0, có test chặn) → bỏ |
| `ppm_status.remoteDesktop`, QR thêm thiết bị, giải thích passkey | 7fd80b2d1, ee0aa7f28, 53c26a71c, 2a262e230, 60d2af29b | **skip**, a55f6aa0a, 26e11cf7f, **skip**, 5f9d07386 | Train đã có cả (Rust + web, `passkey-failure.ts` trùng khít). Lấy: mock Console Host, test add-device/reclaim/service-transport (close-race gộp vào đây như rr), `console-host-passkey.test.tsx`, plan doc nhóm L. Bỏ: Rust của 7fd80b2d1 và gạch đầu dòng `read-tools.md` (đổi golden hướng dẫn, cần sinh lại); 2a262e230 (cơ chế `build-ts-ref.sh` không có trên train) |
| npm prefix cần launcher, lỗi cài được log + giải thích | bf501e883 | fabbb956d | Phần `upgrade.rs` lấy, hợp với cách nhận npm Windows của mình: `npm_install_for_with(.., windows, exists)`; Unix cần `<prefix>/bin/ppm`, Windows vẫn `ppm.cmd`. **Phần `accounts/oauth.rs` (OAuth refresh thử lại 429/5xx, ppm/125) không lấy → đợt 3** |
| Review address khi không có supervisor (ppm/256, 258) | 18b4c98e2, d0ba8e739, 3fe765537, 42a78f86b | 96219c872, f16c203a4, 9b37ff4cc, 9f0e7a817 | Lấy `network/share_host_serve.rs`, trait chủ share host. Worker spawn qua `hidden_spawn::tokio_command(sup.exe())` (test của mình cấm `Command::new` trần trong supervisor); `tunnel.rs` giữ bộ dọn quick tunnel Windows của mình + thêm `stop_leftover_share_tunnels` (`pgrep` qua `hidden_spawn`). deviations: chỉ dòng ppm/256 |
| Unit systemd tìm `claude` trong `~/.local/bin` (ppm/274) | aa42f85b3, d2ec023a8 | 6dd26b651, 0a75d15f8 | Lấy `build_systemd_path`. `WorkingDirectory` giữ của mình (`<DATA_DIR>`; train chưa từng lấy `-<DATA_DIR>/work` ppm/138 của rr) → contract `p15-autostart.mjs` chỉ thay dòng PATH khi so với TS |
| Sửa cho nhánh này | — | 7ca2816d3, 84ca8009b | Test `hidden_spawn` nhận `pub(crate) mod tests` (`process_lock.rs`); test share-host/tunnel gọi `test_fakes::write_fake` thay `test_fake_script` |

Schema: **không đổi** (đợt này không có DDL).

### Đợt 6 — luật 1 (thẻ)
| Tool | Thẻ | Trạng thái |
|---|---|---|
| — | — | Đợt này không thêm tool MCP nào (`ppm_status` chỉ thêm trường, train đã có) |

### Đợt 6 — luật 2 (Assistant)
| Tính năng / setting | Assistant hiện có? | Việc đợt 7 | Mức bảo vệ đề xuất |
|---|---|---|---|
| Console Host: cách mở màn admin (`remote_desktop.admin_unlock`), xoá passkey | **Có** (train, `settings_refused.rs` → `remote_desktop_admin_unlock_get/set`, `settings_tools.rs` "always-card") | — | Card cả hai chiều (sẵn có) |
| Console Host: thêm thiết bị (mã một lần), tắt khẩn (`POST /off`), khởi động lại máy | Không là setting: thao tác người dùng trong viewer | Không cần setting; nếu muốn Assistant làm thay → tool riêng có Card | Mở rộng truy cập (thêm thiết bị) = Card; tắt = Direct |
| `update_channel` (stable/beta) | **Không** trong `assistant/settings_*.rs` (chỉ CLI `ppm config`, Settings → General) | Thêm entry đọc/đổi | Sang beta = Card (bản chưa ổn định, không người trông); về stable = Direct |
| Kênh dev (`ppm upgrade --from-local`, `--rollback`) | Không (chỉ CLI, không phải setting) | Không thêm: dựng từ checkout cục bộ là việc của người phát triển | — |
| Autostart (`ppm autostart enable/disable`, PATH unit) | Không là setting Assistant đổi được (chỉ có trong `cli_reference`) | Thêm đọc (`status`); bật = Card, tắt = Direct | Bật (chạy không người trông lúc khởi động) = Card; tắt = Direct |
| Review address không supervisor (`PPM_SHARE_HOST=1`) | Biến môi trường, không phải setting | — | — |

### Đợt 6 — cần chạy trong Docker / máy thật trước khi gộp
1. `tests/packaging/ts-upgrade-container.sh` A–G (bắt buộc, đường nâng cấp người dùng thật): 0.27 npm/bun dưới systemd và không service manager, 0.26.52 (`latest`), dữ liệu < 0.26.52 (trang chờ, rồi lên 0.27 và lại 0.28). Kiểm riêng cờ "chỉ `ppm start` import" của mình với `status/stop/restart` khi dữ liệu quá cũ.
2. `tests/packaging/npm-packages-dry-run.sh` (stand-in `ppm-instance-locks.ts`, gói win32 có `console-host/ui` + chữ ký, gói khác không có).
3. `tests/packaging/npm-upgrade-in-app.sh` (peer gộp: metadata theo version + `latest`).
4. Contract cặp mới: `run-p89-console-host-files.sh`, `run-p89-console-host-service.sh`, `run-p89-console-host-relay.sh` (bản Rust của train vs TS: chênh lệch thì sửa bản mình hoặc ghi deviation); `run-p15-supervisor.sh` (`p15-serve-share-host.mjs`), `p15-autostart.mjs`.
5. `cargo test` các test con của shutdown (`shutdown_panic_tests`, Unix): SIGTERM khi DB bị khoá không panic, exit 0.
6. Windows thật (HIEN-PC/VM): `tests/windows-vm/console-host/run.ps1`, `run-relay.ps1` với Console Host cài thật; `ppm start` trên Windows sau khi có khoá start/supervisor (watchdog `\PPM`).

### Rủi ro biên dịch (đợt 6, chưa `cargo check`)
Ưu tiên cao (code tự viết/ghép tay):
- `cli/client.rs`: `build(.., may_import, too_old_ok)`, `waits_on_old_data` (`supervisor::state::read_status`), `downcast_ref::<storage::ts_adopt::TooOld>()` trên lỗi của `refuse_unless_adopted` (kiểu lỗi phải là `Box<dyn Error>`).
- `cli/lifecycle.rs` `cmd_upgrade`: `rollback: Option<Option<String>>`, `dev_build::read_dev_channel_state`, `exe.as_deref().and_then(dev_build::running_dev_build)`; `cmd_upgrade_rollback` + `dev_channel_cmd` + `restart_into_installed` cùng tồn tại; `restart_from_ts` (`platform::signal_usr1`, `cfg(unix)`).
- `assistant/startup.rs`: `shutdown_inner` (`spawn_blocking` cho `record_on_shutdown(&Server)`; `tokio::join!` 5 future); `take_shutdown_file` `pub(crate)` dùng từ `main.rs` (Windows). `stop_on_signals` đã bỏ hẳn.
- `main.rs`: `ShutdownSignals`, `serve_until_shutdown` → `finish_serve_or_signal`, test `shutdown_panic_tests` (`terminals.create_marked`, `PublishEndpointInfo.hello_port`, `describe_start` 6 đối số, `start(..).expect` trên `Option`).
- `ops/upgrade.rs`: `npm_install_for_with(exe, package, platform, windows, exists)`, `npm_launcher`; test gọi với `false`; `describe_install_failure`, `install.method()`.
- `supervisor/watchdog.rs`: `CheckLock` + `instance_locks::hold_start_lock` + `process_lock::lock_held`; `supervisor_alive` thành `mut` gán lại; `WATCHDOG_RUN_LIMIT` 5 phút (đường `stalled_027::finish` có thể lâu hơn?).
- `supervisor/mod.rs`: `swap_back_failed_release` rồi `reclaim_supervisor_lock().await` (3 chỗ trong `self_replace`); `claim_supervisor_lock` trước `count_probation_start`; `too_old` trong `run_supervisor`; `init_on_startup(self.clone(), ..)`.
- `supervisor/share_host.rs`: trait chủ (`exe()`, `spawn_gate()`, `is_stopping()`, `worker_target_port()`), import `tokio::sync::{oneshot, watch}` (không `tokio::process::Command`).
- `supervisor/tunnel.rs`: hai khối `cfg` cạnh nhau (`parent_is_gone`/`is_ppm_quick_tunnel_argv` của mình + `is_share_tunnel`/`stop_leftover_share_tunnels`/`pids_that_may_run` của rr); `cloudflared_path`, `parse_positive_pid` đã import.
- `ops/console_host_files.rs` `save_to_downloads(.., empty)`, `refusal(e.0, &e.1, "EISDIR")`; `files/system.rs` `upload_temp` + test (`crate::ops::console_host_files::save_to`).
- `test_fakes.rs`: `libc::ETXTBSY` (libc chỉ là dep Unix, module `cfg(all(test, unix))` — khớp).
Trung bình (pick sạch nhưng chưa xem chữ ký): `supervisor/{instance_locks,process_lock,too_old}.rs`, `ops/dev_build.rs` (dùng `swap_binary_and_web`, `remove_path_any_checked`, `command_forced`, `shown_forced`: có), `network/share_host_serve.rs`, `network/supervisor_state::read_status`, `design_share/address.rs`, `live_home_guard::supervisor_runs`, `import/adopt::system_home` pub, `chat_session_processes::is_ours` pub, `supervisor/autostart.rs` `build_systemd_path`.
Bỏ dấu hiệu: import `Command` không dùng đã xoá ở 5 file curl; `loopback.rs` còn `use tokio::{ io::{..}, };` (hợp lệ).

### Câu hỏi còn mở (đợt 6)
1. Gạch đầu dòng "Asked for the Remote Desktop link" trong `assistant/instructions/read-tools.md` (rr 7fd80b2d1): lấy thì phải sinh lại golden hướng dẫn (`tests/contracts/instructions-golden`). Có lấy không?
2. Release folder Windows (installer của mình): `console-host/ui` có trong thư mục stage nhưng nâng cấp tại chỗ (`ops/release_upgrade::parts()`) chỉ thay 4 phần → viewer trong release folder đứng ở bản cài đầu. Thêm `console-host` vào `parts()` hay để `update.ps1 -Ui` lo?
3. `speech/install.rs` còn curl trần (đợt 2 nên đổi sang `hidden_spawn::tokio_command`).
4. OAuth refresh retry 429/5xx (bf501e883 phần `accounts/oauth.rs`) → đợt 3 nhận.
5. `WATCHDOG_RUN_LIMIT` 5 phút giết lượt watchdog đang giữ khoá start: đường `stalled_027::finish` + khởi động có thể dài hơn không?
6. Nhiều commit giữ nguyên tiêu đề rr dù chỉ lấy một phần (06cefdba0, d795eab92, 60f32c209, a55f6aa0a): bảng trên là nguồn đúng.

### Đợt 6 — kiểm trên HIEN-PC (25/12 04:12)
- `tsc --noEmit -p tsconfig.json`: **0 lỗi** (chạy khi không có tsc nào khác).
- Test web của đợt (9 file: remote-desktop scale/handoff/handoff-hook, controls-off-picture, console-host add-device/reclaim, service-transport, console-host-passkey, dev-build-note): **103 pass, 0 fail**.
- Rust: chưa biên dịch. Không có tool MCP mới → không cần `ppm-tool-card-coverage`.

File ngoài vùng đợt 6 mà đợt này chạm (để gộp hợp với các đợt khác): `main.rs` (ShutdownSignals), `assistant/startup.rs` (shutdown), `live_home_guard.rs` (`supervisor_runs`, `same` pub — đợt 4), `chat_session_processes.rs` (`is_ours` pub), `import/adopt.rs` (`system_home` pub), `network/{share_host,share_host_serve,supervisor_state,tunnel,tunnel_registry,named_tunnel,mod}.rs`, `design_share/address.rs`, `web_browser/settings.rs`, `files/system.rs` (`upload_temp`), `hidden_spawn.rs`, `test_fakes.rs`, curl ở `basic/theme_import.rs`, `jira/client.rs`, `loopback.rs`, `lsp/install.rs`, `memory/embedder.rs`, `network/tunnel_spawn.rs`, `notifications/http.rs`, `proxy/upstream.rs`, `remote_desktop/relay.rs`; `scripts/ppm-rs.service`, `src/shared/dev-build.ts`, `src/web/lib/api-share-host.ts`, `review-links-pane.tsx`, 2 file cli-reference.
| 25/12 04:15 | Gộp đợt 6 (`merge/ppm396-w6`, tip d7c9e400a) | merge --no-ff `9e800ad93`; xung đột chỉ `docs/deviations.md` và merge log (giải kiểu hợp); `main.rs` hai đợt khác khối |
| 25/12 04:22 | Danh sách commit rr còn lại (345, gán đợt 4/5/7) | `C:\Users\PC\ppm\plans\reports\261225-ppm396-remaining-rr-commits.md` |
| 25/12 04:24 | Mở đợt 4 (chat 453379c1, gốc 9e800ad93) | đang chạy |

Việc chuyển từ đợt 6: dòng "Asked for the Remote Desktop link" trong `assistant/instructions/read-tools.md` → đợt 4 quyết; `console-host/ui` trong `release_upgrade::parts()` → hỏi QL; `WATCHDOG_RUN_LIMIT` 5 phút khi giữ khoá start → kiểm trong lượt container đợt 7; curl trần ở `speech/install.rs` và OAuth retry (phần `accounts/oauth.rs` của bf501e883) → đợt 7; luật 2: Assistant đổi `update_channel` (beta = Card) và autostart (bật = Card) → đợt 7.

### Việc đợt 7 do QL giao (25/12 04:16)
- `console-host/ui` vào `release_upgrade::parts()` (nâng cấp trong app không chạy `update.ps1`): giữ kiểm chữ ký gói viewer như lúc cài; thay nguyên khối, lỗi giữa chừng giữ bản cũ; test trong `parts()` và trong bộ thử Windows VM.
- Luật 2: Assistant đổi `update_channel` (sang beta = Card, về stable = Direct) và autostart (bật = Card, tắt = Direct).
- Không mở thêm chat (RAM HIEN-PC 89%) tới khi một trong 1b / 4 / ppm/468 xong.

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

| 25/12 04:46 | Mac: job `ppm396-6c4c235bb-check1` (cargo check, đợt 0+1+2+3+6) | đang chạy; trước đó chỉ xem: không cargo/rustc nào khác, ổ 38 GiB, hai lane rảnh |
| 25/12 04:50 | Gộp đợt 1b (`merge/ppm396-w1b`, tip a75aa0c17) | merge --no-ff `e49ce4282`; 3 file xung đột đều là phần thêm độc lập (deviations, merge log, `tests/contracts/basic-lib.mjs`), giữ cả hai |

**Đính chính (25/12 04:50):** mục "Kiểm trên HIEN-PC sau đợt 1" ghi `ppm-tool-card-coverage` xanh là **sai**: file `tests/unit/web/ppm-tool-card-coverage.test.ts` không có trên nhánh Rust, `bun test` bỏ qua đường dẫn không tồn tại (19 file chạy, không phải 20). Đợt 1b đã viết bản cho nhánh này (đọc `chat/allowed_tools.rs`, 5 server): 306 pass. Mục luật 1 của đợt 1 giờ mới có bằng chứng thật.
| 25/12 04:52 | Mở đợt 7a (chat 50207fb8, Opus 5.5, gốc 2202561cf) | đang chạy. Opus vì chạm đường nâng cấp có kiểm chữ ký (console-host/ui vào `release_upgrade::parts()`) và nhiều chỗ chọn bên. Không đụng `assistant/**` (đợt 4 đang sửa): hàng setting Assistant của luật 2 để **đợt 7b** (trưởng nhóm, sau khi đợt 4 gộp) |

QL 25/12 04:49: ảnh 390px đợt 1b đúng. Đợt 7: thẻ ppm-specs + đưa tools/list của ppm-specs vào test phủ thẻ nhánh Rust; "Tool calls in chat" lên ui-prefs, Assistant Direct.
| 25/12 04:58 | Mac `ppm396-6c4c235bb-check1` (cargo check @6c4c235bb) | **FAILED** sau 91 s, 1 lỗi E0425: `live_home_guard.rs:87` gọi `recorded_pid_is_live` (hàm của Thăng, commit ppm/256 đợt 6 kéo theo). Sửa `3a81d5ba3`: dùng `watchdog::is_live_recorded_pid` như dòng 134. Đã báo đợt 4 (sở hữu `live_home_guard`): bản Linux của Thăng (kiểm pid dùng lại sau reboot) đáng cân nhắc |
| 25/12 05:01 | Mac `ppm396-3a81d5ba3-check2` (cargo check @3a81d5ba3, thêm đợt 1b) | đang chạy, lane a |
| 25/12 05:10 | Mac `ppm396-3a81d5ba3-check2` (cargo check @3a81d5ba3: đợt 0,1,1b,2,3,6) | **XANH** (101 s, exit 0). Chưa biên dịch code test |
| 25/12 05:11 | Mac `ppm396-3a81d5ba3-test1` (cargo test, filter `storage::`, `keep_running_choices`, `keep_language_and_business_only`, `once::`) | đang chạy, lane a |


## Đợt 7a — commit rr còn lại (ngoài chat/Assistant) + việc chung (nhánh `merge/ppm396-w7a`, gốc `2202561cf`, chưa biên dịch Rust)

### Việc 2 — QL giao (xong trước)

| Việc | Commit ở đây | Chọn / cách làm |
|---|---|---|
| a. `console-host/ui` vào nâng cấp trong app | `a4e2828ee` | `release_upgrade::parts()` thành 5 phần: thêm `console-host` (**tuỳ chọn**, mọi OS để test chạy được trên Mac; gói không phải win32 không có nên bỏ qua). Lúc stage (`stage()`), viewer kiểm **như Console Host kiểm khi `update.ps1 -Ui`**: chữ ký minisign trên `manifest.json` bằng khoá phát hành của Console Host (chép `native/ppm-console-host/protocol/release-keys.txt` của dịch vụ vào `ops/release_upgrade/console-host-release-keys.txt`), đọc trước mọi thứ; rồi tên gói `ppm-console-ui`, kích thước + SHA-256 từng file, không file lạ, giới hạn 64 file/8 MB/32 MB như dịch vụ. Viewer hỏng → **bỏ khỏi stage, thư mục giữ viewer cũ**, phần còn lại vẫn nâng cấp (log WARN). Đổi khối: viewer nằm trong `exchange` all-or-none (lỗi giữa chừng trả mọi phần, kể cả viewer). Bản không có viewer (bản cũ, nền khác, quay về bản trước chưa có) → giữ viewer đang có. Thêm dep `minisign-verify = "0.3"` (Console Host dùng đúng crate này). Test: `release_upgrade/tests.rs` (5 test mới: phần tuỳ chọn, đổi cùng các phần, bản không viewer giữ cái cũ, lỗi ở viewer trả lại hết, thư mục chưa có viewer nhận viewer), `viewer_package/tests.rs` (gói thật trong repo qua kiểm; sửa manifest → sai chữ ký; sửa file / thêm file / mất chữ ký → từ chối; stage giữ gói tốt, bỏ gói hỏng). Đã kiểm chữ ký gói thật bằng Node (Ed25519 + BLAKE2b, khoá `0EE97E853C42DBBA`): **khớp**. Kịch bản VM `tests/windows-vm/release-upgrade/viewer-swap.ps1` (chưa chạy): A giữ một file viewer mở không share → swap trả lại cả thư mục, không nợ move; B swap thường → viewer bản kia vào, viewer cũ theo bản trước; C quay về bản không viewer → giữ viewer đang có. Dùng `ppm upgrade --rollback` (cùng `exchange`, không cần registry) |
| b. Thẻ cho tool `ppm-specs` | `e7005574a` | Reader mới `src/web/lib/ppm-tool-summaries-specs.ts` đọc chữ thật của `specs/mcp.rs` (và `formatSpecStatus`): `spec_status` (tên spec · phase, badge "n/m tasks done"), `spec_create` (tiêu đề · thư mục), `spec_submit` (Submitted/Approved <phase>), `spec_open_design` (designs/<slug>), `task_start` (task · bước kế), `task_done`, `task_red`/`task_green` (số fail/pass, suite), `suite_check`, `spec_run_sessions`; lỗi = dòng đầu. `SERVERS` thêm `ppm-specs`/`ppm_specs` (server `specs`), icon `spec`, dispatch chỉ khi server là `specs` (tên `task_*` không đụng tool server khác). Test phủ thẻ nhánh Rust thêm `specs` (đọc `CLAUDE_SPEC_TOOLS` trong `chat/allowed_tools.rs`, kiểm đủ 10). Không có nút mở (spec không phải task/chat) |
| c. "Tool calls in chat" lên ui-prefs | `b00cf87ee` | `api.rs valid_ui_pref`: `shellCommandStyle` ∈ `card`\|`terminal` + 2 test (kiểm giá trị, lưu/đọc lại/từ chối giá trị lạ). Web: `setShellCommandStyle` ghi qua `persistUiPref`; `applyServerUiPrefs` nhận giá trị server; **chuyển**: server chưa có mà máy đã chọn (localStorage cũ) → đẩy lên một lần (`toolCallLookFromServer`). Hai máy cùng có giá trị cũ khác nhau: máy nạp trước thắng, máy sau nhận giá trị server |
| d. Luật 2 (chỉ ghi bảng) | — | Xem bảng luật 2 dưới. `overnight_propose` **không** thêm vào `chat/tool-names.json`: cổng của nó là `is_manager && !is_assistant` (`specs/mcp.rs` `SessionToolGate`, như `manager_spec_*`), không đọc `ai.ppm_tools.*`; thêm tên vào đó chỉ sinh một công tắc không ai đọc. Bật/tắt đêm là setting Overnight `enabled` theo dự án |
| e1. curl trần ở `speech/install.rs` | `491e71413` | curl, bộ giải nén (tar/powershell) và `whisper-cli --help` đều qua `hidden_spawn::tokio_command`; bỏ `use tokio::process::Command` |
| e2. OAuth refresh thử lại 429/5xx | `d6274cc34` (cherry-pick rr `db7537c79`, phải có trước), `a5739bf4b` (port phần `accounts/oauth.rs` của rr `bf501e883`) | `db7537c79` xung đột: vòng quét usage giữ `record_skip` + cooldown theo id của mình, thêm dòng log khi gia hạn hỏng; `grant()` giữ `TEST_GRANT_URL` theo task (test usage-recovery của mình) và lùi về `TEST_TOKEN_URL` của rr. `bf501e883`: `post_refresh_grant` 3 lần, chờ 2 s rồi 6 s; từ chối (400) hỏi 1 lần. ts-sync: 2 dòng ppm/125 (thay dòng "không retry" của rr `46b130e5b`) |
| e3. Cap Antigravity khi đổi tài khoản tay | `979a56a1b` | **Không phải đụng `chat/`**: `basic/chat_misc.rs` thêm `provider_of` (đọc `basic::sessions::row_provider` theo hàng chat, hàng chỉ-Assistant theo `assistant_sessions`), thay `known(..).codex`. Chat Antigravity giờ tra/kiểm cap nhóm/bind trong tài khoản Antigravity (trước đó còn không đổi được). Test `an_antigravity_chat_is_switched_onto_an_antigravity_account` |
| e4. Ref TS của `run-p1.sh` | — (không sửa) | `a6dbd9485` (p5-accounts, p10-account-switch), `2541da621` (basic-chat, basic-settings-access) **không có** ở repo `C:\Users\PC\ppm`, `origin` (hienlh/ppm) hay `fork` (thangho98/ppm, không nhánh `p232`/`p235` nào); cả pin mặc định `b22b8718a`, `76b70b9d1` cũng không có ở repo local → mọi ref contract đọc từ `~/Projects/ppm` của máy chạy. TS main (`457f8685c`) chỉ có Daily guard Codex, không có Daily guard Claude/Antigravity hay model Opus 5.6/`cli-models` → **không có ref thay thế** chứa đủ hai tính năng. Đề xuất: (1) kiểm trên Mac `git -C ~/Projects/ppm cat-file -t a6dbd9485 2541da621 b22b8718a`; (2) thiếu thì nhờ Thăng đẩy `fix/p232-ts-daily-guard`, `feat/p235-ts-models` lên fork; (3) nếu không có, bốn suite đó tạm ghi deviation "Rust-only: daily guard Claude/Antigravity, model từ CLI" và chạy với pin `76b70b9d1`/`b22b8718`, chấp nhận đỏ ở các trường đó |

### Đợt 7a — luật 1 (thẻ)
| Tool | Thẻ | Trạng thái |
|---|---|---|
| 10 tool `ppm-specs` (có từ trước, chưa thẻ) | `ppm-tool-summaries-specs.ts` | Có; `ppm-tool-card-coverage` (nhánh Rust) giờ tính `ppm-specs`: **351 pass** cùng test reader |

### Đợt 7a — luật 2 (Assistant) — mức QL đã chốt; **không sửa `assistant/**`** (đợt 4 đang sửa) → đợt 4 xong thì làm
| Tính năng / setting | Assistant hiện có? | Việc sau đợt 4 | Mức bảo vệ |
|---|---|---|---|
| `railPlacements`, `railClassic` (ui-prefs, server kiểm) | Không trong `UI_PREF_WRITES` | Thêm vào `assistant/settings_misc.rs` | Direct |
| `shellCommandStyle` "Tool calls in chat" (giờ là ui-prefs, server kiểm `card`\|`terminal`) | Không | Thêm hàng Direct cạnh `railClassic` | Direct (chỉ đổi giao diện) |
| `update_channel` (`stable`/`beta`) | Không (chỉ CLI, Settings → General) | Thêm entry đọc/đổi | Sang `beta` = **Card**; về `stable` = Direct |
| Autostart (`ppm autostart enable/disable`) | Chỉ trong `cli_reference` | Thêm đọc (status) + đổi | Bật = **Card**; tắt = Direct |
| Học từ lượt chạy `learn.*` (`reflector`, `scorecard`, `daily_usd`, `model`, `effects`, `daily_card`, `auto_save`, `archive_offers`, `auto_archive`) | Không | Thêm entry `learn.*` | Tốn tiền / ghi không người trông (`reflector`, `auto_save`, `auto_archive`, tăng `daily_usd`) = **Card**; tắt/giảm = Direct |
| Qua đêm theo dự án (`enabled`, `autonomy`, giờ, `max_items`, `max_children`, `providers`, danh sách nguy hiểm) | Không | Entry đọc được; mọi thay đổi cho đêm làm **nhiều hơn** qua thẻ như `overnight/raise.rs` | Nâng = **Card** (bắt buộc), hạ = Direct |
| `overnight_propose` | Không cần công tắc (cổng = chat quản lý) | — | — |
| Cài / gỡ model giọng (`settings_install` component `tts:<model>`, kèm đồng ý giấy phép) | Không (chỉ `whisper`) | Thêm component | Cài = **Card** (0,3–2 GB, giấy phép); gỡ = Direct |

### Kiểm TS (HIEN-PC, 25/12 05:20–06:30 giờ VN, commit trống 16–17 GB, không tsc khác)
- `bun install --frozen-lockfile` (worktree, qua `ak host gate`, C: 19–20 GB).
- `tests/unit/web/ppm-tool-summaries-specs.test.ts` + `ppm-tool-card-coverage.test.ts`: **351 pass, 0 fail**.
- `tests/web/tool-call-look-ui-pref.test.ts` + `rail-badges.test.tsx`: **12 pass, 0 fail**.
- `tsc --noEmit -p tsconfig.json` (heap 4096): **0 lỗi**.

### Rủi ro biên dịch (việc 2; ưu tiên chỗ dễ lỗi)
1. `Cargo.toml` thêm `minisign-verify = "0.3"` → `Cargo.lock` phải sinh lại (cùng lượt với dep đợt 2). API dùng: `PublicKey::from_base64`, `Signature::decode`, `pk.verify(&[u8], &sig, false)`.
2. `ops/release_upgrade.rs`: `parts()` trả `[&str; 5]` (mọi chỗ gọi: `for part in parts()`, `parts()[0]`, `parts().into_iter().filter(..)`); `mod viewer_package;`; `log_warn!` (macro không `crate::`) trong closure `spawn_blocking`. `tests.rs`: `let [exe, walk, app, web, _viewer] = parts();`, gọi `previous`, `optional`, `viewer_package::PART` qua `use super::*`.
3. `ops/release_upgrade/viewer_package.rs`: `include_str!("console-host-release-keys.txt")` (cùng thư mục); test đọc `env!("CARGO_MANIFEST_DIR")/../native/ppm-console-host/ui` — **checkout Windows có `core.autocrlf` sẽ làm hỏng chữ ký** (file hiện là LF ở index).
4. `accounts/oauth.rs`: `token_url()` (cfg test/không test), `post_refresh_grant` (`log_warn!` dùng `retry_in.unwrap()`), test dùng `Mutex`, `Arc`, `store::update`, `s._db_anchor`; `accounts.rs` vòng quét: `log_info!` + `record_skip`.
5. `basic/chat_misc.rs`: `provider_of` (`.optional()`, `row_provider`), test chèn `antigravity_sessions(id,acp_id)`, `antigravity_accounts(id,label,home,status)`.
6. `api.rs`: test `the_tool_call_look_is_stored_and_a_bad_one_refused` gọi `prefs(State(..), Bytes)` trực tiếp, `is_err()`.
7. `speech/install.rs`: `hidden_spawn::tokio_command(program)` với `program: &str`, `(path)` với `&Path`.
Test Rust nên chạy: `ops::release_upgrade`, `accounts::oauth::refresh_failure_tests`, `accounts::usage_recovery_tests`, `basic::chat_misc::tests`, `api::tests::tool_call_look`, `api::tests::the_tool_call_look`, `speech::install`.

| 25/12 05:17 | Gộp nửa 1 của đợt 7a (`merge/ppm396-w7a` @6fd87c19f) | merge --no-ff; chỉ merge log xung đột (giải kiểu hợp). Đợt 7a làm tiếp nửa 2 trên cùng nhánh, sẽ gộp lần nữa |

Ref TS của `run-p1.sh`: `a6dbd9485`, `2541da621`, `b22b8718a`, `76b70b9d1` không có ở repo local HIEN-PC, origin, fork Thăng, và cả `~/Projects/ppm` trên Mac (kiểm 25/12 05:17). → Hỏi QL: nhờ Thăng đẩy hai nhánh TS đó, hay ghi 4 suite (p5-accounts, p10-account-switch, basic-chat, basic-settings-access) là deviation Rust-only.

QL quyết 25/12 05:16 (giao đợt 7a nửa 2):
1. Viewer hỏng chữ ký khi nâng cấp: bỏ viewer, nâng cấp phần còn lại, giữ viewer cũ. Bắt buộc: log WARN có tên file hỏng; thông báo sau nâng cấp "Console viewer not updated: signature check failed; it keeps the previous version"; lần nâng cấp sau thử lại; test cho cả ba.
2. `run-p1.sh`: 4 suite p5-accounts, p10-account-switch, basic-chat, basic-settings-access ghi deviation Rust-only (ref TS không có ở đâu; TS main không có Daily guard Claude/Antigravity hay model từ CLI). Không nhắn Thăng.


## Đợt 4 — Assistant, gợi ý, next-step, việc giao đi, khoá dự án Windows (nhánh `merge/ppm396-w4`, gốc `9e800ad93`, chưa biên dịch Rust)

83 dòng đợt 4 trong `261225-ppm396-remaining-rr-commits.md`. Ở đây: `d75bd2cba..41d65f75b` (61 commit: 52 cherry-pick `-x`, 9 commit viết cho nhánh này). Commit có giải xung đột mang dòng `Merge (ppm/396): …` ghi chỗ chọn bên. Cách giải chung: bên mình thắng mọi thứ không thuộc tính năng; commit rr là bản chuyển song song của cùng batch TS mà bên mình đã có thì **bỏ** (ghi lý do), chỉ lấy test/ca còn thiếu.

### Bảng chọn bên

| Tính năng | Commit rr | Ở đây | Chọn / bỏ / lý do |
|---|---|---|---|
| Telegram: Ogg/FLAC/WAV đi dạng document | daed0d8d1 | d75bd2cba | Sạch; bên mình đang ở bản WIP 1b C, rr sửa tiếp |
| `me` trong tasks, report_args, card_task_closure, open_for_user | 2ee4d87cd, ce11fbb0e, bf9cb406f, 13adf12e3 | **bỏ cả 4** | Bên mình đã chuyển cùng TS (member_name; `card_ref_list`/`normalize_report_args` trong `report_tools.rs`; `card_task_closure.rs`; `open_for_user` + `user_devices::TABS`). Test rr của open_for_user (16+5) thử nội bộ rr (device tracker, broker) → không lấy; bên mình 9+8 test. bf9cb406f còn đưa lại `stop_on_signals` (đợt 6 đã bỏ) |
| Việc giao đi (QL #6) | 456d1052e (V0), cd406d0fa (V1), 754fbf12a, 53c69e9f5 | **332970686** (tay) | Giữ `tasks/child_alerts`, **không** thêm `tasks/child_check`. So từng ca test V1: chỉ thiếu "listener trễ (Lagged) thì bỏ wake chưa báo của chat không chạy, giữ của chat đang chạy" → đưa vào `wake_debts::lagged`, `ChatAlerts::lagged`, `Runner::on_lagged`, `AlertDeps::running` (mặc định = `busy`, LiveEnv đọc `l.running`), 2 test trong `child_alerts/tests.rs`. Hai ca rr còn lại ("went idle", stall sau failure) là của **V0** (bộ phân loại "chat con đứng/xong không kết quả", dữ liệu benchmark memory-wait) mà bên mình **cố ý không chạy** (`findings.rs`: "not raised by this server") → không đưa; xem câu hỏi mở. 53c69e9f5 (`HeaderIndex` chỉ phục vụ child_check) → bỏ |
| Provider thật của chat (ppm/70) | 6f63323f2, e61843ea0, **802adbb86** (đợt 5), f8f0202f5, **3d47def4b** (đợt 7), 4b8eee4e9, ba347c0b1, b49c107da; **106096f27 bỏ** | 41d870abd..b32b479e1 + 047c8fe36 | **Đổi đợt**: 802adbb86, 3d47def4b kéo vào đợt 4 vì cả chuỗi đổi chữ ký `open_assistant(.., provider)` — tách đợt thì vỡ biên dịch giữa hai đợt. collab create/status, org members/view giữ bên mình (picks, waitingCard, lastError, promotable_chat, ranked children), chỉ đổi chỗ đoán provider sang `row_provider`/`recorded_provider`. `chat_misc::account` giữ bên mình + `Known.provider` → chặn cap Antigravity ở route đổi tài khoản tay **nay chạy** (câu hỏi 3 đợt 3). `sessions.rs` giữ `identity_ids`. `schedules` re-export `insert_provider_session`. 106096f27 (baseline provider-lint 113→4): **không lấy**, baseline phải sinh lại trên Mac |
| OK chỉ khi thẻ có chat quản lý (ppm/121, 148) | e47efb9bc, 8720582dd, 2fd1b9b06 | de9b7a8c8, 4b7014da0, e01d2cad8 | `card_ok_shown`; `CardView.no_manager` (builder chỉ bên mình có → `false`); web: dòng "No manager chat…" bọc phần trả lời của decision set **bên mình** (multi-select, pinned, Overnight, confirm, follow-up), Open chat ẩn thay vì disable; `decision-set-no-manager.test.tsx` lấy lại. Child_check runner test bỏ |
| Gợi ý tin nhắn (QL #7) | 1d1dbcd36, 9d9f4583e, 79193c029, c5d81c401 (ppm/153), 1a3a0855d | 9b93b68fb, 17b6ca768 | Gốc bên mình. `rules_tests.rs`: mọi ca đã có bản sinh đôi trong test từng module bên mình, trừ `person_text` → thêm vào `context_buffer` (9b93b68fb). ppm/153: `feedbackToSend` + `hiddenId`, giữ gợi ý riêng của Claude Code (`prompt_suggestion`); server log 2 lý do skip ở mức info. 79193c029 bỏ (timer bên mình theo token, đã theo rename). Test web composer/suggestion của rr thêm (bên mình chưa có) |
| Thẻ: vòng trả lời J, card_move | d2a48de4d, 55c12fdaf, ba3a8bfef, fa36a97ad | **bỏ**; test web follow-up thread lấy (41d65f75b) | Bên mình đã có (`rounds_of`, `card-followup-thread.tsx`, `card_move.rs`, SQLite blocking) |
| Duyệt lô D | 306b018d6, 49f056b26, d60039fe1, 811add40c, 0ec84ff68 | b49a4bce0, 7596c79a9, 6ad7a3e62, 4160a58ab, fde1051cd | Lượt không người trông từ chối mọi thẻ (TS 0136cd5d1, bên mình **chưa có**): lấy. Bước Smart giữ bên mình. `live_mode_tests.rs` bên mình không có → mất test cửa Antigravity. d60039fe1: lấy ca "trả lời chữ để thẻ deferred chờ"; ca thiết bị trả lời bỏ (cần device tracker rr) |
| Codex models trong Settings (ppm/123) | 020043d9b | **bỏ** | Bên mình đã có `codex_models` |
| Ghi thẻ một chỗ | 53943cd9a | a6d4b0d00 | Event cards qua `card_store::insert`; giữ 11 kind (lesson) và `read` bên mình |
| Mirror Telegram không mở lượt rỗng | 7ea03d1d8 | **bỏ** | Bên mình đã có |
| Trace follow-up, clientId Settings | 0fddcbf51, 0d7afbaf8 | acc3b7924, 8fca83197 | Sạch |
| `ppm_status.remoteDesktop` (câu hỏi đợt 6) | 7fd80b2d1 | **f0b5d993b** | Code bên mình đã có (`remote_desktop_links.rs`). **Quyết: lấy** dòng "Asked for the Remote Desktop link" vào `read-tools.md` (TS có, Assistant cần biết trả lời từ `ppm_status`). Golden: biến thể tool ghi từ Rust → `RECORD_INSTRUCTION_GOLDEN=1 cargo test every_instruction_block` trên Mac |
| Side panel + mở file thẻ trong tab | 5a1357403 | **bỏ** | Side panel trái quyết định một lối vào (3b4e8c003). "Read mở file thẻ trong tab editor" bên mình **đã có, mới hơn** (`card_files/open.rs`, `open-card-file.ts`, 6fa0969ca, c008786ab; test `card-file-open`, `card-file-media-view`) |
| Stream Assistant không nhảy (ppm/161) | 6770ff15b, 865440d0d | 4f8b1088b, 33f506618 | Sạch (chạm `message-list.tsx`, 1b cũng chạm) |
| **Hộp next-step** (ppm/155, 191, 280, 315) | 9e6379acf, 80b86e967, d43dcc9ec, 8aa2cc5b7, 96c5d3e0d, cb4227070, ce884da84, fe669e850 | 69fc0f4e8..4c51901a6 + **204d0ba6d, 008ca4ad6, 37d73872b** | Nối dây: danh sách tool = bên mình + `next_step` (sau `find_references`); `main.rs` khởi động `next_step::live`, **không** `suggestions::live`; route `/api/settings/next-step` thêm vào settings_config, route gợi ý vẫn ở `suggestions::runtime`; intro hộp + fallback đặt trước `open-for-user`. **204d0ba6d**: service/live/mod/prompt/tests viết lại trên runtime gợi ý bên mình (`suggestions::Port` qua `runtime::live_port`, `ContextBuffer`, `Budget` file riêng `next-step/budget.json`, `Targets`, gate) — lỗi one-shot bên mình không có usage nên không tính tiền lần lỗi. **008ca4ad6**: nút Telegram trên `suggestion_button.rs` bên mình (`wanted` + `sync`, hộp thắng gợi ý, bấm = `Action::NextStep` gửi nhãn, kiểm cũ bằng `NextStepPress`), 1 test. **37d73872b**: setting Assistant |
| Session status chat đã đóng (ppm/167) | ecfc4ce15, 9f8878fc2, **c7ae2d7f9** (đợt 5), dc345e82e | 739c56247..2517e4762 | **Đổi đợt**: c7ae2d7f9 (danh sách chat lấy turn end từ trace) là điều kiện của dc345e82e → kéo vào. `session_trace.rs` giữ `last_error_for_traces`/`iso_ms` (ppm/232) + thêm `last_answer_for_traces`, `turn_ends_of` |
| MCP sign-in là thông báo (ppm/259) | 4fd1a18a5 | **bỏ** | Bên mình đã có `mcp_sign_in_notice.rs` + web |
| Ngôn ngữ trả lời (ppm/260) | e1045a94f, 7c5c413f9 | **bỏ** | Bên mình **đã có đủ** (học từ lời người dùng, `user-reply-language.json`, nhắc ở lượt không người trông: `shared_context/mod.rs` ~597-603, 906). Test rr (origin `&str`) không hợp chữ ký bên mình |
| Thẻ 2 chat cùng request id (ppm/173) | 4a6822a88 | b79532b72 | Sạch |
| Account and usage (ppm/180, 184) | bb3bce676, 399dd46f7, e36ad9c88, 58a947d38, ef78f1605 | ba678d4d6..861068f8c | `binding_usable` vào ở đây (đợt 3 để lại); `session_login` giữ luật cache hết hạn bên mình |
| Rules hash, spec grant (ppm/269) | 33aaff6c5, ec9df2ae7, 70a64322a | **33aaff6c5 bỏ** (gốc từ bên mình 0a0f1d348), 495e38547, 1f495cf3d | ppm/269 có sẵn setting Assistant; chỉ thêm dòng deviations ppm/269 |
| Model gợi ý dạng Select (ppm/193) | 65388f72b, a2dd0db82 | b886bfcfc, 81655f082 | Sạch |
| Tên dự án theo thư mục (ppm/282) | 9c8edb18c | cc9937854 | Sạch. **2324a31a4** (tin cross-session, chat) → **đợt 5** |
| **Khoá dự án Windows** (ppm/284, 294) | c8b1bd0c3, 97153e453, 7c41ce2ca, **011f4a6b8 bỏ**, c71348236, e39c3104f, 3a55dfef2 | 202f0933c..d2e004622 | Bản Thăng (`project_key.rs`, chạy mỗi lần khởi động, có snapshot). **Giữ `approval_rules`, `approval_rules_removed`, `approval_pattern_tallies` viết thường**: `remembered_approvals::project_key` vẫn hạ chữ trên Windows; `rekey` không chuyển các bảng này (`project_key::LOWER_CASED_KEY_TABLES`; bỏ `rows::APPROVAL_ROWS`, `move_approvals`); test `remembered_approvals_and_their_tallies_keep_the_lower_cased_key` + sửa 4 test rr theo luật này (không còn dấu khoá cũ ngoài 3 bảng; không snapshot thì chuyển 1 khoá; bước hỏng cuối là JSON settings). `normalize_project_keys` bên mình: cờ `once` **giữ tên**, `applies=false`, code + test bỏ; import TS gọi `project_key::rekey`; test danh sách tool Tasks re-key qua nó. 011f4a6b8 bỏ (resolve bên mình đã giữ ổ đĩa); c71348236: `fold_dots` + giữ cả `resolve_tests` bên mình |
| Send all / phím (ppm/213) | 004cf9200, 8b37f34ef | — | **Đợt 1b đã lấy** (d7923b747, fa8654070) |
| Hàng đợi lệnh nặng (ppm/157, QL #2) | 591fe9055, 34120f517, 9521aaaad, a8bd6b479, f03507c83 | — | **→ đợt 5** (heavy_gate) |
| live_home_guard (báo trưởng nhóm 05:01) | — | 625a743f9 | Sửa y hệt 3a81d5ba3 trên nhánh gộp (`watchdog::is_live_recorded_pid`) để gộp sạch. `recorded_pid_is_live` của Thăng (Linux, pid dùng lại sau reboot) **không lấy** ở đây: đề xuất đợt 7 nếu muốn |
| pair_limit, member_name, claude_fable, phần không-tính-năng của storage.rs | — | — | Bên mình. `with_resolved_parent`, `check_test_home` trong `resolve_data_home`, test đường thật macOS (`a_linked_folder_is_resolved…`) **đã có sẵn** trên nhánh này, trùng từng dòng |

### Cột cập nhật cho `261225-ppm396-remaining-rr-commits.md` (dòng đợt 4)
- **Lấy**: daed0d8d1, 6f63323f2, e61843ea0, f8f0202f5, 4b8eee4e9, ba347c0b1, b49c107da, e47efb9bc, 8720582dd, 306b018d6, 49f056b26, d60039fe1 (một phần), 811add40c (một phần), 0ec84ff68, 53943cd9a, 0fddcbf51, 0d7afbaf8, 2fd1b9b06, c5d81c401, 6770ff15b, 865440d0d, 9e6379acf, 80b86e967, d43dcc9ec, ecfc4ce15, 9f8878fc2, dc345e82e, 4a6822a88, bb3bce676, 399dd46f7, e36ad9c88, 58a947d38, ef78f1605, 8aa2cc5b7, 96c5d3e0d, 65388f72b, a2dd0db82, ec9df2ae7, 70a64322a, cb4227070, ce884da84, 9c8edb18c, c8b1bd0c3, 97153e453, 7c41ce2ca, c71348236, e39c3104f, 3a55dfef2, fe669e850.
- **Lấy từ đợt khác (đổi đợt)**: 802adbb86 (5→4), 3d47def4b (7→4), c7ae2d7f9 (5→4).
- **Chuyển tay một phần**: 754fbf12a → 332970686; 7fd80b2d1 (dòng read-tools) → f0b5d993b; test web của 1d1dbcd36/d2a48de4d/df7cd7b22.
- **Bỏ (bên mình đã có / không hợp)**: 2ee4d87cd, ce11fbb0e, bf9cb406f, 13adf12e3, 456d1052e, cd406d0fa, 53c69e9f5, 1d1dbcd36, 9d9f4583e, d2a48de4d, 55c12fdaf, ba3a8bfef, fa36a97ad, 5a1357403, 020043d9b, df7cd7b22, 7ea03d1d8, 79193c029, 1a3a0855d, 4fd1a18a5, e1045a94f, 7c5c413f9, 33aaff6c5, 011f4a6b8, 106096f27 (đợt 7, baseline).
- **Chuyển sang đợt khác**: 591fe9055, 34120f517, 9521aaaad, a8bd6b479, f03507c83, 2324a31a4 → đợt 5; 004cf9200, 8b37f34ef → đã ở đợt 1b.

### Đợt 4 — luật 1 (thẻ)
| Tool | Thẻ | Trạng thái |
|---|---|---|
| `next_step` (ppm-tabs) | `ppm-tool-summaries-next-step.ts`, nối ở `ppm-tool-call.ts` (cả 2 chỗ dispatch); dòng xám `quiet` ở `tool-cards.tsx` (cb4227070) | `tests/web/next-step.test.tsx` 19/19. Test phủ thẻ của 1b (2a2ecef51, mượn tạm, không commit): `next_step` **qua**; 14 lỗi còn lại là `memory_*`, `db_*` — thiếu sẵn ở gốc 9e800ad93, 1b sửa cùng test đó |

### Đợt 4 — luật 2 (Assistant)
| Tính năng / setting | Assistant | Mức bảo vệ |
|---|---|---|
| Công tắc tool `next_step` | `ai.ppm_tools.next_step` (sinh từ `tool-names.json`, đã thêm) | Bật = Card, tắt = Direct (sẵn có) |
| Fallback next-step `ai.next_step_fallback.enabled`, `.daily_budget_usd` | **Đã thêm** (37d73872b, `settings_ai_more.rs`, ghi qua `PUT /api/settings/next-step`) + test | Bật / nâng trần = **Card** (tốn tiền không người trông); tắt / hạ = Direct |
| Spec approvals của manager (ppm/269) | Có (rr thêm trong 70a64322a: `settings_assistant_more.rs`, catalog, entries) | Bật = Card (theo rr), chỉ từ trang PPM |
| Model gợi ý (ppm/193) | `ai.next_message_suggestions.model` (sẵn có) | Direct |
| Khoá dự án Windows, session status, usage dialog, ppm/121/148, lô D | Không phải setting | — |

### Kiểm TS (HIEN-PC 25/12 ~05:20, commit trống 16 GB, không tsc khác)
- `bun install --frozen-lockfile` (qua `ak host gate`): 1053 gói.
- Test web từng file: next-step 19, assistant-stream-no-jump 5, account-usage-popup 19, next-message-suggestions-settings 7, next-message-suggestion 23, next-message-suggestion-composer 7, manager-spec-switch 7, folder-name 8, decision-set-no-manager 5, assistant-card-followup-thread 10, card-draft-link 6, card-draft-link-render 1 → **117 pass, 0 fail**.
- `tsc --noEmit -p tsconfig.json` (heap 4096): **không báo lỗi**.
- Rust: chưa biên dịch.

### Rủi ro biên dịch (đợt 4; ưu tiên chỗ tự viết)
1. `next_step/service.rs` (viết lại, 204d0ba6d): `suggestions::{ErrorCode, OneShotRequest, Port}`, `Targets::pick(&lookup, ..)` (closure → `&dyn Fn`), `target.provider.complete(..)` trong `tokio::select!` với `watch::Receiver::wait_for`, `estimate_usd(.., u64, u64)`, `GateInput.turn_origin: origin.as_deref()`, `Clock`/`NewId` type alias; `Service::new(port, fallback, budget, now, new_id)`.
2. `next_step/tests.rs`: `Fake: Port` (sync `settings`, `session_facts`), `FakeProvider: OneShot` (`list_models -> BoxFut<Vec<Value>>`), `LiveFacts.provider_id: String`, Codex MCP vẫn `tool: "MCP"`.
3. `next_step/live.rs`: `Budget::new(Arc<FileStore>, Clock)`, `BudgetStore::load`, `local_day`; `suggestions::runtime::live_port` (mới).
4. `assistant/telegram/suggestion_button.rs` (008ca4ad6): `attached: HashMap<String,(AnswerPage,String)>`, `wanted`/`sync`, listener next-step trên `broadcast::Receiver` (`Handle::try_current`), `Action::Clone`; test mới dùng `buttons::Take::Ok`. `bridge.rs`: 3 trường `ButtonDeps` mới. `inbound.rs`: `Action::NextStep`, `press_suggestion(.., next_step)`, `NextStepPress: PressService`.
5. `project_key*.rs` + `storage.rs`: bỏ `APPROVAL_ROWS`/`move_approvals` (import `rusqlite::Transaction` còn dùng?), `LOWER_CASED_KEY_TABLES` dùng trong tests; `once::decide(.., false, || Ok(()))`; `tasks/mcp_tools.rs` test `Transaction::new_unchecked(&db, ..)` trên `Db`.
6. Chuỗi ppm/70: `open_assistant(.., &str)` ở 4 chỗ gọi; `known(..).provider`; `recorded_provider(..)?` trong closure `api::db` (collab/mod.rs, org/view.rs, `promotable_chat`); `schedules::insert_provider_session` re-export; `crate::schedules::providers::record_provider` trong test.
7. `card_ok.rs`/`card_format.rs`: `no_manager` ở mọi `CardView { .. }` (đã thêm cho 5 chỗ chỉ bên mình có).
8. `collab/mod.rs` status: `let mut phase` + `trace` dùng chung; `session_trace::{last_answer_for_traces, turn_ends_of}` (`HashMap` đã import); `chat/socket.rs::preview_line_of`.
9. `database/mcp/approval.rs`: module test `unattended_tests` mới (`set_test_origin`, `test_watch`, `ask` 8 đối số: có).
10. `basic/mod.rs`: `fold_dots` (unix: `PathBuf::from("/")`), 2 module test.
11. `child_alerts`: `Ordered::retain` + `get_mut` trong `WakeDebts::lagged`; `AlertDeps::running` mặc định.
12. Không biên dịch sẽ đỏ test (không phải lỗi build): **`provider_lint` baseline** (106096f27 không lấy) → `PPM_PROVIDER_LINT_PRINT=1 cargo test provider_lint` rồi chép baseline; **golden hướng dẫn** → `RECORD_INSTRUCTION_GOLDEN=1 cargo test every_instruction_block`.

Test Rust nên chạy (lọc): `next_step::`, `tab_tools::next_step`, `assistant::telegram::suggestion_button`, `assistant::telegram::inbound`, `assistant::settings_ai_more`, `project_key::`, `tasks::mcp_tools::tests::manager_lists_every_task_tool`, `storage::`, `tasks::child_alerts`, `basic::sessions::provider_door_tests`, `chat::socket_internal_tests`, `chat::socket_smart_tests`, `collab::`, `org::`, `database::mcp::approval`, `assistant::card_ok`, `assistant::telegram::card_format`, `assistant::card_actions`, `assistant::card_store`, `collab::deferred`, `session_trace::`, `chat::usage`, `basic::usage_contributing`, `memory::fold_dirs`, `basic::tests`/`fold_dots_tests`, `suggestions::context_buffer`, `smart_approval::tests`, `assistant::managers_spec_grant_tests`, `provider_lint`.

### Rủi ro khi trưởng nhóm gộp với đợt khác
- **Đợt 1b**: `decision-set.tsx` (1b có `cardTakesAnswer` cho ppm/213; ở đây ppm/148 thêm `cardHasManager`) → khi gộp, `cardTakesAnswer` nên kèm `cardHasManager(card)`. `tool-cards.tsx`: cb4227070 thêm nhánh `ppmSummary?.quiet` ở `ToolCard` kiểu cũ — khung một dòng của 1b (ppm/289) phải vẽ được `quiet`. `tests/web/next-step.test.tsx`: bản rr tip (sau ppm/289) dùng `forgetToolChoices` và `[data-tool-status="error"]` — ở đây để `.text-error` theo khung cũ; sau gộp 1b đổi theo tip. `message-list.tsx` (6770ff15b), `chat-tab.tsx`, `use-chat.ts`, `message-input.tsx` (next-step, ppm/153).
- **Đợt 5**: c31379061 (ppm/255, Codex MCP tên `<server>:<tool>`) phải đổi cùng lúc `next_step/answer_gate.rs::called_tool` (bỏ nhánh `"MCP"`) và test `codex_mcp` trong `next_step/tests.rs` về bản tip rr. `chat/socket.rs` ở đây có thay đổi của ppm/70, lượt không người trông (306b018d6), `preview_line_of`.
- `live_home_guard.rs`: cùng dòng sửa với 3a81d5ba3 → gộp sạch.

### Câu hỏi còn mở (đợt 4)
1. **Bộ kiểm V0 "việc giao đi"** (chat con đứng / xong không kết quả → báo quản lý; bộ phân loại + dữ liệu benchmark của Thăng): bên mình chưa từng chạy (chỉ V1: lượt lỗi, chờ RAM, wake không trả lời; cộng stall/wait-chain riêng). Đưa V0 vào `child_alerts` là tính năng mới (~2,5k dòng + test). Có muốn làm ở đợt 7 không?
2. Mất test cửa Antigravity/can_use_tool của lô D trong `live_mode_tests.rs` (file bên mình không có): viết lại ở đợt 5 khi gộp live_mode?
3. `recorded_pid_is_live` của Thăng (Linux kiểm pid dùng lại sau reboot): lấy ở đợt 7?
4. `docs/ts-sync.md`: các dòng D, ppm/153, next-step, ppm/260 của rr giữ bản mình, chưa viết dòng mới (đợt 7 gom).

| 25/12 05:30 | Gộp đợt 4 (`merge/ppm396-w4`, tip 58dedb28d) | merge --no-ff; 5 file xung đột: merge log (hợp); `basic/chat_misc.rs` lấy `known(..).provider` của đợt 4 (cùng `row_provider` với `provider_of` của 7a → `provider_of` chỉ còn cho test, `#[cfg(test)]`); `decision-set.tsx` cộng hai luật (ppm/148 không manager → Dismiss; ppm/213 không thẻ nào nhận → không Send all); `tool-cards.tsx` lấy khung 1b (nhánh `quiet` của next-step đã có trong khung mới); `ppm-tool-call.ts` nối cả references, next-step, memory, specs |

Việc đợt 7 từ lần gộp này: `cardTakesAnswer` (1b) nên tính cả `cardHasManager` (đợt 4) cho nút Send all; sửa kèm test (fixture thẻ decision-set có thể thiếu `sessionId`).
Câu hỏi đợt 4 chuyển: (1) bộ kiểm V0 việc giao đi (~2,5k dòng) vào child_alerts? → QL; (2) test cửa Antigravity/can_use_tool lô D (live_mode_tests.rs) → đợt 5; (3) `recorded_pid_is_live` bản Linux → đợt 7; (4) dòng `docs/ts-sync.md` cho lô D, ppm/153, next-step → đợt 7.
| 25/12 05:33 | Mac `ppm396-3a81d5ba3-test1` (test filter schema @da1c51086) | **FAILED** sau 165 s: 9 lỗi biên dịch **code test** (chữ ký kiểu rr): `card_replies.rs` test thẻ lesson (đợt 1) gọi `press` thiếu `mint`; test shutdown của đợt 6 trong `assistant/startup.rs`, `main.rs` gọi `record_server_start`/`describe_start` thiếu `given`. Sửa `0afb01a3f` |
| 25/12 05:35 | Mac `ppm396-0afb01a3f-test2` (test filter schema @0afb01a3f, đã có đợt 4 + 7a nửa 1) | đang chạy, lane a |
| 25/12 05:37 | Mở đợt 5 (chat d11d26e0, Opus 5.5, gốc 0afb01a3f) | lõi chat; heavy_gate giữ bên mình, phần heavy_gate để cuối sau khi ppm467 gộp (QL 25/12 05:26) |

QL 25/12 05:26: bộ kiểm V0 việc giao đi của Thăng (~2,5k dòng) **bỏ, có lý do**: PPM Tasks đã kiểm "chat được giao việc bị đứng / xong mà không báo" và báo manager qua news; thêm bộ thứ hai là trùng, tăng nhiễu. Sau beta thấy PPM Tasks sót ca nào thì lấy đúng ca đó.

### Quyết định QL 25/12 05:16 (làm trong nửa 2)
| # | Quyết định | Commit | Cách làm |
|---|---|---|---|
| 1 | Viewer hỏng chữ ký: bỏ viewer, nâng cấp phần còn lại, giữ viewer cũ + (a) WARN có tên file, (b) báo người dùng sau nâng cấp, (c) lần sau thử lại, (d) test | `3db1a5b71` | (a) lý do trả về nêu file hỏng (`manifest.json` khi chữ ký sai, tên file khi lệch SHA/kích thước), vào dòng `log_warn!`. (b) `stage.json` ghi `viewerSkipped`; `swap_in` thành công để lại `.upgrade-notice.json` (`to`, câu báo, lý do); supervisor khởi động bản mới lấy **một lần** (`take_notice`: đúng home của thư mục, đúng version vừa đổi) và nối câu đúng chữ `Console viewer not updated: signature check failed; it keeps the previous version` vào `detail` của lý do khởi động → restart news (cơ chế sẵn có, không sửa `assistant/**`). (c) không lưu gì ngoài thông báo; lần nâng cấp sau kiểm viewer lại từ đầu. (d) 4 test trong `ops/release_upgrade/tests.rs` (file hỏng có tên trong lý do + thông báo đúng chữ, một lần, home khác không thấy; manifest sửa → nêu `manifest.json`; thông báo của version khác bị bỏ; lần sau viewer ký đúng thì vào, không thông báo) |
| 2 | 4 suite `run-p1.sh` là deviation Rust-only | `27daf7c94` | Dòng mới trong `docs/deviations.md`: `p5-accounts`, `p10-account-switch`, `basic-chat`, `basic-settings-access`; ref TS `a6dbd9485`/`2541da621` (và pin `b22b8718a`/`76b70b9d1`) không có ở repo nào (repo này, origin, fork, `~/Projects/ppm` trên Mac); TS main không có Daily guard Claude/Antigravity hay model từ CLI. Không nhắn Thăng |

### Việc 1 — 163 commit rr gán đợt 7 (`2202561cf..f152ebc0b`)
Cách làm: cherry-pick `-x` theo thứ tự rr; mỗi commit có giải xung đột thêm dòng `Merge (ppm/396): …` trong thông điệp. Luật cố định: commit chỉ sửa `docs/ts-sync.md` → bỏ (ts-sync của nhánh này là bản train, sổ đồng bộ TS của rr không áp); xung đột chỉ ở docs → `ts-sync` giữ bản mình, `deviations` lấy cả hai dòng (sau đó dọn 2 dòng bị trùng, `f152ebc0b`). Commit chạm vùng đợt 4/5 làm nòng cốt → chuyển, không sửa.

Tổng: lấy sạch 53, lấy có chọn bên 28, bỏ (đã có / không áp / ts-sync) 35, đã xử lý ở đợt trước 27 (13 cherry-pick ở 1b + 14 ghi ở đợt 1/2/3/6), **chuyển đợt 4: 11** (+ 2 commit lấy một phần, phần còn lại sang đợt 4), **chuyển đợt 5: 5**, **chưa lấy, hỏi QL: 3**. Video ppm/141 không có trong 163 dòng.

| sha rr | tiêu đề | kết quả |
|---|---|---|
| 237066fb4 | fix(cli): a closed port on Windows reads as free; gate unix-only tests (ppm/10) | lấy, chọn bên (05b2c1f23): Windows port probe: rr's PORT_PROBE_LIMIT (5 s Windows, 1 s elsewhere) and connect_means_answered replace this branch's 3 s everywhere; chat/headless.rs and collab/create.rs already gate the same tests (kept ours). |
| 049ba2d80 | fix(git): answer "not a git repository" with 409 and count only real repositorie | bỏ: train already has this (TS 8c79795b3, ppm/160): 409 NOT_A_GIT_REPO middleware and is_git_repo; kept ours |
| 981155de4 | feat(schedules): keep the turn each session-schedule run was, and the owner's pr | lấy, chọn bên (7877f54f2): train already has the run's turn_id and the owner's provider (b7820eeb7, 6178f567c): kept ours; only the TS import now carries schedule_runs.turn_id (copied when the TS table has it) |
| 065ada251 | docs(ts-sync): main_synced bf4c50172; E ported in p89-1c; the 677f457df..bf4c501 | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| b6c5cdbd8 | fix(server): take the port before opening and migrating the database (ppm/10 rev | lấy, chọn bên (9f139cb18): kept this branch's stalled-0.27 hand-over and live_home_guard check first, then bind the port, then open the database; install_parts::start_if_needed stays; main.rs tests: ours plus serve_order_tests |
| b5d47b143 | test: a fake repository has HEAD, objects and refs; the pre-v4 upgrade lands on  | bỏ: train already has the fake repository helper (fake_git_dir) and the schema test; nothing left |
| a46165826 | fix(autostart): Windows task account from the token, run-ppm.vbs as UTF-16, quot | bỏ: train already has both (JScript launcher written as UTF-16 with BOM instead of VBScript, task account from GetUserNameExW, ppm/236); the only argument is __ensure_supervisor__, so rr's argument quoting adds nothing |
| 61f653308 | fix: the 1e review's nits: a run named before its turn gets the turn, a lagged t | lấy, chọn bên (7eef1430d): assistant/ halves (task-closure listener catching up after Lagged, atomic card payload patch) moved to wave 4; schedules/dispatch.rs: this branch had the same gap (a turn named between begin() reading the flight and the run landing on it was never written), so attach_run is ported onto this branch's dispatch with its own test |
| 41d92e3b5 | fix(schedules): ctx.ai.chat gives the schedule's mode only to a chat it opens (T | bỏ: train already has this (a4c7afbd7: ctx.ai.chat keeps an existing chat's mode, SCRIPT_MODE_NOTE); leftovers were duplicates |
| 5db7698a7 | fix(cli): ppm backup and ppm restore go through CliContext, and a restore waits  | lấy (c793bd93c) |
| 85e0265fa | test: end three flaky tests that turned the gate red with no fault (ppm/113, ppm | lấy (0a77f39dc) |
| dd0207e85 | docs(ts-sync): 13 known paired-gate reds while local/test lacks batch S's TS com | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| 3d47def4b | fix(extensions,specs,misc): real provider for extension, spec, journal, task, me | **chuyển đợt 4**: needs basic::sessions::chat_provider from 6f63323f2 (wave 4) and edits memory_guard/waits.rs; ppm/70 series goes together |
| 106096f27 | chore(provider-lint): baseline 113 -> 4 entries, all proxy/agent.rs (ppm/70) | **chuyển đợt 4**: provider-lint baseline of the ppm/70 series (needs the wave 4 provider door first) |
| 0a8fab9f4 | feat(web): composer ghost and chip for the next-message suggestion, from TS main | **chuyển đợt 4**: next-message suggestion composer (batch P): suggestions architecture is wave 4's (QL #7) |
| 0818fb213 | docs(ts-sync): batch P ported, with its deviations (p89 P) | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| f9eab27d6 | fix: P review nits — the mode-picker comment sits over its own arm, the Telegr | **chuyển đợt 4**: batch P review nits (Telegram suggestion switch, chat socket) |
| 2310efc49 | docs(ts-sync): J review follow-ups (p89 J) | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| 7b1185d53 | test(web): Rewind code puts back every later turn's calls, previewed and undoabl | lấy, chọn bên (87bf83012): docs/ts-sync.md keeps this branch's version (rr's TS-sync bookkeeping does not apply) |
| 5e6ca5121 | feat(web): long approval cards stay answerable — buttons stick, long blocks sc | lấy, chọn bên (27328f4d5): train already has the long approval card (TS 6c1af229f via the TS web sync c52f56f61; the component is identical): kept ours in every conflicted file (the Assistant mirror card stays wave 4's); only rr's test is added |
| ca1586c8a | test(contracts): ppm/121's no-OK-without-a-manager-chat is a deliberate differen | bỏ: contract for ppm/121's no-OK-without-a-manager gate, which this branch does not have (wave 1 notes) |
| 6b7aef716 | test(contracts): p8-assistant fails when ppm-rs offers OK on a card with no mana | bỏ: skip same ppm/121 gate contract (this branch has no such gate) |
| e975741e3 | fix(web): a chat bound to a spec whose folder is gone shows no spec pane | lấy (9daa7826d) |
| a93cce155 | fix(specs): a chat whose spec folder is gone can start a new spec (no 409) | lấy, chọn bên (e01017386): kept this branch's state_lock and binding flow; added rr's check that the bound spec's folder still exists |
| 3e535adc7 | docs: p1 keeps its pin (GET /api/upgrade a known red until local/test has K); an | lấy, chọn bên (75033757a): docs/ts-sync.md keeps this branch's version (rr's TS-sync bookkeeping does not apply) |
| 930b6289b | test(pin, recent): pin the pinned tabs, bulk closes and every device's Recent ti | lấy, chọn bên (ef580deda): api.rs: this branch already has recent_open_keeps_every_devices_newest_open_time (wave 1); command-palette-built-in-items.test.tsx stays deleted (wave 1); the other three web tests are taken |
| c1c569a0d | test: write every stand-in script through one helper that waits out ETXTBSY (ppm | đã xử lý ở đợt 6 (chuyển ý vào test_fakes::write_fake, e4866f1c7) |
| 339945692 | docs(ts-sync): row D ported on p89-d (ppm/89, batch D) | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| db7537c79 | fix(accounts): a refresh that fails is logged, and a rejected refresh token mark | lấy ở 7a việc 2 (d6274cc34, phải có trước retry OAuth) |
| 46b130e5b | docs(ts-sync): ppm/125 refresh keeps no retry/backoff and matches invalid_reques | 7a việc 2: dòng ts-sync thay bằng bản cuối (a5739bf4b) |
| 71aa4b47c | docs(ts-sync): batch X compared with ppm-rs: nothing to port (ppm/89 item 6) | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| ffa896c82 | fix(console-host): PUT /files refuses an empty body and answers EISDIR as TS doe | đã xử lý ở đợt 6 (chuyển ý, f9492a7c0) |
| 10c3cd68d | docs(console-host): the relay's Windows VM run, G ported in ts-sync, L waits for | đã bỏ ở đợt 6 (docs của bản port rr) |
| 415f21af5 | feat(web): the browser halves of batch R (ppm/89) | lấy, chọn bên (aa7c290a1): train already has the browser halves of batch R (TS web sync c52f56f61): kept ours in every conflicted file (the Assistant card withdrawal part is wave 4's anyway); rr's tests and the schedule run-link e2e are taken |
| 11c7deffc | test(contracts): the three paired suites red on base — p8-memory expects ppm/8 | lấy, chọn bên (36d81d06f): run-p1.sh and deviations: both sides' lines kept (the executable bit kept); ts-sync ours |
| a20072cd2 | test(contracts): run-h2-assistant-settings reads origin/main; p8-memory checks t | lấy, chọn bên (46ae2ebdf): p8-assistant-settings keeps this branch's intro filters and adds rr's spec_review filter; deviations: both sides |
| af830ba5b | docs(ts-sync): when the two p8-assistant-settings exceptions come out (ppm/120) | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| beedf9a12 | docs(deviations): agy store scrub keeps rowids through VACUUM; a db left Busy is | lấy, chọn bên (82e330269): docs only: deviations keeps both sides' rows |
| dec457467 | test(contracts): compare a turn's phases up to thinking, ignore the Rust-only su | **chuyển đợt 5**: contract of ppm/69 (G12 h/i: connecting phase, promptCache/turnBindings in chat/), which this branch lacks; goes with the chat core |
| f03295384 | test(contracts): compare turnBindings by shape; the fixture CLI never runs TS's  | **chuyển đợt 5**: ppm/69 contract (turnBindings by shape); goes with the chat core |
| b36421a57 | fix(import,speech): keep in-tree symlinks on import; re-create lost soname links | lấy (90ac433c3) |
| c13af8909 | test(lsp): a server in an imported install starts without node_modules/.bin (ppm | lấy (92e9462d6) |
| 5cf48da4b | fix(import): carry a symlink only if its text stays inside the tree wherever the | lấy (c956b7ecc) |
| 57a91b100 | fix(bootstrap): echo x-ppm-settings-client clientId on smart_approvals settings: | lấy (30fb82738) |
| f0758e8fc | test(contracts): build dedicated TS ref for paired gate (ppm/118) | bỏ: rr's gate infrastructure (scripts/build-ts-ref.sh builds the TS ref from the contributor's local/test); wave 6 did not take build-ts-ref either, and the refs exist nowhere here (QL: deviation) |
| 05a82eaa3 | fix(security): isolate server working directory and resolve app files from exe ( | lấy, chọn bên (211fa2514): ppm/138 G19 taken (the server and its service run in a dedicated empty <DATA_DIR>/work, app files found from the exe): autostart.rs keeps this branch's JScript launcher, PT5M limit and PATH line and adds the work folder to the systemd unit, launchd plist and the Task Scheduler <Exec>; p15-autostart compares with TS after both documented differences (PATH ppm/274, work folder ppm/138); gaps: rr's G19 row, this branch's G20 row; deviations: both |
| 58809f1ba | fix(supervisor): recreate deleted work dir and keep autostart units missing-dir  | lấy, chọn bên (3b1a146b5): Task XML drops <WorkingDirectory> again (Task Scheduler fails on a deleted folder), on this branch's JScript launcher; enable_windows uses ensure_work_dir; p15-autostart follows; deviations: one row each (ppm/274 PATH, rr's newest autostart row), gaps: rr's G19, this branch's G20 |
| b6aaa035a | docs(ts-sync): main_synced 7b6a99815; name round 2's unlisted commits, T's event | lấy, chọn bên (8be606b9d): docs only: ts-sync keeps this branch's version, deviations keeps both sides' rows |
| 5ffc5dbab | fix(web-browser): drag, Shift+click and copy select text like Chrome (ppm/146) | lấy (0944ad707) |
| f051fc86d | docs(ts-sync): web browser pointer_params differs from TS on held button and mod | bỏ: ts-sync bookkeeping of rr (this branch keeps its own ts-sync) |
| 8100f8db8 | fix(windows): curl no longer flashes a console window on every HTTP call | đã xử lý ở đợt 6 (curl qua hidden_spawn, f3dcc7afa) |
| d7aa5007b | fix(windows): no console window for the supervisor's netstat and powershell prob | đã bỏ ở đợt 6 (supervisor đã spawn qua hidden_spawn) |
| 29d5ecd69 | fix(platform): no dead_code warning for hide_console off Windows | đã bỏ ở đợt 6 (hide_console) |
| 7a9959938 | test(dev-build): run the release-folder symlink test on Unix only (ppm/150) | lấy (14f01dec8) |
| 765ca1f89 | fix(lint): waive dead_code for hide_console off Windows | bỏ: dead_code waiver for platform::hide_console, which this branch does not have (hidden_spawn instead; wave 6 skipped 29d5ecd69 likewise) |
| 2a262e230 | test(contracts): system-tunnels reads the TS ref that has ppm_status.remoteDeskt | đã bỏ ở đợt 6 (build-ts-ref không có trên train) |
| f5f39d1b9 | feat(metrics): macOS full metrics tier — processes, sensors, GPU, Wi-Fi, hardw | lấy (c5c77ed18) |
| ce1be2595 | feat(remote-desktop): macOS avfoundation capture and CGEvent input (ppm/145 G4) | lấy, chọn bên (e811c5999): text injection: this branch's X11/Wayland arm now only off macOS, rr's darwin_input arm on macOS (the other input arms auto-merged the same way) |
| 513675f01 | docs: close G2 and G4 (macOS metrics, Remote Desktop) with the input-test rule ( | lấy (4b337d690) |
| 6f40ac553 | fix(metrics): bound macOS plist parsing and keep ioreg out of the sensors lock ( | lấy (ea9bc2ab2) |
| 0799ae2f1 | fix(server): a lagged /ws/global stays open and tells the tab to resync (ppm/161 | lấy, chọn bên (dc4cc96f4): kept this branch's per-tab request arm (user_devices tab slot) and took rr's global_frame for the event arm, so a lagged socket stays open and is told to resync |
| baa712d73 | fix(server): coalesce /ws/global lag resyncs to one per 2 s, never dropping the  | lấy, chọn bên (53d7c35e3): kept this branch's tab registration and per-tab request arm; took rr's LagResync (one resync per 2 s, never the last dropped) |
| 6c41b39bb | test(contracts): the memguard scripted CLI asks every hook a shell call reaches, | lấy (817a339df) |
| 23eb139fe | test(contracts): memguard fixture merges every hook's verdict deny > ask > allow | lấy (bf4671bc2) |
| 72ec12bb6 | docs(overnight): Manager decides = dangerous actions wait for the morning; the d | lấy, chọn bên (6b6e8e35c): rr's own plan doc (Overnight came from rr in wave 1): rr's text |
| 8d0367db9 | fix(system): Total row and header reserve the body's scrollbar gutter so columns | lấy (04e1682f2) |
| 17fa67f89 | test(system): mount the row on its own, the virtualizer draws none under happy-d | lấy (c4e6d5626) |
| 460638a23 | feat(accounts): per-model weekly limits from limits[] on the account card and us | **chuyển đợt 5**: per-model weekly limits touch chat/usage.rs; weeklyScoped also collides with this branch's claude_fable::scoped_buckets (the API reports only Fable in limits[] today): wave 5 picks one reader |
| 123981a02 | fix(accounts): usage-history model buttons wrap, fall back when the model leaves | **chuyển đợt 5**: review nits of 460638a23 (usage-history model buttons) |
| 1e42527fd | test: skip the ppm-rs-only learning intro in the settings contract; the stop bar | đã bỏ ở đợt 1 (rỗng, trùng 408a5044c) |
| 62e2e083b | test: leave phase D's three ppm-rs-only learning intros out of the settings cont | đã bỏ ở đợt 1 (rỗng) |
| 62a0f3119 | feat(voice): the web mic dictates with the browser by default, existing devices  | đã bỏ ở đợt 2 (QL #11, viết mới mic theo máy) |
| 8b4345abe | fix(learn): the scorecard keeps done.usage tokens as the turn's own part, only t | lấy (46752ac20) |
| a17802c56 | fix(learn): name the type of the tokens totals the scorecard no longer keeps (pp | lấy (21dde8f88) |
| 3bd327f68 | fix(windows): no console flash on tailscale/taskkill/powershell spawns; gate Uni | lấy, chọn bên (629bd9b1f): carried onto this branch's hidden_spawn (wave 6's way): hidden_spawn::hide(&mut Command) added beside command/tokio_command, and rr's platform::hide_console calls are hidden_spawn::hide; ops/console_host.rs keeps this branch's tests (rr only gated one to Linux) |
| 79a826a61 | test(windows): gate dev_build helpers that only the Unix tests use (ppm/158) | lấy (23b1d3bb0) |
| 8741f6714 | fix(windows): hide the console of the remaining taskkill/powershell/cmd/schtasks | lấy, chọn bên (8b6e27eeb): same as 3bd327f68: hide_console calls are hidden_spawn::hide; supervisor/autostart.rs keeps this branch's version (every supervisor spawn already goes through hidden_spawn, test-enforced) |
| af04b3760 | fix: the nits left after p1215g2 (ppm/170) | lấy, chọn bên (3e463d01f): taken: the Overnight fence for /tmp browser profiles, the learned item with no text, the e2e fixture; left: ppm/168's running totals by the chat's provider (turn_usage, work_stats) needs basic::sessions::chat_provider from wave 4 and rr's turn_usage layout, so it goes to wave 4; storage test, contracts intro lists and the tool-card comment already as this branch has them |
| aeebce4f3 | docs(platform): hide_console is called on every OS and sets creation_flags (ppm/ | bỏ: docs of platform::hide_console (this branch uses hidden_spawn) |
| 02a93b3ca | fix(web): a tool row's output folds to a default size with Expand, and MCP text  | bỏ: wave 1b took rr's tool frame with ppm/175's output fold (PREVIEW_CHARS, tool-row-output-size); nothing left |
| 7046c1ade | fix(web): a tool output's Show less stays while the block is open, whatever the  | bỏ: ppm/178: wave 1b's tool frame already has it (kept ours) |
| dafa0af67 | fix(web): Show less stays only where a narrower window would fold the output, so | bỏ: ppm/178: wave 1b's tool frame already has it (kept ours) |
| 0988d55b5 | fix(git): a file named with a leading dash is a file, not an option (ppm/179) | lấy (8c1eb0498) |
| 8dd488100 | test(git): the dash-named file fixture ignores global gpgsign and hooks (ppm/179 | lấy (56a8a1f00) |
| c59aa63f8 | test(web): put back the view mode and compact-rows setting the toggle tests chan | bỏ: ppm/178 tests: wave 1b's versions of these tests are the ones for the one-line frame (the compact-rows setting is gone); kept ours |
| da991f3b5 | test(web): restore the compact-rows setting the bash and row tests turn off, and | bỏ: ppm/178 tests: wave 1b's versions are the ones for the one-line frame (the compact-rows setting is gone); kept ours |
| 667e33099 | test(git): the dash-named file tests read the answer through api::ok's data wrap | lấy (9eb6762c7) |
| e2059fe52 | docs(ext-git-graph): the file-path guard allows a leading dash, the others still | lấy (5a1c3d834) |
| d190532ee | fix(web): usage-limit banner wraps its buttons under the text in a narrow window | lấy (c4b4ff435) |
| d16761a08 | fix(accounts): deleting an account takes its chat bindings and readings with it; | lấy, chọn bên (d93adbb8c): this branch's account modules plus orphans; the deletes and the start sweep auto-merged |
| 050b58d94 | fix(accounts): orphan sweep runs after its snapshot under the write lock, no LIK | lấy (4da9c13d2) |
| 3b5f4c497 | fix(accounts): orphan sweep's write transaction rolls back when COMMIT fails; sn | lấy (abb4a6c31) |
| f6717a3d4 | chore(accounts): provider-lint allow on forget_account's account-store provider  | lấy (1c7f2bfa5) |
| 404bb4c31 | ppm/187: audio files on a card play in place; Telegram sends them as audio or a  | **chuyển đợt 4**: ppm/187 audio on cards: Assistant Telegram media/card_relay and assistant cards UI |
| 3b875cfc2 | test(p205): add RED tests for chat-filed card-context title and bubble display | **chuyển đợt 4**: p205 card-context title: assistant/card_forward.rs, forward_blocks.rs |
| f1a5f2790 | feat(p205): show forwarded card title via chat-filed ppm-card-context-v1 | **chuyển đợt 4**: p205 card-context title: assistant/card_forward.rs, forward_blocks.rs |
| c8c2708a8 | fix(learn): catch corrections typed mid-turn, read exit codes, run effects daily | lấy (7355df4f0) |
| 9b601b891 | fix(restore): refuse ppm restore when a server holds the db without a supervisor | lấy (1c12bb723) |
| e033cf35e | fix(database): audit a PPM folder reached through a linked folder, refusing only | **chuyển đợt 4**: brings storage::with_resolved_parent, which wave 0 assigned to wave 4 with live_home_guard (two waves adding it would clash) |
| 2872e2f33 | docs: how to isolate a ppm-rs run, and the live-folder guard | **chuyển đợt 4**: docs of the live-folder guard (live_home_guard is wave 4's) |
| 0131a50f6 | fix(web-browser): keep PPM's Chrome off the macOS keychain without a login keych | bỏ: kept this branch's chrome env override and test_fakes::write_fake; rr's mock keychain on macOS and kill-on-drop monitor auto-merged |
| b50e950af | fix(web): a relative chat link in Markdown opens that chat, not a file (ppm/226) | lấy (f951cd97c) |
| e757bc326 | Merge rust-beta2/assistant-tools into release/0.28.0-beta.2 (manager task tools  | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 7f36aa45c | Merge rust-beta2/assistant-tools up to a3169ee41 into release/0.28.0-beta.2 (ses | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| e7c152f58 | Merge rust-beta2/codex-model into release/0.28.0-beta.2 (Settings lists the Code | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 4ea39d93f | Merge rust-beta2/codex-model up to 5ced74402 into release/0.28.0-beta.2 (a saved | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 056ba5ca6 | Merge rust-beta2/assistant-tools up to 24fbf4fdc into release/0.28.0-beta.2 (Acc | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 7efb39587 | merge: per-account usage caps with projected-usage rotation (ppm/273) | đã bỏ ở đợt 3 (rỗng, train có ppm/273) |
| 1d68e880c | merge: stop the CLI's own follow-up turn on a capped account, Fable caps for one | đã bỏ ở đợt 3 (rỗng) |
| faf21d274 | merge: read a 1-year token's usage from rate-limit headers, keep a Fable cap edi | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| ac6524e44 | merge: usage refreshes after import, per-account refresh, cooldown keyed by acco | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 58442675f | fix(pick-2): schema 11 for approval_rules_removed, one history_extra, a test mig | bỏ: schema 11 của rr cho approval_rules_removed; đợt 0 đã gộp schema theo tên (once) |
| c5b4190de | Merge rust-port/beta2-voice-opus into release/0.28.0-beta.2 (voice step timings  | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 610688c6a | fix(pick-2): wire Hiển's Settings tools to ppm-rs's own voice-reply and sugges | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| ac26f0250 | test(pick-2): the whisper block tests follow a whisper-cli on the host's PATH in | bỏ: code train (0.28.0-beta.2) Thăng gộp vào rr; bên mình đã có |
| 695aabbd9 | test(pick-2): p5-accounts ignores the three account fields hienlh added (capStat | lấy, chọn bên (3e2a046f0): p5-accounts ignores both sets of ppm-rs-only fields (Daily guard, and capState/sameAccountAs/usageCooldownSeconds); deviations: both |
| 7584c2200 | test(e2e): the Fable usage e2e waits for the server's database lock when it seed | lấy (ad4603edf) |
| c0d822fc4 | fix(accounts): a day's count starts from Claude's last reading before 00:00 only | lấy, chọn bên (8dc039779): docs only: ts-sync keeps this branch's version, deviations keeps both sides' rows |
| e33bf3e9c | test(e2e): seed the machine's own Antigravity row before asserting it takes no c | bỏ: wave 3 decided the machine's own Antigravity row takes caps (ppm/229): kept ours |
| d8c2a02f0 | test(e2e): open the settings page on the server's own address in the Antigravity | lấy (4625bfe7b) |
| 53cc8adf8 | test(e2e): a stand-in agy so the Antigravity tab shows | lấy (e50401953) |
| 9edd773a6 | feat(accounts): Codex accounts are drawn by the shared AccountCard, with the sam | **chưa lấy, hỏi QL**: ppm/233 shared AccountCard for Codex: this branch's Codex card carries the credit-hold line and the account-type chip, which rr's AccountCard has no place for; not taken, asked |
| 3c32acc33 | feat(accounts): Antigravity accounts are drawn by the shared AccountCard, with t | **chưa lấy, hỏi QL**: ppm/233 shared AccountCard for Antigravity (with 9edd773a6) |
| 9c9afb623 | test(web): the three providers' cards share one shape (ppm/233) | **chưa lấy, hỏi QL**: ppm/233 shape test (with 9edd773a6) |
| 1ad4695c8 | feat(models): add Claude Opus 5.6 and Sonnet 5.6 to the hard-coded model list, v | đã bỏ ở đợt 3 (rỗng, giữ Opus 5.6 mặc định) |
| 202c7b4e7 | fix(web): a dragged tab lands where the drop line is, and the line follows the p | lấy (b0535f218) |
| cb487e179 | fix(web): a second finger replaces the touch tab drag instead of leaving its tim | lấy (0f5a226bd) |
| 00435e109 | test(p2-chat-mode): compare with the reference that switches a running CLI's mod | **chuyển đợt 5**: p2-chat-mode contract for group T (a running CLI takes the new mode), which is wave 5's chat core |
| 759586148 | docs: the reopened Codex MCP card differs from the reference (ppm/255) | lấy (c1527e4fd) |
| cb875fe32 | fix(cli): chat list shows every provider's chats under their project, and -p fin | lấy (39f7d2c5e) |
| 2e85159a2 | docs: the shared context budget holds for any provider (ppm/253) | lấy, chọn bên (3f791a463): docs only: ts-sync keeps this branch's version, deviations keeps both sides' rows |
| e0749fcdb | docs(deviations): the mode of an Antigravity turn that names none (ppm/190) | lấy (a5ef0ad81) |
| 15c7662c1 | fix(scripts): locked-cargo tags a checkout's build by its path, so two worktrees | lấy (621fca70c) |
| 523459a8d | test(web-browser): a name DNS answers with 0.0.0.0 alone is refused without the  | lấy (4426ad312) |
| 19edd5696 | fix(web-browser): a name DNS answers with 0.0.0.0 alone is refused without the r | lấy (f2c68ac49) |
| fe3043f75 | test(web-browser): PPM's port on this machine's own address and on IPv4 carried  | lấy (fd06d352c) |
| 796b47340 | fix(web-browser): PPM's port is refused on every address of this machine, and IP | lấy (2ae5b4b66) |
| 333280d37 | docs(web-browser): why the own-address check asks the kernel (ppm/263) | lấy (b309e54ed) |
| f12da862e | test(accounts): the Daily guard contract expects the day and cap of the hour it  | lấy (1268d404f) |
| 96ab3c95f | test(contracts): run-p1.sh keeps the arguments set so far, so PPM_CONTRACT_TZ wo | lấy (c64c5acc5) |
| 4a860220a | test(contracts): run-p1.sh keeps PPM_CONTRACT_TZ for the suites that mount a cod | lấy (e7bc797b9) |
| 0a067106c | test(contracts): p8-assistant holds each side to its own refusal when a PATCH tr | **chuyển đợt 4**: p8-assistant contract for ppm/269 (the Assistant's refusal when a PATCH turns approves on): assistant settings are wave 4's |
| bd6685cb5 | docs(deviations): the refused PATCH that turns approves on names the Settings sw | **chuyển đợt 4**: deviations row of ppm/269 (with 0a067106c) |
| 4befd27bd | feat(web): give a chat code block a header bar with its name and actions (ppm/28 | đã lấy ở đợt trước (1b/7a) |
| 33703749b | fix(web): code block fold button on desktop, header-less diff file name, choices | đã lấy ở đợt trước (1b/7a) |
| a58de6182 | fix(web): the project's Permissions dialog says what Bypass really asks about, f | lấy (9017f83c3) |
| f5d8d9010 | fix(web): the other session's collapsed reply stays two lines high with a table  | đã lấy ở đợt trước (1b/7a) |
| 99a402963 | fix(web): an older page's prompt no longer grows a frame after it lands on a pho | đã lấy ở đợt trước (1b/7a) |
| a09fd0be9 | fix(web): Wrap in the middle of a long code block keeps the line being read in p | đã lấy ở đợt trước (1b/7a) |
| 2fc8c44ba | fix(web): Wrap pressed while the chat is a paragraph behind no longer stops it f | đã lấy ở đợt trước (1b/7a) |
| 4661f9ec6 | fix(web): a tab left open across a redeploy of the same version is told to reloa | lấy (6c0aaeac5) |
| 025add0de | fix(web): Wrap keeps the place in a plain code block too when the line read span | đã lấy ở đợt trước (1b/7a) |
| f2d9bb0d6 | fix(web): the approval card no longer says a hard limit asks whatever the chat's | lấy (6f0822de7) |
| d0f470032 | test(web): the Permissions dialog test lets the closing dialog's focus timer fir | lấy (dcbd6e262) |
| 452fd2315 | fix(browser): a browser card may wait as long as it does, and the call after it  | lấy, chọn bên (7c4599a37): docs only: ts-sync keeps this branch's version, deviations keeps both sides' rows |
| 018bedf70 | fix(browser): a page that hangs no longer costs the AI its browser (ppm/271) | lấy (b68a965ec) |
| 40e758358 | fix(browser): a slow click keeps its tab, and a hung tab is closed while someone | lấy (cf69d2f51) |
| 544dc549d | fix(web): tool calls and thinking are blocks of their own again (ppm/313) | đã lấy ở đợt trước (1b/7a) |
| 7a90ddd47 | feat(web): "Tool calls in chat" brings the Claude Code look back beside Blocks ( | đã lấy ở đợt trước (1b/7a) |
| 470d4b21b | fix(web): the Claude Code look keeps the small icon inside a card's line (ppm/31 | đã lấy ở đợt trước (1b/7a) |
| 4d41805b6 | fix(web): changing how tool calls look keeps the line being read where it was (p | đã lấy ở đợt trước (1b/7a) |
| e5b14b32c | fix(web): the kept reading spot ignores clipped text and gives way to a jump (pp | đã lấy ở đợt trước (1b/7a) |
| 3b5f555dc | test(contracts): p5-chat leaves the empty thinking mark out of its comparison (p | đã lấy ở đợt trước (1b/7a) |

Chuyển đợt (tóm tắt):
- **Đợt 4**: `3d47def4b`, `106096f27` (chuỗi ppm/70 cần `basic::sessions::chat_provider` của `6f63323f2`, đụng `memory_guard/waits.rs`); `0a8fab9f4`, `f9eab27d6` (gợi ý tin nhắn nhóm P, QL #7); `404bb4c31` (âm thanh trên thẻ, Telegram); `3b875cfc2`, `f1a5f2790` (p205 tiêu đề thẻ chuyển tiếp); `e033cf35e`, `2872e2f33` (`storage::with_resolved_parent` + docs live-folder guard: đợt 0 đã giao cho đợt 4); `0a067106c`, `bd6685cb5` (ppm/269, settings Assistant). Lấy một phần: `61f653308` (phần `assistant/` — listener task-closure bắt kịp sau Lagged, patch payload thẻ nguyên tử — sang đợt 4; phần `schedules/dispatch.rs` đã port), `af04b3760` (tổng chạy `turn_usage` theo provider của chat, ppm/168, cần `chat_provider` — sang đợt 4). Test `card-withdraw-ui.test.tsx`: ca "done report whose task was closed" `skip` chờ `bf9cb406f` của đợt 4.
- **Đợt 5**: `dec457467`, `f03295384` (contract ppm/69 G12 h/i trong `chat/`); `460638a23`, `123981a02` (giới hạn tuần theo model đụng `chat/usage.rs`; `weeklyScoped` trùng `claude_fable::scoped_buckets` của train → đợt 5 chọn một bộ đọc); `00435e109` (contract nhóm T).
- **Hỏi QL**: `9edd773a6`, `3c32acc33`, `9c9afb623` (ppm/233 gom thẻ Codex/Antigravity về `AccountCard` chung): thẻ Codex bên mình có dòng credit hold và chip loại tài khoản mà `AccountCard` của rr không có chỗ; lấy thì phải mở rộng `AccountCard` trước.

Dòng móc nối chạm vùng cấm (chỉ 1 dòng, cố ý): `chat/socket.rs` (`4da9c13d2`, gọi `accounts::orphans::bind_if_account_exists` thay `INSERT OR REPLACE` khi chat Antigravity đổi id), `collab/approvals.rs` (`7c4599a37`, `APPROVAL_WAIT` thành `pub(crate)` cho thẻ trình duyệt ppm/271).

Chỗ chọn bên đáng nhớ:
- `http_loopback.rs`: thời gian chờ cổng của rr (5 s Windows, 1 s nơi khác) thay 3 s mọi nơi của mình (`05b2c1f23`).
- `main.rs`: giữ `stalled_027` + `live_home_guard` trước, rồi **bind cổng trước khi mở DB** (ppm/10), giữ `install_parts::start_if_needed` (`9f139cb18`).
- `schedules/dispatch.rs`: bên mình có cùng kẽ hở ghi `turn_id` → port `attach_run` + test riêng (`7eef1430d`).
- ppm/138 G19 (`211fa2514`, follow-up `3b1a146b5`): server chạy trong `<DATA_DIR>/work` rỗng, file app tìm từ exe; `autostart.rs` giữ JScript launcher/PT5M/PATH của mình; Task Scheduler **không** có `<WorkingDirectory>` (follow-up rr), thư mục tạo lại khi khởi động; contract `p15-autostart` so với TS sau 2 khác biệt ghi trong deviations.
- Console Windows: `platform::hide_console` của rr → `hidden_spawn::hide` (helper mới cạnh `command`/`tokio_command`, như đợt 6 chuyển ý).
- `api.rs` `/ws/global`: giữ slot tab của mình + `global_frame`/`LagResync` của rr (ppm/161).
- `remote_desktop/backend.rs`: nhánh X11/Wayland của mình chỉ khi không phải macOS, nhánh `darwin_input` của rr cho macOS (ppm/145 G4).

### Nháp ghi chú phát hành beta 0.28.1 (thêm của đợt 7a)
- An in-app upgrade of a Windows install also updates the Console Host viewer package, after checking its signature; if the check fails, the old viewer stays and you are told after the upgrade.
- Spec mode's steps show a readable line in the chat.
- "Tool calls in chat" is now the same on every device.
- macOS: full system metrics (processes, sensors, GPU, Wi-Fi, hardware, apps) and Remote Desktop capture and input.
- The AI's browser survives a page that hangs; a tab left open across a redeploy is told to reload.
- The project's Permissions dialog says what Bypass really asks about.
- PPM's server and service run in an empty work folder, so an extension's working-folder root no longer exposes PPM's data.
- The web browser refuses PPM's own port on every address of this machine, and names DNS answers with 0.0.0.0 alone.
- A dragged tab lands where the drop line is.
- An OAuth token refresh is retried on 429/5xx; a rejected refresh token asks you to sign in again.

### Kiểm TS nửa 2 (HIEN-PC, commit trống 21–22 GB, không tsc khác)
- 19 file test web chạm trong nửa 2 (một tiến trình): **190 pass, 3 fail** lần đầu → sửa `command-registry.test.ts` theo lệnh "Waiting on you" của nhánh này, `skip` 1 ca của `card-withdraw-ui` chờ đợt 4 (`9370de2d3`) → các file đó xanh (9/9; 11 pass 1 skip).
- `tsc --noEmit -p tsconfig.json`: **0 lỗi**.

### Rủi ro biên dịch (nửa 2; ưu tiên chỗ dễ lỗi)
1. `supervisor/autostart.rs` ghép tay qua 2 commit ppm/138: `generate_task_xml(launcher, user)` (2 tham số, mọi chỗ gọi kể cả test ở ~1890 và ~2025), `ensure_work_dir(&default_data_dir(..))`, `default_work_dir`, systemd `WorkingDirectory=-{work_str}`; `supervisor/mod.rs` + `watchdog.rs` tạo lại `work` (auto-merge từ `58809f1ba`); `app_files.rs` (`resolve_exe_dir`, `dev_checkout`, `web_dir_for` 3 tham số), `extensions/vscode_api.rs`.
2. `supervisor/mod.rs`: `let mut initial_reason`, `take_notice` (StartReason.detail là `pub`); `ops/release_upgrade.rs` `note_viewer_skipped`, `NOTICE_FILE`, `VIEWER_NOT_UPDATED`.
3. `main.rs`: `bound: Option<TcpListener>` (bind trước `open_db_file`, `bind_addr` bị move), `serve_order_tests` (đọc `include_str!("main.rs")`), quét orphans (`accounts::orphans`, `storage::db_path`).
4. `api.rs` `/ws/global`: `select!` thêm nhánh `sleep_until(resync.due_at()…)` + `GlobalFrame`, cạnh nhánh `tab` của mình.
5. `hidden_spawn::hide(&mut std::process::Command)`: gọi với `cmd.as_std_mut()` (tokio) ở `remote_desktop/host.rs`, `terminal/run.rs`, `network/tailscale_cli.rs`; `files/system/mutate.rs` `hide(command)` với `&mut Command` std; `tailscale_cli.rs` còn khối `creation_flags` của rr.
6. `accounts/orphans.rs` (mới, 3 commit), `claude_accounts.rs`/`codex_accounts.rs`/`antigravity.rs` delete trong transaction, `chat/socket.rs` `bind_if_account_exists`.
7. `specs/mod.rs` `directory(&parent, v)` trong closure + `stale_binding_tests.rs` (mới); `schedules/dispatch.rs` `attach_run` + test dựng `Flight` đủ 11 trường; `import_ext/schedules.rs` thêm `turn_id`.
8. Chỉ macOS (Mac biên dịch được, Linux/Windows không thấy): `metrics_full_darwin*.rs`, `darwin_plist.rs`, `remote_desktop/darwin_input.rs`, nhánh `cfg(target_os = "macos")` trong `backend.rs`.
9. `web_browser/cdp.rs` (mock keychain, kill-on-drop), `tab_tools/browser.rs` + `tab_tools/mod.rs` + `web_browser/ai_control.rs` (ppm/271), `web_browser` own-address (ppm/231, 263), `git` dash-file (ppm/179), `cli/http_loopback.rs`.
Test Rust nên chạy thêm: `supervisor::autostart`, `app_files`, `ops::release_upgrade`, `accounts::orphans`, `schedules::dispatch`, `specs::stale_binding_tests`, `api::`, `serve_order_tests`, `web_browser::`, `tab_tools::browser`, `cli::http_loopback`, `metrics_full_darwin` (Mac), `remote_desktop::darwin_input` (Mac).
| 25/12 05:45 | Gộp nửa 2 đợt 7a (`merge/ppm396-w7a` @cd6021876) | merge --no-ff `022c12fb2`; xung đột `main.rs` (next_step::live::start + learn::daily::start, giữ cả hai), deviations + merge log (hợp) |
| 25/12 05:47 | Giao đợt 4b cho chat đợt 4 (453379c1), nhánh `merge/ppm396-w4b` gốc 022c12fb2 | 11 commit 7a chuyển sang đợt 4 + phần assistant/ của 61f653308, turn_usage của af04b3760, bf9cb406f; **các hàng Assistant luật 2** (update_channel, autostart, learn.*, Qua đêm, rail, shellCommandStyle, cài model giọng); `cardTakesAnswer` + `cardHasManager`. Đợt 7b của trưởng nhóm chỉ còn: biên dịch/test toàn bộ, merge ghi lịch sử, beta |
| 25/12 05:47 | Báo đợt 5 thêm 5 commit từ 7a | dec457467, f03295384, 460638a23, 123981a02, 00435e109 |

QL 25/12 05:45:
- **ppm/233 (AccountCard chung cho Codex/Antigravity: 9edd773a6, 3c32acc33, 9c9afb623): bỏ, có lý do.** Refactor giao diện; rủi ro mất dòng credit hold và chip loại tài khoản của thẻ Codex bên mình; Thăng đã dừng nên không ai sửa tiếp trên AccountCard của Thăng.
- **Nhánh khác vào 0.28.1:** `fix/ppm470-reset-expiry` (tip 16c3de618, từ 5a367397c) sửa `account-resets.tsx`, `account-usage-extras.tsx`, `codex-reset-credit-button.tsx`, `switch-account-view.tsx`, thêm `reset-expiry-format.ts`. Bước gộp các nhánh 0.28.1 phải có nó (chồng vùng settings/accounts của đợt 3).
| 25/12 05:52 | Mac `ppm396-0afb01a3f-test2` | **FAILED** sau 156 s: 3 lỗi biên dịch (code thường, từ đợt 4/7a): `usage_contributing.rs` cần `own_parts`/`session_runs_totals` (phần turn_usage của af04b3760, chuyển 4b) → thêm bản tip rr vào `turn_usage.rs`; `extensions/binding.rs` gọi `schedules::record_provider` → re-export; `collab/deferred_live.rs` gọi `notifications::dispatcher::provider_of` → `pub(crate)`. Sửa `f166ef94e`, đã báo 4b |
| 25/12 05:54 | Mac `ppm396-f166ef94e-test3` (filter schema, gồm cả 7a nửa 2) | đang chạy, lane a; hạn trả Mac 23:15 UK |
| 25/12 06:08 | Mac `ppm396-f166ef94e-test3` (cargo test, filter schema, @f166ef94e: đợt 0–4, 6, 1b, 7a cả hai nửa) | **XANH**: biên dịch toàn bộ code test (4985 test), 48 test chạy, 48 pass, 0 fail (430 s). Từng filter có test: `storage::` 48, `keep_running_choices` 4, `keep_language_and_business_only` 7, `once::` 3. Gồm test DB Thăng (bản 10/13), DB 0.28.0, bản 11/12 Antigravity, bảng overnight. Trả Mac cho QL lúc 23:08 UK |


## Đợt 4b — commit 7a chuyển sang, luật 2 còn thiếu, Send all (nhánh `merge/ppm396-w4b`, gốc `022c12fb2`, chưa biên dịch Rust)

`55d5c4246..46a02d760` (15 commit). Cách giải như đợt 4: bên mình thắng phần không thuộc tính năng; dòng `Merge (ppm/396): …` trong commit ghi chỗ chọn bên.

### Phần 1 — commit 7a chuyển sang đợt 4

| Commit rr | Ở đây | Chọn / bỏ / lý do |
|---|---|---|
| bf9cb406f (ca test) | 55d5c4246 | Phần server đã có (`card_task_closure.rs`). Bỏ `skip` ca "done report whose task was closed" trong `card-withdraw-ui.test.tsx`; nhãn nút theo thẻ done bên mình: `OK (read)` |
| 61f653308 (nửa `assistant/`) | e993f1ac7 | `tasks_with_open_cards`; listener gặp `Lagged` thì bù mọi task có thẻ mở (trong closure `api::db`); `patch_payload` chạy trong transaction `Immediate`, báo chỉ khi commit được. Nửa `schedules/dispatch.rs` đã port ở 7a |
| 0a8fab9f4 | e643cc7c6 | Chỉ lấy test `next-message-suggestion-use-chat.test.tsx`; code bỏ (bên mình đã có ghost/chip của composer) |
| f9eab27d6 | 910f3cfde | `off_the_async_workers` (block_in_place trên runtime đa luồng) cho hai closure `settings`, `next_on` ở `telegram/bridge.rs` |
| af04b3760 (turn_usage theo provider) | e05b43da8, 351bef8c4 | `runs_totals`/`session_runs_totals`/`own_parts` + test `running_totals_are_decided_by_the_chats_provider`. 351bef8c4 làm khớp **đúng chữ** bản sửa biên dịch f166ef94e của trưởng nhóm (`turn_usage.rs`, `notifications::dispatcher` `pub(crate)`, `schedules` re-export `record_provider`); khác f166ef94e chỉ ở test thêm. Phần Overnight/learn/e2e đã vào ở 7a (3e463d01f); `record()`/work_stats đi với ppm/168 đợt 5 |
| 404bb4c31 (âm thanh trên thẻ) | a88c953e9 | Lấy server: `card_files` dùng `PREVIEW_MIME_TYPES` (giữ logic video mượt bên mình), `card_relay` giữ chữ ký `OnMediaSent` bên mình, `media.rs` Voice, `stage.rs` `sniff_audio`/`is_ogg_opus`, peer Telegram giả. Web giữ bên mình (`card-files.tsx`, `card-file-view.ts`); test web rr `card-file-view`, `card-files` bỏ |
| 3b875cfc2 | 1c3e63210 | Chỉ test p205 trong `card_forward.rs` (JSON thẻ checker viết thẳng, `ForwardEnv` test thêm `unnote`) + `card-choice-title-bubble.test.tsx` |
| f1a5f2790 | 93feb8c73 | Sạch (`CardContext.filed_by`; cả 4 literal trong `forward_blocks.rs` có `filed_by`) |
| e033cf35e, 2872e2f33 | **bỏ** | Đã có trên nhánh (b003950ac; test storage bên mình là bộ cha, có `without_verbatim_prefix`). 2872e2f33: đoạn `ppm-server/CLAUDE.md` và `upgrade-from-0.27.md` đã có; auto-merge nhân đôi một đoạn nên không giữ commit |
| 0a067106c | 4298e451c | `p8-assistant.mjs`: `noManagerOk`, `approvesOnlyOff`/`sameApprovesRefusal`, mỗi bên giữ lời từ chối riêng; `node --check` qua |
| bd6685cb5 | 76adb986c | Thay dòng deviations ppm/269 bằng bản rr (dòng ppm/203 không thêm) |
| 3d47def4b | — | Đã lấy ở đợt 4 (c63ef5c8b) |
| 106096f27 | **bỏ** | Baseline provider-lint phải sinh lại trên Mac: `PPM_PROVIDER_LINT_PRINT=1 cargo test provider_lint` |

### Phần 2 — luật 2: hàng setting Assistant (mức QL chốt)

| Setting | Key Assistant | Ghi qua | Mức | Test |
|---|---|---|---|---|
| Update channel | `general.update_channel` | `PUT /api/upgrade/channel` (chỉ route này của upgrade được nối vào router settings; `set_channel` thành `pub(crate)`) | Beta = **Card**, stable = Direct | `beta_asks_and_stable_does_not` |
| Learning | `learning.reflector`, `.auto_save`, `.auto_archive`, `.daily_usd`; `.scorecard`, `.effects`, `.daily_card`, `.archive_offers`, `.model` | `PUT /api/settings/learn` (merge `learn::routes()`) | Bật 3 công tắc đầu / tăng `daily_usd` = **Card**; tắt / giảm = Direct; còn lại Direct (model kiểm là id Claude) | `learning_asks_to_work_unattended_or_spend_more_and_never_to_stop` |
| Overnight theo dự án | `overnight.projects.<p>.{enabled, autonomy, max_items, max_children, weekly_cap, five_hour_stop, morning_reserve, plan_at, card_at, answer_by, start_at, wake_at, providers, dangerous.extra_commands, dangerous.extra_paths, dangerous.off}` | `PUT /api/overnight/projects/<p>/settings` (cả settings, đổi một trường; merge `overnight::routes()`) | Đọc được hết. Nâng (theo `overnight::settings::loosenings`) = **Card**; route rồi vẫn tự ra thẻ `raise.rs` chỉ người bấm Allow mới áp → `settings_set` trả `pending`, **không ghi lịch sử** (`settings_tools::apply_set_tracked` đọc `data.pending.cardId`). Hạ = Direct. No limits và tắt một nhóm nguy hiểm cần gõ tên dự án → từ chối kèm link; body có `confirm` bị chặn ở `settings_route` | `settings_overnight_tests.rs` (4 test, 11 trường hai chiều) |
| Rail, Tool calls in chat | `appearance.rail_classic`, `appearance.rail_placements`, `general.tool_calls_in_chat` | `PUT /api/settings/ui-prefs` (thêm `railClassic`, `railPlacements`, `shellCommandStyle` vào `UI_PREF_WRITES`) | Direct | `the_rail_and_tool_call_look_are_direct_and_write_their_own_key`; kiểu giá trị mới `Spec::PlaceMap` (id → rail/more/hidden) có test ở `settings_catalog` |
| Model giọng đọc | `settings_install` component `tts` + `option: <model>`, hoặc `tts:<model>` | `POST /api/speech/tts/install` (`acceptLicense: true` chỉ gửi sau khi người dùng bấm thẻ) / `uninstall` | Cài = **Card** (như mọi install; gỡ cũng Card như các component khác). Thẻ cài có license: tên + link, hạn chế dùng, NOTICE, điều cần biết | `settings_install_voice_reply.rs` (2 test) + test chung `settings_install_tools` |
| autostart | — | — | **Chưa làm**: Rust không có route/pane Settings nào cho autostart (chỉ CLI `ppm autostart`); bật từ server đăng ký service hệ thống (launchd/systemd/Task Scheduler) và có thể khởi một PPM thứ hai. Cần trưởng nhóm/QL chốt thiết kế route trước |

Tool schema `settings-tools.json` thêm `tts` (2 enum); contract `p8-assistant-tools-settings-install.mjs` thêm `tts` vào danh sách installs. Web `settings-install-progress.tsx` đọc tiến độ `tts` từ `/api/speech/tts/status`.

### Phần 3 — Send all
`cardTakesAnswer`: thẻ Overnight khi có lựa chọn hiện ở đây; thẻ khác khi `cardHasManager`. Bộ thẻ toàn thẻ không có chat quản lý không còn nút Send all/gợi ý phím. Test: `decision-set-takes-answer.test.ts` (ca không manager), `decision-set-no-manager.test.tsx` (Send all ẩn, hiện lại khi có thẻ có manager). Fixture decision set: `card-clarity`, `card-reply-result-controls`, `multi-select-card`, `reply-to-answered-card` đều có `sessionId`; `confirm-keys`, `reply-field-pictures` không dùng `DecisionSet`.

### Kiểm TS (HIEN-PC 25/12, commit trống 12 GB, không tsc khác)
- 9 file (decision-set ×2, card-withdraw-ui, next-message-suggestion-use-chat, card-choice-title-bubble, card-clarity, card-reply-result-controls, multi-select-card, reply-to-answered-card): **68 pass, 0 fail**. `tsc` không chạy (đổi TS chỉ là thân một hàm và một nhánh `if`).

### Rủi ro biên dịch Rust (ưu tiên chỗ dễ lỗi)
1. `assistant/settings_overnight.rs` (mới) + `settings_overnight_tests.rs`: closure `.when(move |b, a| loosens(field, b, a))`, `.validates(|_, after, before| …format!("… {TYPED}"))`; `crate::overnight::{settings, store}` (`load_settings`, `ensure_schema` trong test); `pointer_mut`.
2. `settings_entries.rs`: `validates` thành `pub(super)`; `all_settings` gọi `settings_learn_and_update_channel::rows`, `settings_overnight::overnight_rows`; `assistant/mod.rs` khai 2 mod.
3. `settings_catalog.rs` `Spec::PlaceMap` (match ở `check_value`, `format_value`, `settings_tools::allowed`) — match nào khác trên `Spec` sẽ báo thiếu nhánh.
4. `settings_route.rs`: `.merge(crate::learn::routes())`, `.merge(crate::overnight::routes())`, `.route(CHANNEL_ROUTE, put(crate::ops::upgrade::set_channel))` (trùng route → axum panic lúc chạy, không lúc biên dịch: chạy `settings_route::tests` + một test `in_process`).
5. `settings_tools.rs` nhánh `pending` (biến `done` move sau `applied(&done)`).
6. `settings_install_tools.rs` + `settings_install_voice_reply.rs` (`#[path]` mod con, dùng `InstallOption`/`ComponentStatus`/`RunningProgress`/`mb`/`exact_fact` riêng của cha; `const` trong pattern `voice_reply::COMPONENT`; `let args = &voice_reply::split(args)`).
7. Phần 1: `card_task_closure` `?` trong closure `api::db` khi Lagged; `startup.rs` `patch_payload` transaction trên `storage::Db`; `telegram/bridge.rs` `off_the_async_workers`; `card_files`/`card_relay`/`media.rs`/`stage.rs` âm thanh (`send_voice` 6 tham số); `card_forward` test `ForwardEnv` thêm `unnote`.
Test Rust nên chạy: `assistant::settings_` (catalog, misc, learn_and_update_channel, overnight, route, install_tools, tools), `assistant::card_task_closure`, `assistant::card_forward`, `assistant::telegram::bridge`, `basic::turn_usage`, `assistant::card_files`, `learn::settings`, `overnight::`.

| 25/12 06:13 | Gộp đợt 4b (`merge/ppm396-w4b` @d85aa12fa) | merge --no-ff; chỉ merge log xung đột (hợp). turn_usage/dispatcher/schedules của 4b trùng chữ với sửa f166ef94e nên gộp sạch |

Còn mở sau 4b (hỏi QL 25/12 06:13):
- **autostart** cho Assistant chưa làm: Rust không có route/pane Settings cho autostart (chỉ CLI); bật từ server sẽ đăng ký service hệ thống và có thể khởi PPM thứ hai → cần chốt thiết kế route trước.
- Nâng cài đặt Qua đêm từ Assistant hiện cần **2 lần bấm** (thẻ Assistant rồi thẻ `raise.rs`). Giữ, hay chỉ để thẻ `raise.rs`?

QL chốt 25/12 06:12 (giao đợt 4c, chat 453379c1, nhánh `merge/ppm396-w4c` gốc d7b9e60ff):
1. Nâng Qua đêm từ Assistant: chỉ một thẻ (`raise.rs`); hàng Assistant Direct cho phần nâng, với điều kiện thẻ ghi dự án + giá trị cũ → mới, test chứng minh mọi đường nâng đều dừng ở thẻ, hạ vẫn Direct.
2. Autostart: không làm ở 0.28.1; deviation "autostart chỉ qua CLI"; Assistant chỉ đọc trạng thái nếu rẻ, không đổi. Việc sau: route Settings riêng.

## Đợt 4c — Overnight một thẻ, autostart chỉ đọc (nhánh `merge/ppm396-w4c`, gốc `d7b9e60ff`, chưa biên dịch Rust)

`cad676027`, `68318286d` (+ commit merge log này). QL chốt 25/12 06:12. Thay hàng Overnight và hàng autostart của đợt 4b.

### Nâng Overnight từ Assistant: chỉ một thẻ, thẻ `raise.rs`
- Hàng `overnight.projects.<p>.*` đều **Direct** (bỏ `.when`/`.reason`); thêm ghi chú: nâng không làm ở đây, Overnight ra thẻ riêng. `settings_set` gửi thẳng tới route; route giữ nguyên settings, tạo thẻ `raise.rs`, trả `pending` → `settings_set` trả `pending`, không ghi lịch sử (không có Undo cho thay đổi chưa xảy ra). Trong một lần gọi nhiều thay đổi, phần sau thay đổi `pending` không được gửi và note nói vậy.
- (a) Thẻ `raise.rs` (`overnight::settings::loosenings`): tiêu đề và thân ghi dự án; mỗi trường được nâng một dòng **cũ → mới**: `Overnight for this project: Off → On.`, `Level [Off] → [Manager decides]`, `Budget: 25% → 60% of the week.`, `Stop at this share of the 5-hour window: 90% → 95%.`, `Morning reserve: 20% → 5%.`, `Items a night: 3 → 5.`, `Chats per item: 2 → 3.`, `Providers: claude → claude, codex.`, `The night: 23:30–07:30 → 22:30–07:45.`, `Dangerous category "…": waits for the morning → night chats may do it without asking.`, `No longer on the dangerous list: …` (giữ chữ cũ, test sẵn có dựa vào). Test `each_raised_field_is_named_with_its_old_and_new_value`.
- (b) `settings_overnight_raise_tests.rs` (server thật, `plan_set` → `apply_set` → `settings_route::in_process`): 11 kiểu nâng (enabled, autonomy, max_items, max_children, weekly_cap, five_hour_stop, morning_reserve, start_at, wake_at, bỏ lệnh / đường dẫn khỏi danh sách nguy hiểm) đều `pending`, đúng một thẻ mới đang mở, thẻ ghi dự án và dòng cũ → mới, settings không đổi, không có dòng lịch sử, plan không có thẻ Assistant. Không lọt: body có `confirm` (403 ở `settings_route`), `levelSet` tự xưng là người dùng (vẫn thẻ), POST/PATCH route Overnight, bấm thẻ qua `/api/assistant/cards/{id}/choose`, dừng đêm: đều 403, thẻ vẫn chờ.
- No limits và tắt một nhóm nguy hiểm: vẫn phải gõ tên dự án trong Settings → bị từ chối ngay ở `plan_set` (trước khi có thẻ), kèm link. Providers: chỉ `claude` tồn tại, thêm provider khác bị route từ chối (`providers must be claude`), không thẻ. Đây là 3 loại "nâng" **không** thành `pending` mà bị từ chối hẳn: mạnh hơn yêu cầu, không ghi gì.
- (c) Hạ: weekly_cap, max_items, wake_at, morning_reserve tăng, bật lại nhóm nguy hiểm, thêm lệnh nguy hiểm → `changed` ngay, có dòng lịch sử, không thẻ (`lowering_is_saved_at_once_with_its_history_row_and_no_card`).

### Autostart: không làm đường đổi cho 0.28.1
- `docs/deviations.md`: dòng "Auto-start from the PPM Assistant": chỉ qua CLI.
- Đọc rẻ và an toàn được → thêm hàng **chỉ đọc** `general.autostart` (`settings_autostart.rs`): bật khi `autostart.json` của PPM ghi enabled **và** file plist / systemd user unit / launcher Task Scheduler có mặt. Chỉ đọc 2 file, không gọi `launchctl`/`systemctl`/`schtasks`, nên nghĩa là "đã đăng ký", không phải "đang chạy". `never` từ chối mọi giá trị (set và undo), chỉ lệnh `ppm autostart enable|disable`. Không có route nào. Test `registered_needs_both_ppms_record_and_the_unit_file`, `the_row_reads_and_never_writes`.

### Kiểm
- Không đổi TS → không chạy test TS.

### Rủi ro biên dịch Rust
1. `settings_overnight.rs`: bỏ `loosens` và import `loosenings, Settings`; `.noted(RAISE_NOTE)`.
2. `settings_overnight_raise_tests.rs` (mới, `#[path]` mod con): `crate::test_server`, `storage::open_db_file(&s.home, &s.db_file, Some(s.db_id))`, `store::save_settings(.., Actor::Person, true, "user", None, 0)`, `ToolContext`, gọi `CallRoute` trực tiếp với method `&'static str`, `RouteResult` (Debug).
3. `overnight/settings.rs` `loosenings` viết lại (f64 in `25%`); test mới dùng `Dangerous`, `Category` qua `use super::*`.
4. `settings_tools.rs`: vòng `for (at, p) in plan.planned.iter().enumerate()`.
5. `settings_autostart.rs` (mới): `crate::supervisor::autostart::{load_metadata, get_plist_path, get_service_path, get_launcher_path, get_vbs_path, metadata_path, user_home_dir, AutoStartPlatform}`; closure `never` không bắt biến (fn pointer); test ghi `autostart.json` theo `AutoStartMetadata`/`AutoStartConfig`.
Test Rust nên chạy: `assistant::settings_overnight` (cả `raise_tests`), `assistant::settings_autostart`, `overnight::settings`, `overnight::route_tests`, `overnight::e2e_tests`, `assistant::settings_entries`.

| 25/12 06:20 | Gộp đợt 4c (`merge/ppm396-w4c` @9cee99e7e) | merge --no-ff; chỉ merge log xung đột (hợp). Overnight một thẻ `raise.rs` (11 kiểu nâng → pending + thẻ ghi cũ → mới; mọi đường lọt bị chặn; hạ Direct). Chặt hơn brief ở 3 kiểu: No limits, tắt nhóm nguy hiểm (vẫn bắt gõ tên dự án trong Settings) và thêm provider (route chỉ nhận claude) bị từ chối hẳn. Autostart: hàng chỉ đọc `general.autostart` ("đã đăng ký", đọc 2 file), mọi lệnh đổi bị từ chối kèm `ppm autostart`; deviation đã ghi |

QL 25/12 06:20: giữ như hiện tại: No limits / tắt nhóm nguy hiểm từ Assistant bị từ chối hẳn (vẫn gõ tên dự án trong Settings); thêm provider ngoài claude bị từ chối.



## Đợt 5 — Lõi chat (nhánh `merge/ppm396-w5`, gốc `0afb01a3f`, chưa biên dịch Rust) — **phần 1** (trừ heavy_gate, trừ ppm/285 + ppm/297)

`6698d4568..HEAD` (64 commit: cherry-pick `-x` hoặc "ported from commit" cho phần chuyển tay). Danh sách xét: 95 dòng đợt 5 + 5 commit memory-guard và 2324a31a4 từ đợt 4 + 5 commit đợt 7a chuyển sang (dec457467, f03295384, 460638a23, 123981a02, 00435e109). Commit có giải xung đột mang đoạn `Merge (ppm/396): …` trong thông điệp.

### Đã xử lý ở đợt khác (không cherry-pick lại)
- Đợt 1b: 8bed33058, ad6465b1a, 37811891f, 6b143e1c6, a26af1d4a, 42901ad5e, 851751a1e, b57a79d9c, 541cf2b54, f35c355f9 (ppm/289, 319); 34881b1f2, 1d0aa24a2, 0080e9806 (ppm/188, `command-title.ts` trùng tip rr); 1dda501e3 (ppm/228, thay bằng "Tool calls in chat").
- Đợt 4: 802adbb86, c7ae2d7f9 (đổi đợt sang 4).
- Đợt 7a: 8b4345abe, a17802c56 (scorecard ppm/168, nửa còn lại của 4ad240a80 — chỉ đúng khi gộp cùng đợt 7a).

### Bảng commit

| rr | nhãn | chọn | ở đây | ghi chú |
|---|---|---|---|---|
| 25836b3a5 |  | bỏ | — | bên mình đã có (ppm/237 retry_prompt + cut_turn) |
| 2fe5c9e77 |  | bỏ | — | bên mình đã có (ANTIGRAVITY_RULE_DIRS + test) |
| 4692a6f5b |  | bỏ | — | bên mình đã có group T (69eecb641: live_mode.rs, set_permission_mode, takes_effect, mode_change origin, web picker) — live_mode bên mình làm gốc (QL) |
| f30cbc390 |  | bỏ | — | bên mình đã có (socket_smart_tests: hook hard-limit cài mọi mode, đứng ngoài theo mode; 5 hook) |
| 0c3af8f44 |  | chuyển tay | 6698d4568 | (user_stop, next_turn sau Stop); phần parked CLI riêng rr |
| 2dc1878da |  | chuyển tay | 8c1a74c4f | (picker _exceptSocket); ModeAnnounce không lấy |
| 6d7cfb117 |  | bỏ | — | hàm background_end_detail không có bên mình (đã thay bằng background_wake::task_end_of, không cắt 80 đơn vị) |
| 2544f739b | ppm/119 | lấy | dcf0260f3 | (agent.rs giữ acquire_slot bên mình; baseline giữ bên mình bỏ 4 dòng proxy/agent.rs) |
| dae410aae | ppm/119 | lấy | 0901963fe | sạch |
| 8c210731e | ppm/92 | lấy | e9e89b3e2 | sạch (agy_store mới) |
| 0986ff897 | ppm/69 | lấy một phần | 83e8e36c0 | (prompt_cache bên mình; lấy connecting+beat, turnBindings, queue rỗng trong greeting; bỏ LastTurn/Extra/background_end_detail) |
| 985cf7a2b | ppm/128 | lấy | 097e3bd8a | sạch |
| a16b7b809 | ppm/129 | lấy | cd4b682df | (deviations: dòng agy store lấy bản mới) |
| 7313bdb1d | ppm/139 | lấy | a15501af0 | sạch |
| 2947cb7b2 | ppm/140 | lấy | 22d341ffa | (SessionToolGate bên mình bỏ lọc agy; broker card_wait_ms + CardEnd) |
| 535246774 | ppm/142 | lấy | 14e349723 | (mod agy_vault_tests; test_fakes::write_fake) + 5251eced6 sửa helper test proxy |
| dec457467 | ppm/69 | lấy | 3ce01ef34 | (unrelated = hợp) |
| f03295384 | ppm/69 | lấy | 7c671923c |  |
| fc71e15ed |  | lấy | b07cba7c6 | (chỉ test; code đã có) |
| 6cd1b59a3 | ppm/160 | lấy | 3147c1acd | sạch |
| 804e0cfc4 | ppm/168 | lấy | 732c7e1c1 | sạch (đợt 1 bỏ vì chỉ nhắc ppm/154, giờ lấy) |
| 4ad240a80 | ppm/168 | lấy | 6057521eb | (record bên mình: lấy phần lượt sau insert; test đổi chữ ký TurnFacts; sửa luôn test 804e0cfc4) |
| 8251b10d4 | ppm/168 | lấy | d72f11b0c | sạch |
| 672897c90 | ppm/168 | lấy | d2b0d864c | (record bên mình + holds_running_totals; test scorecard TurnFacts) |
| 460638a23 | ppm/169 | lấy một phần | d6fb11d50 | (claude_usage bên mình — claude_fable thắng; lấy weekly_bucket, đếm ngược weeklyScoped ở chat/usage, nút model trong biểu đồ) |
| 123981a02 | ppm/169 | lấy | dc6fee3ec | sạch |
| db347d2e7 | ppm/181 | lấy | 0dee2e1ac | (message-bubble/rows: cộng turnRunning, LateResults 1b + props bookmark) |
| 88fa23711 | ppm/181 | lấy | 7976e83fa | (message-rows giữ LateResults/silent 1b) |
| 727794718 | ppm/186 | lấy | 20c7a3275 | (status bên mình + chuẩn hoá caller ACP; bỏ test open_for_user) |
| 67db1d3ba | ppm/186 | lấy | 03ff09fda | sạch |
| 34881b1f2 | ppm/188 | bỏ | — | đã xử lý ở đợt 1b (command-title.ts trùng tip rr; bash-block/tool-row đã xoá) |
| 1d0aa24a2 | ppm/188 | bỏ | — | đã xử lý ở đợt 1b (command-title.ts trùng tip rr; bash-block/tool-row đã xoá) |
| 0080e9806 | ppm/188 | bỏ | — | đã xử lý ở đợt 1b (command-title.ts trùng tip rr; bash-block/tool-row đã xoá) |
| dc6131976 | ppm/189 | bỏ | — | test cần fixture live_mode_tests của rr (không có bên mình) |
| 815577d78 | ppm/189 | chuyển tay | 9619a98fe | (warm trước idle) |
| 4a9799ac2 | ppm/200 | lấy | 821419e3e | (giữ cap stop + followup_ids ppm/371; open_cli_turn; answer_mark) |
| 18e0663c8 | ppm/200 | bỏ | — | (hỏi trưởng nhóm) cửa sổ 2 s "CLI còn nợ trả lời nền": cùng lỗi bên mình đã sửa bằng ppm/371 background_wake (PPM nhắc chat khi CLI không tự trả lời); rr đổi đường park của vòng frame + held_done, chồng lên cap stop/ppm/371 — rủi ro cao chưa biên dịch |
| 3d152a816 | ppm/200 | bỏ | — | theo 18e0663c8 (test held_done) |
| 88d751dba | ppm/200 | bỏ | — | theo 18e0663c8 (test nợ khi tin đến) |
| 10fc337a2 | ppm/204 | lấy | 1d636d3a8 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 0f319ce85 | ppm/204 | lấy | f2a7739f5 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 5cafd6f73 | ppm/204 | lấy | 35b96c71a | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 730d4f8f8 | ppm/204 | lấy | 9b935dfc5 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 9bbb8e6fa | ppm/204 | lấy | c17d60385 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 81d0ade1a | ppm/209 | lấy | ddc8fc0ae | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| dd4b451b2 | ppm/204 | lấy | 661297dbc | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| da52caa7c | ppm/209 | lấy | 1e8cb39c6 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 6bab31bbb | ppm/204 | lấy | e729d12fd | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| 1d13de55a |  | lấy | 659c7f017 | (web ppm/204/209; xung đột nhỏ: import takePlace, prop actionsLocked, dòng deviations ppm/209) |
| f5f6052a2 |  | bỏ | — | rỗng (bên mình đã có) |
| 4c37a2d02 |  | bỏ | — | bên mình đã có live_home_guard.rs (đợt 4: add/add, bên mình thắng; đủ token door, pid dùng lại, chờ server đang tắt) |
| 70ed407d6 |  | bỏ | — | như trên |
| 9e53dd477 |  | bỏ | — | bên mình đã có (cùng gốc 4d5cf2ce7; chỉ khác helper test) |
| 806c4cb9f |  | bỏ | — | bên mình đã có (gốc 864a6530c ở nhánh mình) |
| 198f9ebb7 |  | lấy | 0414c01c5 | sạch |
| 1dda501e3 | ppm/228 | bỏ | — | đã xử lý ở đợt 1b (ppm/289/313 thay setting Bash card bằng 'Tool calls in chat'; bash-block.tsx đã xoá) |
| 07c366611 | ppm/244 | lấy | 4fb5e54fe | (khung code-block 1b; truyền projectName) |
| 84073cf8f | ppm/247 | lấy | 758a213a1 | (giữ clear_provider_stop + thêm forget_turn_stop; plog turn_started) |
| db2225f3d | ppm/247 | lấy | 6447b257d | (không owed/held_done; test fixture bên mình + 3 ca ppm/247) |
| 4a825055e | ppm/247 | lấy | 83cd8a78f | sạch |
| c31379061 | ppm/255 | lấy | 09a5aa754 | (answer_gate::called_tool = tip rr; test codex_mcp = tip; giữ test đợt 4 codex_calls_are_read_by_their_own_names) |
| b93be5e64 | ppm/255 | lấy | e38928d65 | (dòng deviations ppm/255 thêm) |
| 987f75904 | ppm/206 | lấy | a55a13ae5 | (bỏ phần owed/held_done; giữ AUTOCOMPACT bên mình) |
| 651c40d99 | ppm/253 | lấy | ef1b24871 | (ANTIGRAVITY_RULE_DIRS bên mình; chỉ thêm mod budget_tests; bỏ delegated/reply_language tests) |
| c454cd84d | ppm/190 | chuyển tay | 8c0b442ca | (antigravity_turn_mode + test đơn vị; test e2e rr cần fixture live_mode_tests) |
| 6b0de4d73 | ppm/190 | chuyển tay | 1bcd8fb5a | (warm trước claude_done) |
| 99177d1b0 | ppm/253 | lấy | 938571b39 | sạch |
| 6ca14946c | ppm/203 | lấy | a746200f2 | (ca ppm/203: ended=false khi mở lượt tin chờ; trace_run_ended; bỏ dòng deviations OWED) |
| e37e8a5be | ppm/203 | lấy | 6fb3c2b6b | (QL #9: ca ppm/203 ghép vào rebuild bên mình; sửa thứ tự retry_prompt/notification_turn; test rr trừ 19 test owed) |
| 2324a31a4 | ppm/282 | lấy | 86d37e879 | (UserBubble: hook useMemo trước, peer rồi aiMessages) |
| f4db8134a | ppm/288 | chuyển tay | 2c76fba6f | (nửa Bypass thật đã có 567fe0c40; thêm hard limit luôn hỏi ở Design + 4 test) |
| 70a9a2407 | ppm/287 | lấy | 8c4765c6a | (strip_ansi của background_wake; giữ prompt_files, cancel_confirmed) |
| 330b1eaaf | ppm/288 | lấy | 71c20b7b7 | (dòng deviations Design hard limit — port f4db8134a chưa có dòng này) |
| 4603251ed | ppm/291 | lấy | c9b4c0bd8 | (excludeTurns; mở lại bằng selected_cli bên mình) |
| efaf4cd00 | ppm/295 | chuyển tay | 17f2af5b7 | (want_mode/judged_mode/mode_for_call trên Preview; 2 test) |
| a441e877b | ppm/295 | chuyển tay | 358f1df29 | (store_steered_mode, store_mode ghi state trước, rebuild cli_started) |
| cc1721043 | ppm/295 | lấy | 82ea15e90 | sạch |
| 4cebe5640 | ppm/300 | lấy | e1afed394 | sạch |
| 3989dc2d1 | ppm/300 | lấy | b7541ce39 |  |
| 77be172ed | ppm/292 | lấy | 12c051c78 | (fork Codex bằng chép rollout; bỏ test thread/fork+rollback bên mình vì Codex 0.177 bỏ rollback) |
| 69ec680be | ppm/304 | lấy | 4cf76f93b | (bỏ phần live_mode_tests; test_fakes) |
| dc3090d77 | ppm/303 | bỏ | — | (hỏi trưởng nhóm) Design Codex Smart bỏ qua luật đã nhớ 'như Claude' — bên mình Claude Design TÔN TRỌNG luật đã nhớ (567fe0c40, test design_policy_honors_remembered_approvals...), lấy sẽ lệch hai provider |
| 2c0e4971c | ppm/303 | bỏ | — | theo dc3090d77 (test) |

| 591fe9055, 34120f517, 9521aaaad, a8bd6b479, f03507c83 | ppm/157 | **để phần 2** | — | đều sửa `memory_guard/heavy_gate.rs`; chờ ppm467 gộp (QL #2) |
| 3f3af00a4, 931c3cb2c | ppm/285 | **chưa làm** | — | xem "Còn lại" |
| 496102a89, 9dcaeb92c, ea619307b | ppm/297 | **chưa làm** | — | xem "Còn lại" |
| 00435e109 | nhóm T | **chưa làm** | — | contract p2-chat-mode so với bản TS chuyển mode CLI đang chạy; làm cùng ppm/297 |

### Hàng đợi tin nhắn khi CLI bị thay (QL #9) — các ca ppm/203 đã thêm
Gốc bên mình giữ nguyên (danh sách chờ lưu đĩa, ghi chú khi khởi động lại, từ chối sửa tin cũ `edit_refused`, `queue_edit_start`). Ca của Thăng thêm vào (`6fb3c2b6b`, `a746200f2`, test trong `socket_own_turn_tests.rs`):
| Ca | Test |
|---|---|
| Tin gõ trong lượt CLI tự mở được đọc sau 401 | `a_message_typed_during_the_clis_own_turn_is_read_after_a_401` |
| Tin CLI chưa bắt đầu khi 401 đến được đọc sau | `a_message_the_cli_had_not_begun_when_a_401_came_is_read_after_it` |
| Tin bắt đầu sau lượt riêng của CLI được gửi lại sau 401 | `a_message_begun_after_the_clis_own_turn_is_sent_again_after_a_401` |
| Mọi tin sau một lượt im lặng: đọc một lần, đúng thứ tự | `every_message_behind_a_silent_turn_is_read_once_and_in_order_after_a_401` |
| Tin CLI bị từ chối đã bắt đầu mà không ai nghe vẫn được trả lời | `a_message_the_refused_cli_began_unheard_is_still_answered` |
| Tin CLI gộp làm một (đã trả lời / bị từ chối / bị cắt) không gửi lại lần hai | `messages_the_refused_cli_took_as_one_are_not_sent_a_second_time` |
| CLI đang chờ hết lỗi server không chạy tin phía sau | `a_cli_waiting_out_a_server_error_does_not_run_the_message_behind_the_turn` |
| Qua SDK host, tin gửi lại giữ id lượt đã báo | `messages_sent_again_through_the_host_keep_the_ids_their_turns_are_announced_with` |
| Tin đã lấy lại trước 401 không bị gửi | `a_message_taken_back_before_a_401_is_not_sent` |
| Lượt đã nudge bị từ chối lần nữa thì nudge lại | `a_nudged_turn_refused_again_is_nudged_again` |
| Lượt của tin chờ được đánh dấu chạy từ đầu (`ended=false`) | (6ca14946c; contract account-retry) |
Sửa kèm (lỗi có sẵn bên mình): `retry_prompt` đọc `notification_turn` **sau** khi đã đặt về false, nên lượt CLI tự mở bị gửi lại prompt cũ (ppm/237 không có tác dụng); giờ đọc trước, tính cả `background_followup_active`.

### live_mode / prompt_cache (bên mình gốc) — ca của Thăng đã thêm
| Ca rr | Ở đây |
|---|---|
| Stop sau khi đã gửi interrupt đổi mode: không interrupt lần hai; đổi mode sau Stop thuộc tin sau (0c3af8f44) | `CodexModeState::user_stop` + 3 test đơn vị |
| Picker không báo lại tab của chính nó (2dc1878da) | `pick_mode(.., except_socket)` + test |
| Codex/Claude `warm` trước khi báo idle (815577d78, 6b0de4d73) | sửa thứ tự; test rr cần fixture `live_mode_tests` (không có) |
| Antigravity: lượt không nêu mode chạy theo mode của chat (c454cd84d) | `antigravity_turn_mode` + test |
| Hạ quyền có hiệu lực ngay khi chọn, kể cả CLI từ chối; mọi hook của một call cùng một mode (efaf4cd00) | `Preview::want_mode/judged_mode/mode_for_call` + 2 test |
| Tin đẩy vào CLI không ghi đè mode chọn sau (a441e877b) | `store_steered_mode`, `cli_started` khi dựng lại CLI |
| Design: hard limit luôn hỏi ở Bypass (f4db8134a) | `smart::bypass_stops_at_limits` + 4 test (nửa "Bypass thật" bên mình đã có, 567fe0c40) |
| connecting + nhịp 5 s, `turnBindings`, `queue` trong greeting (0986ff897) | `connect_heartbeat.rs`, `add_entry_facts`; `prompt_cache` giữ bên mình |
Test cửa Antigravity/can_use_tool lô D (câu hỏi đợt 4): **chưa viết** — chung fixture agy với ppm/297, làm cùng phần còn lại.

### `chat/model_change.rs` nhận model CLI báo (việc chuyển từ đợt 3)
**Chưa làm** trong phần 1 (để cùng phần còn lại).

### Đợt 5 — luật 1 (thẻ)
Không tool MCP mới. Tên tool Codex MCP đổi từ `MCP` sang `<server>:<tool>` (c31379061): `ppm-tool-card-coverage` (nhánh Rust) **347 pass**; `codex-mcp-result`, `tool-card-mcp-output`, `claude-look-mcp-output` xanh.

### Đợt 5 — luật 2 (Assistant)
| Tính năng / setting | Assistant | Mức |
|---|---|---|
| Hard limit luôn hỏi ở Design Bypass (ppm/288) | Không phải setting (luật cố định theo thẻ 9a62b3e2) | — |
| Agent proxy cho cursor/antigravity (ppm/119) | Không setting mới | — |
| Vault tools cho Antigravity (ppm/140) | Công tắc `ai.ppm_tools.vault_*` sẵn có, giờ áp cả Antigravity | Bật = Card, tắt = Direct (sẵn có) |
| Biểu đồ dùng theo model (ppm/169), bookmark (ppm/181), tìm trong chat (ppm/204), Edit/Fork mờ (ppm/209) | Không setting | — |

### Kiểm TS (HIEN-PC 25/12 ~06:30, commit trống 17 GB, không tsc khác)
- `bun install --frozen-lockfile` (qua `ak host gate`, C: 21 GB).
- `tsc --noEmit -p tsconfig.json` (heap 4096): **0 lỗi**.
- 17 file test (16 web + `scripts/sdk-host/warnings.test.ts`): **471 pass, 0 fail**.

### Rủi ro biên dịch (phần 1; ưu tiên chỗ dễ lỗi)
1. `chat/socket.rs` rebuild sau 401 (`6fb3c2b6b`): `steered: VecDeque<super::steered::Steered>`, `retry` thành `let mut retry`, dùng `RetryPrompt::{Again,Nudge,Nothing}`, `take_backs.into_values()`, `steered.drain(..gone.taken)`, `conn.cancel()` + `claude_host::wait_for_close`; `queue_edit_start` dùng `sent_as`.
2. `chat/socket.rs` `Preview` mới: `wanted_mode`, `call_modes: VecDeque<(String,&'static str)>`, `cli_started`, `want_mode`, `judged_mode`, `mode_for_call`, `refresh_cli_bypass`; nhánh `control_request` che `mode`/`design_policy` (đã bỏ `design_policy` ngoài vòng); `mode_switchable`.
3. `chat/socket.rs` ppm/200-247: `open_cli_turn(&mut self) -> (String, Option<..>)`, `before_own_turn`, `forget_stop`, `forget_turn_stop`; `image_removed` (987f75904).
4. `basic/turn_usage.rs`: `record` lấy phần lượt sau `insert` (`session_totals` → `(Option<String>, bool, Totals)`, `holds_running_totals`, `own_parts`, `turn_parts` thành `#[cfg(test)]`); test `totals_result`, `cold_facts`.
5. `claude.rs` (70a9a2407): `Proc::Cli { child, stderr, pid, tree }`, `StderrTail`, `UpdateHint`; `cancel_confirmed` khớp `..`; `chat::background_wake::strip_ansi`; `crate::ops::upgrade::compare_semver`, `crate::codex::cli::version`.
6. `vault/broker.rs`: `card_wait_ms` + `collab::capped_wait`, `CardEnd::Expired` ở nhánh `caller_deadline`. `specs/mcp.rs`: `SessionToolGate` bỏ field `antigravity`.
7. `chat/smart.rs`: `bypass_stops_at_limits(Option<&Connection>, bool)`, `limits_in_bypass(server, design)` — 3 chỗ gọi trong socket; `open_known(..).ok().as_deref()` cần `Db: Deref<Target=Connection>`.
8. `accounts/claude_usage.rs::weekly_bucket` (mới) gọi từ `chat/usage.rs`.
9. `basic/chat_fork.rs` (77be172ed) viết lại (fork Codex = chép rollout): `platform::open_regular_nofollow`, `protected::Protected::refuses`, `redact_jsonl_file`.
10. `chat/socket.rs` `add_entry_facts`, `turn_bindings`, `MAX_TURN_BINDINGS`, `connect_heartbeat::Heartbeat` (biến `connecting` trong `execute_with_cli`).
11. Test mới cần chạy: `chat::socket::own_turn_tests`, `mode_tests`, `phase_tests`, `agy_vault_tests`, `codex_vault_tests`, `codex_resume_tests`, `restart_cut_tests`, `image_removed_tests`, `smart_tests` (4 test Design), `live_mode::tests`, `basic::turn_usage`, `tab_tools::work_stats`, `learn::scorecard`, `shared_context::budget_tests`, `basic::chat_fork`, `vault::agy_store`, `vault::redactor`, `vault::broker`, `proxy::agent`, `collab::agy_caller_tests`, `specs::mcp`, `chat::usage`, `accounts::claude_usage`, `chat::remembered_approvals`, `chat::codex_events`, `chat::codex_history`, `next_step::`, `chat::shared_context`, `chat::socket::a_rename_reaches_the_title_a_live_chat_greets_with`, `claude::`, `claude_host::`.
12. `provider_lint` baseline: 4 dòng `proxy/agent.rs` đã bỏ; sinh lại trên Mac (cùng việc của đợt 4).

### Còn lại của đợt 5
1. **ppm/285** (3f3af00a4, 931c3cb2c): lượt CLI kept tự mở khi session Claude Code khác gửi tin — chạy trên CLI đó; origin không còn là của người dùng. rr dựng trên `Parked { live, account, origin, own_turn }`, `Idle::OwnTurn`, `Connection::unread`; xung đột 16 chỗ trong `socket.rs` + `claude_warm.rs` (bên mình có `call_facts`, `task_notification` giữa lượt ppm/371).
2. **ppm/297** (496102a89, 9dcaeb92c, ea619307b) + 00435e109: mode chọn giữ cho tin chờ và lượt Antigravity đang chạy (đếm pick, tin nhớ pick cuối nó đi sau). Dựng trên ppm/285, 465 dòng `socket.rs`.
3. Test cửa Antigravity/can_use_tool lô D; `model_change.rs` nhận model CLI báo.
4. **Phần 2**: heavy_gate (5 commit ppm/157) sau khi ppm467 gộp.

### Câu hỏi còn mở (đợt 5)
1. **18e0663c8 (ppm/200, CLI "còn nợ" trả lời nền 2 s)** + 3d152a816, 88d751dba: bỏ vì bên mình đã sửa cùng lỗi bằng `background_wake` (ppm/371: PPM nhắc chat khi CLI không tự trả lời) và rr đổi đường park của vòng frame. Giữ quyết định bỏ, hay muốn cả hai cơ chế?
2. **dc3090d77 (ppm/303)**: Design Codex ở Smart bỏ qua luật đã nhớ "như Claude"; bên mình Claude Design **tôn trọng** luật đã nhớ (567fe0c40, test `design_policy_honors_remembered_approvals_across_pre_tool_use_and_can_use_tool`). Đang bỏ để hai provider như nhau. Đồng ý?

| 25/12 06:45 | Gộp đợt 5 phần 1 (`merge/ppm396-w5` @2794b72ed) | merge --no-ff; xung đột: deviations + merge log (hợp); `basic/turn_usage.rs`: hai thế hệ rr cùng tên `own_parts` — nhánh gộp có bản tip rr (theo provider của chat: `runs_totals`, `session_runs_totals`, `own_parts(running, rows)`, dùng ở `usage_contributing.rs`), đợt 5 mang bản cũ hơn (theo model từng dòng). Giữ cả hai để biên dịch được: bản cũ đổi tên `own_parts_flagged` (dùng ở `record`, `turns_of`, `session_turn_parts`). **Việc cho đợt 5 phần 2:** thống nhất về luật theo provider (bản tip rr), bỏ `holds_running_totals`/`own_parts_flagged`, sửa test |

Chọn bên đợt 5 (trưởng nhóm, QL đồng ý 25/12 06:38):
- **Bỏ 18e0663c8, 3d152a816, 88d751dba (ppm/200, đọc tiếp CLI 2 s khi còn nợ trả lời nền):** bên mình đã sửa cùng lỗi bằng `background_wake` (ppm/371); bản rr đổi đường park của vòng frame, lấy thì hai cách chồng nhau.
- **Bỏ dc3090d77 (ppm/303, Design Codex ở Smart bỏ qua luật đã nhớ "như Claude"):** bên mình Design Claude **tôn trọng** luật đã nhớ (567fe0c40); bỏ để hai provider như nhau.
- Mac: QL chen một lượt `cargo check` @c8ea06baf ngay sau 468, trước 465 (chỉ check, không test; xong báo "Mac rảnh").

## Đợt 5 — phần 1b (nhánh `merge/ppm396-w5b`, gốc `c8ea06baf` = nhánh gộp sau phần 1, chưa biên dịch Rust)

### Quyết định trưởng nhóm (25/12 06:37)
- **Bỏ 18e0663c8, 3d152a816, 88d751dba (ppm/200, đọc tiếp CLI 2 s khi còn nợ trả lời nền): ĐỒNG Ý.** Lý do: bên mình đã sửa cùng lỗi bằng `chat/background_wake.rs` (ppm/371: việc nền xong mà CLI không tự trả lời thì PPM nhắc chat); cách của rr đổi đường park của vòng frame (`held_done`, `owed_until`) chồng lên cap stop và ppm/371.
- **Bỏ dc3090d77, 2c0e4971c (ppm/303): ĐỒNG Ý.** Design ở cả Claude lẫn Codex đều tôn trọng luật đã nhớ như 567fe0c40; hai provider giống nhau.

### Mốc 1: turn_usage + ppm/285
| Việc | Ở đây | Ghi chú |
|---|---|---|
| turn_usage theo provider (tip rr) | `dd1d702c7` | `record` đọc mọi hàng trước của chat (chỉ result Claude tới đây); `session_turn_parts(c, session, running)`, `turns_of(rows, running)` + `session_runs_totals`; `work_stats` dùng `runs_totals(chat.provider)`. Bỏ `holds_running_totals`, `own_parts_flagged` (lúc gộp phần 1 giữ cả hai). `turn_parts` hết `#[cfg(test)]` (`own_parts` gọi). Test theo tip rr: chat có hàng trong `chat_sessions` (helper `chat`) |
| ppm/285 3f3af00a4 | `802106b81` (chuyển tay) | `Idle::OwnTurn` (init của CLI đang park → `Connection::unread`), `Parked { account, origin, own_turn }`, `execute_with_cli` chạy lượt riêng trên CLI đó (không ghi message, không chọn login/mode: mode = `Preview::cli_mode`), `turn_without_user`, `TurnOrigin::without_user`, `stop_capped_own_turn` (giữ báo `session_status::waiting` bên mình), `turn_begins` (xoá `task_ends` chỉ ở lượt có message), `parked_account_gone`, `Connection::wrote/note_sent`. **Không lấy**: `LiveMode` trên `Parked` (bên mình giữ mode trên `Preview`), cửa sổ `owed_until` 2 s (ppm/200 không lấy): `owed`/`owed_to_others` chỉ là cờ, đặt lại ở mỗi `result` — việc nền xong sau `result` mới giải thích lượt CLI tự mở; việc lượt đọc muộn coi là của không ai (chỉ hỏi nhiều hơn). Biến `own_print` của rr đổi tên `own_turn_print` (trùng tên `own_print` bên mình) |
| ppm/285 931c3cb2c | `5010b2781` | sạch: câu hỏi `prompt-turn` của SDK host cũng mở lượt riêng |

Rủi ro biên dịch / test (mốc 1):
1. `socket.rs` `execute_with_cli`: `own`, `own_turn`, `own_origin`, `own_mode`, `own_turn_print`; `turn_origin` khởi đầu từ `own_origin`; `is_extension_turn = turn_origin == Extension`; `ended = own_turn`; `users_tasks`/`others_tasks`; park dùng `own_turn_print.take()`, `parked.account = account` (move trong vòng lặp, ngay trước `return`).
2. `claude_warm.rs`: `Parked` 3 field mới; `Idle::OwnTurn`; `claude_spare.rs` match `Idle::OwnTurn`.
3. `claude.rs`: `sent: Mutex<HashSet<String>>`, `note_sent` trong `send`/`send_owned`, `unread`.
4. `socket_peer_turn_tests.rs` (rr, 16 test): vài ca rr dựa vào cửa sổ 2 s (`another_sessions_turn_beside_background_work…`, `tasks_of_the_user_and_of_another_session_that_end_together…`) có thể đỏ vì không có `owed_until` — nếu đỏ thì sửa theo luật "đặt lại ở result" ở trên.
5. `basic/turn_usage.rs`: `session_totals` 2 phần tử; `work_stats` truyền `running`.

| 25/12 06:46 | Gộp đợt 5b mốc 1 (`merge/ppm396-w5b` @dd809660c) | merge --no-ff; chỉ merge log xung đột (hợp). turn_usage thống nhất theo provider (bản tip rr), ppm/285 chuyển tay |

### Mốc 2: ppm/297 + contract nhóm T
| rr | Ở đây | Ghi chú |
|---|---|---|
| 496102a89, 9dcaeb92c | `fc1c52a8f` (chuyển tay) | Đếm pick trên `Preview::mode_picks` (picker qua `pick_mode(tell_tabs)`, `adopt_mode` cho quản lý/Assistant/setting; không đếm mode riêng của tin). Tin được đóng dấu khi vào hàng chờ (`enqueue`, `_modePicks`, bỏ ở `strip_server_fields`); đầu lượt (`run`) có pick mới hơn thì bỏ `permissionMode` của tin → mọi provider chạy theo mode đã lưu, không ghi đè pick (`picked_since` + test). Antigravity: request quyền xét theo mode chặt hơn giữa lượt và chat (`permission_mode::stricter` + test). **Không lấy**: `mode_rev`/`set_mode`/`take_mode` theo handle của rr (dấu ở hàng chờ đủ cho ca tin chờ; tin đã đẩy vào CLI do a441e877b lo), thứ tự ghi hàng của `apply_permission_mode`, và việc **cắt lượt agy giữa hai tool call** để đổi mode trong agy (agy nhận mode đã lưu ở lượt sau; PPM đã xét mọi request theo mode chặt hơn). Test fixture `live_mode_tests` của rr không có |
| ea619307b | bỏ | chỉ là báo cáo `plans/reports/ppm-297-*` của nhánh rr (không mang file đó) |
| 00435e109 | `67625543e` | `run-p1.sh`: giữ dòng p8-telegram-path-links + thêm p2-chat-mode → `246b1d2af` (giữ bit thực thi) |

Rủi ro biên dịch (mốc 2): `Preview::mode_picks`; `adopt_mode`/`pick_mode` khoá `state` rồi `preview` (đúng thứ tự khoá thường dùng); `enqueue` đọc `self.preview`; `picked_since(&msg, turn.preview...)` trong `run`; nhánh agy: `judged: Option<&str>` mượn `live.permission_mode` và `chat_mode` rồi `live.client.rpc.respond` sau điều kiện. Test: `chat::socket::a_mode_picked_while_a_message_waits_wins_over_its_own`, `chat::permission_mode::tests::the_stricter_of_two_modes_is_the_lower_one`, contract `p2-chat-mode`.

| 25/12 06:49 | Gộp đợt 5b mốc 2 (`merge/ppm396-w5b` @ed1c765b6) | merge --no-ff; chỉ merge log xung đột (hợp). ppm/297 chuyển tay (mode chọn khi tin đang chờ thắng mode riêng của tin; agy xét quyền theo mode chặt hơn); không lấy cắt lượt agy giữa hai tool call |

### Mốc 3: (c)
| Việc | Ở đây | Ghi chú |
|---|---|---|
| `model_change.rs` nhận model CLI báo (việc chuyển từ đợt 3) | `3210d395e` | `claude_offers(home, model)` dùng `claude_models::ids(home)` (bảng cứng + model CLI báo ở `init`), như Settings và footer; lỗi liệt kê cùng danh sách; test thêm ca `remember` |
| Test cửa lô D (câu hỏi đợt 4) | `c14a4b3c6` | `socket_agy_door_tests.rs` (mới, fixture riêng, agy giả hỏi `session/request_permission`): lượt không người trông từ chối không thẻ; lượt người dùng vẫn có thẻ. Cửa `can_use_tool` đã có từ đợt 4 (`socket_smart_tests`) |

Rủi ro biên dịch (mốc 3): `model_change::claude_offers` đổi chữ ký (chỉ 1 chỗ gọi + test); bỏ `use super::prepare::CLAUDE_MODELS`. `socket_agy_door_tests.rs`: `open_for_delivery_provider(.., "antigravity")`, `set_test_cli`, `test_fakes::write_fake`, `DeliveryChat::{submit,state,events}`. Test: `chat::model_change::tests`, `chat::socket::agy_door_tests`.

**Đợt 5 còn lại:** chỉ phần 2 (heavy_gate, 5 commit ppm/157) chờ ppm467.

| 25/12 06:51 | Gộp đợt 5b mốc 3 (`merge/ppm396-w5b` @e008514cc) | model_change nhận model CLI báo (claude_models::ids); test cửa Antigravity lô D. Đợt 5 chỉ còn heavy_gate (5 commit ppm/157), chờ ppm467 |
| 25/12 06:56 | tsc toàn nhánh @ecd20689b | 2 lỗi: thẻ file kiểu `audio` (shared type có, web chưa) → sửa `26ce4726b` (icon Music, viewer `none`: bản ghi phát trên thẻ); tsc 0 lỗi |
| 25/12 06:55 | Mac `ppm396-ecd20689b-check3` (cargo check, chen sau 468; swap 7,2 GiB trước khi gửi) | **FAILED** sau 5 s: lỗi cú pháp `chat/socket.rs` — `impl Turn {` không đóng. Dò ngoặc bằng script (đã kiểm trên f166ef94e xanh): commit đầu tiên làm lệch là `83e8e36c0` (đợt 5, chuyển tay 0986ff897). Giao chat đợt 5 sửa. Trả Mac ngay |
| 25/12 07:00 | Gộp sửa ngoặc của đợt 5 (8b77cfb6f) | merge `977c2622a`; quét cân ngoặc 457 file .rs đổi kể từ 0.28.0: 0 lỗi. Xin lượt check |
| 25/12 07:20 | Mac `ppm396-977c2622a-check4` (cargo check) | **FAILED** sau 80 s, 8 lỗi (4 nguồn): `claude_host.rs` gọi `tasks::child_check::strip_ansi` (child_check không đăng ký) → `chat::background_wake::strip_ansi`; `codex/cli.rs` gọi `platform::hide_console` (của rr) → `hidden_spawn::hide` (4 lỗi theo sau là hệ quả); `claude.rs::cancel_confirmed` (đợt 5 viết) `link.close().await.is_err()` nhưng `HostLink::close` đồng bộ → `link.close()` rồi `wait_for_confirmed_close`; `schedules/run.rs` `limits_in_bypass(s)` → `(s, false)`. Sửa một lần, xin lượt lại |
| 25/12 07:43 | Mac `ppm396-4c17ae009-check5` (cargo check; swap chờ 3 lần 8,47→8,07→8,00→7,77 GiB) | **XANH** (90 s, exit 0). Nhánh gộp biên dịch được với mọi đợt (0–4, 4b, 4c, 6, 1b, 7a, 5 trừ heavy_gate). Chưa biên dịch code test của đợt 5/4b/4c |

## Soát test trước lượt full (phần Assistant) — nhánh `merge/ppm396-w4d`, gốc `8fd9f17d6`, không cargo

Phạm vi: 28 file `.rs` đổi từ `f166ef94e` (lần cuối test biên dịch xanh) ngoài phần chat đợt 5: `assistant/**`, `card_files*`, `learn/scorecard.rs`, `next_step/*`, `ops/upgrade.rs`, `overnight/settings.rs`; mọi khối `#[cfg(test)]`, `*_tests.rs`, `tests.rs`. Soát thêm chiều ngược: hàm, struct, enum, trait của vùng đợt 5 đổi sau `f166ef94e` mà test vùng này gọi hoặc dựng literal.

### Sửa (2 commit, 3 chỗ)
| Loại | Chỗ | Commit |
|---|---|---|
| Helper test sai kiểu trả về | `settings_overnight_raise_tests.rs` `open()` khai `-> Connection` nhưng `storage::open_db_file` trả `storage::Db` → đổi sang `crate::storage::Db` (deref sang `Connection` cho mọi chỗ gọi) | `17e8d4b28` |
| Mượn ở tail expression (edition 2021) | cùng file, `raise_cards`: `st.query_map(..)...collect()` ở cuối hàm mượn `st` sống hơn nó → gán vào biến rồi trả | `17e8d4b28` |
| Move một phần rồi `async move` | `card_forward.rs` test p205, `CaptureCtx::deliver`: move `w.card_context` rồi dùng `w.client_message_id` trong `async move` → lấy `client_message_id` ra trước | `6451230ce` |
`braces.py` trên 2 file: cân.

### Đã soát, không phải sửa
- Chữ ký: `send_voice` (6 tham số, `duration_sec: Option<f64>`), `rig(chats, detail)`, `relay.home`, `fake.sent`, `turn_usage::record(c, session, result, &TurnFacts)`, `codex_events::item_event` (giờ `<server>:<tool>`), `card_files::routes`, `stage::sniff_card_file`, `report_tools::clean_card_title`, `encode_user_words`/`encode_forwarded`/`encode_card_context`, `ForwardEnv` (đủ 11 method bắt buộc), `ForwardTarget`, `Delivered`, `How`/`Actor::telegram`, `plan_set`/`apply_set`/`ToolContext`, `CallRoute` gọi trực tiếp, `store::save_settings` (8 tham số), `crate::test_server(impl AsRef<Path>)`.
- Literal struct/enum: `CardContext.filed_by` (chỉ `forward_blocks.rs`, đã có), `Spec::PlaceMap`, `MediaAs::Voice`, `ComponentId::VoiceReply` (match chỉ ở code không phải test, cargo check đã xanh). Vùng đợt 5: `LiveSessionState{own_turn, background_tasks}`, `Msg.peer`, `Parked{account, origin, own_turn}`, `Idle::OwnTurn` không có literal hay match nào trong test vùng này.
- Hàm đổi chữ ký ở vùng đợt 5 (`limits_in_bypass`, `claude_offers`, `list_provider_models`, `schedule_turn_ended`, `pick_mode`, `claude_host::close`): không test nào trong vùng này gọi.
- Runtime đã nghĩ qua: nhóm Ogg/Opus nhiều file vẫn là document (`ogg_opus_clips_go_as_one_document_group`), không test nào còn coi M4A là `other`.

### Chỗ không chắc (Mac sẽ trả lời)
1. `let cards = ...; cards` có thể bị clippy `let_and_return` (clippy thường bỏ qua khi biến cần cho thứ tự drop).
2. Bắt biến của `async move` với struct đã move một phần: đã né, nhưng nếu Mac vẫn báo E0382 ở `card_forward.rs` thì xem lại.
3. Test chạy thật (không phải biên dịch) của 4b/4c chưa từng chạy: `settings_overnight_raise_tests` (server thật, route Overnight, thẻ `raise.rs`), `settings_autostart` (đọc HOME thật, chỉ đọc), `card_files::tests::audio_is_served_inline_as_its_type`, `card_relay` voice.

## Soát test trước lượt full (đợt 5, nhánh `merge/ppm396-w5c`, gốc `8fd9f17d6`)

Phạm vi: code test trong 72 file `.rs` đổi từ `f166ef94e` thuộc vùng đợt 5 (chat/**, claude.rs, claude_host.rs, codex*, vault/**, proxy/**, basic/**, schedules/**, specs/**, tab_tools/**, agent_transcript/**, accounts/**, collab/**). Không cargo; đọc lời gọi trong test với chữ ký hiện tại (5 người soát song song, kết quả kiểm lại trước khi sửa). Không đụng assistant/learn/overnight/ops/next_step.

| Loại | Chỗ | Commit |
|---|---|---|
| Helper đổi tên | `claude.rs:1713`, `claude_host.rs:827`: `crate::test_fake_script::write_fake_script` → `crate::test_fakes::write_fake` | `10459d311` |
| Thiếu thứ bên mình không có | `chat/socket_codex_vault_tests.rs`: import `super::live_mode_tests::{fixture_with, Fixture}` (fixture của rr) → fixture riêng trong file (`write_fake`) | `61ae90c11` |
| Clippy | `vault/agy_store.rs` test: 4 `vec!` chỉ dùng như slice → mảng (`useless_vec`); `&body` ở lần dùng cuối → `body` | `c840946b8` |
| Chữ ký / đường dẫn / field struct | không thấy lỗi: `pick_mode` 6 tham số, `LiveSessionState` 5 field, `Turn` 21 field, `Handle` 16 field, `SmartChat` 6 field, `SharedProviderContextOptions` 6 field, `TurnFacts`, `CodexCut`, `VaultRequestContext`… đều khớp | — |

Không chắc (chỉ lộ khi chạy):
- `socket_peer_turn_tests.rs`: 2 ca dựa vào cửa sổ 2 s của rr (đã biết; sửa theo hành vi bên mình nếu đỏ).
- `tab_tools/work_stats` (ca range) cần `chat_provider` coi hàng `chat_sessions` trơn là claude; `basic/chat_fork` test Codex phụ thuộc `rollout::read` tìm file dưới home tài khoản.
- Mọi module test `#[cfg(all(test, unix))]` (socket_*_tests, test_fakes) chỉ biên dịch trên Mac/Linux.
- `tab_tools/codex_turns.rs`: `let lines = vec![..]; f(&lines)` có thể bị `useless_vec`, nhưng mẫu này có từ trước `f166ef94e` (không thuộc phần đổi).
| 25/12 07:55 | Gộp soát test trước lượt full (`merge/ppm396-w4d` b5ea74c48, `merge/ppm396-w5c` e5db4773f) | Phần Assistant: 3 chỗ (helper trả `storage::Db`, mượn ở biểu thức cuối, move một phần trong async). Phần lõi chat: 8 chỗ (helper `test_fakes::write_fake` 2, fixture rr `live_mode_tests` thay bằng fixture riêng 1, clippy useless_vec/needless_borrow 5). Sẵn sàng lượt full cargo test + clippy |

### Chuẩn bị heavy_gate (25/12 07:58)
- Thử gộp `feat/ppm467-heavy-queue` @dc4beb13c (8 commit trên b2d536b9a, 21 file) vào nhánh gộp @667de9c4d bằng `git merge-tree`: **sạch, không xung đột**. Kế hoạch QL: lượt test lại của 467 xanh → merge --no-ff 467 vào nhánh gộp → đợt 5 phần 2 → lượt full; 467 hỏng → lượt full trên e5db4773f.
- Đợt 5 phần 2 (commit rr vùng memory_guard): **bỏ** 34120f517 (nhiều việc nặng cùng lúc) và 9521aaaad (công tắc Settings, mặc định tắt) theo QL #2; **xét** 591fe9055 (nhận lệnh nặng sau quoting, node options, PowerShell, cmd — port TS), a8bd6b479 (đi ngược tổ tiên kiểm giờ bắt đầu, bỏ lần quét cũ), f03507c83 (xếp lần quét theo đồng hồ đơn điệu): lấy phần sửa lỗi nếu áp được lên heavy_gate bên mình + ppm467, không lấy hành vi chạy song song.

## So từng file rr với cây gộp (điều kiện trước merge ghi lịch sử; 25/12 08:30, cây @667de9c4d, rr @47c59f516)
1273 file rr đổi kể từ 617b2da05: **753 giống hệt** bản rr; **454 khác** (cả hai bên cùng sửa, hoặc chọn bên — xem từng đợt); **5** rr xoá và cây gộp cũng không còn; **2** rr xoá mà bên mình giữ; **59** rr có mà cây gộp không có. Danh sách đầy đủ: `D:\ppm-wt\ppm396-rr-compare.txt`.

59 file vắng + 2 file giữ, đều đã có quyết định:
| Nhóm | File | Quyết định |
|---|---|---|
| child_check (15 file) | `tasks/child_check/**` | Bỏ: giữ child_alerts, không chạy hai bộ (QL); V0 bỏ (QL 25/12) |
| Gợi ý kiến trúc rr | `suggestions/{live,buffer,rules_tests}.rs`, `assistant/telegram/suggestion_button_tests.rs` | Bỏ: gợi ý bên mình làm gốc (QL #7); ca ppm/153 + person_text đã đưa vào |
| Side panel Assistant (5a1357403) | `files/card_view.rs`, `tests/web/{assistant-dock-window,assistant-dock-window-cap,assistant-tab-on-visible-grid,assistant-window-chrome,terminal-fit-floor,window-panel-popout}.test.ts*`; giữ `card_files/smooth.rs` mà rr xoá | Bỏ: một lối vào Assistant (đợt 4) |
| Assistant bản rr trùng bên mình | `assistant/{card_followup_rounds_tests,card_open_chat_tests,open_for_user_tests,report_args,mcp_sign_in_card,mcp_sign_in_sweep}.rs`, `chat/mcp_blocked_calls.rs` (4fd1a18a5), `chat/shared_context/{delegated_tests,reply_language_tests}.rs`, `tests/web/{assistant-waiting-cards,mcp-sign-in-card}.test.*` | Bỏ: bên mình làm gốc (đợt 4) |
| Thẻ file web rr (404bb4c31, 5a1357403) | `tests/web/card-files.test.tsx`, `tests/web/card-file-view.test.ts` | Web thẻ file giữ bên mình (đợt 4b lấy nửa server) |
| Trình phát video (#8) | `video-player/*` (3), `tests/web/video-*` (3); giữ `native-video.tsx` mà rr xoá | Bỏ theo QL #8 |
| ppm/233 AccountCard chung | `tests/web/account-card-same-shape.test.tsx` | Bỏ (QL 25/12) |
| ppm/157 nhiều việc nặng | `tests/web/heavy-jobs-max-setting.test.tsx` | Bỏ (QL #2) |
| Console Host bản rr | `ops/console_host_{links,service}.rs` | Bỏ: bên mình đã port (đợt 6) |
| live_mode test rr | `chat/live_mode_tests.rs` | Bỏ: live_mode bên mình làm gốc, ca của Thăng viết lại trong test bên mình (đợt 5) |
| Đổi tên | `test_fake_script.rs` → `test_fakes.rs` | Đã có |
| Ref TS | `scripts/build-ts-ref.sh`, `tests/contracts/test-build-ts-ref.sh` | Bỏ: ref TS không có ở đâu; 4 suite ghi deviation (QL 25/12) |
| Mode-switch e2e (806c4cb9f) | `tests/e2e/fixtures/mode-switch-fake-codex.py` | Bỏ cùng commit (đợt 5) |
| Báo cáo rr | `plans/reports/ppm-297-lowering-every-turn/*` | Bỏ: báo cáo nhánh rr (ea619307b) |

Kết luận: không file rr nào vắng mà không có quyết định → được làm merge ghi lịch sử (`-s ours` về nội dung) tại `47c59f516` sau khi đợt 5 phần 2 xong.

| 25/12 08:28 | Gộp ppm467 (`feat/ppm467-heavy-queue` @cff8c46e8, đã review, Mac 240/240) | merge --no-ff `da8e60588`, sạch; không đổi web; mọi file .rs cân ngoặc. Thêm tool Assistant `heavy_queue` (test phủ thẻ chưa chạy được: máy đang giữ một việc nặng khác) |
| 25/12 08:33 | Giao đợt 5 phần 2 (chat d11d26e0, nhánh `merge/ppm396-w5d` gốc da8e60588) | bỏ 34120f517, 9521aaaad; xét 591fe9055, a8bd6b479, f03507c83 |

## Đợt 5 phần 2 (heavy_gate) — nhánh `merge/ppm396-w5d`, gốc `da8e60588` (nhánh gộp đã có ppm467), không cargo

Kết quả: **không lấy commit nào**, không sửa code. Đã đọc `memory_guard/heavy_gate.rs` (1221 dòng), `heavy_queue.rs`, `heavy_kind.rs` của nhánh gộp trước khi xét.

| Commit rr | Quyết định | Lý do |
|---|---|---|
| `34120f5176f4ecd697421e9b8873a86cbbb935ce` feat: chạy nhiều việc nặng cùng lúc khi còn bộ nhớ (ppm/157) | **Bỏ** | QL #2: luôn bật, một việc nặng mỗi lúc. Hàng đợi ppm467 (`heavy_queue.rs`, `Ledger::decide`) đã thay cổng cũ. |
| `9521aaaad6e53aa1a525fe33b03d7c1f9545f7d5` feat: hàng đợi việc nặng thành công tắc Settings, mặc định tắt (ppm/157) | **Bỏ** | QL #2: cổng luôn bật, không có công tắc tắt. |
| `591fe9055cd0ecb0258bbc8be8ae80b4a1b98a20` fix: nhận lệnh nặng sau quoting, node options, PowerShell, cmd (port TS 091232d52, 6c1c26157, 493c42e88) | **Bỏ — đã có ở ppm467 / bên mình (`7f000c000f96a1c743f7eaa7f88b552c986ff927` "hold tsc however a chat starts it")** | `heavy_gate.rs` nhánh gộp đã có `split_command`, `runtime_script`, `powershell_command_at`, `cmd_command_at`, regex `node_script_*`, cùng các test `knows_tsc_however_a_chat_starts_it`, `looks_past_runtime_options_and_into_powershell_and_cmd`, `command_detection_matches_ts_for_bash_and_powershell`. So 137 chuỗi (≥6 ký tự) trong test của rr: chỉ 7 chuỗi không có bên mình, đều là câu chữ của cổng cũ (thông báo "5.0 GB of memory free", "Call memory_wait", "pid 123: bun test", "after 5 min", "expected deny…"), không phải ca nhận lệnh. |
| `a8bd6b479379add969af3f0c222dae2890b28186` fix: đi ngược tổ tiên có kiểm giờ bắt đầu; bỏ lần quét cũ hơn | **Bỏ — không áp được** | W1 (giờ bắt đầu khi đi ngược cha): bên mình `ProcLine` chỉ có `pid` + `cmdline`, không có `ppid` và không có hàm đi ngược tổ tiên; ppm467 gộp tiến trình của một việc theo *họ* (`family`) + lúc thấy lần đầu (`CLAIM_MARGIN_MS`), không theo cây cha–con. Lấy W1 nghĩa là mang cả cách gom theo dòng dõi (tính năng mới), ngoài phạm vi. N1 (bỏ lần quét cũ): lỗi của rr nằm ở `LeaseBook` đếm `last_running` — quét cũ làm số lùi, quét sau tưởng việc mới bắt đầu và kết thúc lease sớm. `Ledger` ppm467 không có bộ đếm đó: lease chỉ hết khi có kết quả lệnh, hết lượt, hết chat hoặc quá `LEASE_MAX_MS`, không bao giờ theo số đếm quét. Quét cũ áp sau quét mới chỉ làm "lúc thấy lần đầu" của một pid muộn hơn → nhiều nhất là tính lại bộ nhớ đang khởi động (thận trọng hơn); với một việc mỗi lúc, lease đang giữ đã làm `active ≥ 1` nên không đổi kết quả cho/giữ. N2/N3 + ghi chú release 0.28 là tài liệu của nhánh rr (`docs/deviations.md`, `docs/release-0.28-checklist.md`), không có bên mình. |
| `f03507c83485a021bae5929aaa0721eb2a32295d` refactor: xếp lần quét theo đồng hồ đơn điệu | **Bỏ — không áp được** | Chỉ đổi đồng hồ cho phép so "quét cũ/mới" của N1 (`LeaseBook::observe`); N1 không lấy nên không có gì để đổi. |

Ghi chú cho QL (không sửa, ngoài phạm vi đợt này):
- `heavy_queue.rs:9` + `settings_ai_more.rs:83`: ppm467 vẫn có `ai.heavy_max_parallel` (mặc định 1, Assistant nâng được tới 8 qua `settings_set`; dòng lệnh không nâng được). Mặc định đúng QL #2; có giữ đường nâng hay không là quyết định của QL.
- `Ledger` dùng đồng hồ tường (`now_ms`) cho `admitted_at`/lúc thấy lần đầu/`LEASE_MAX_MS`; đồng hồ lùi (NTP, VM resume) có thể làm lệch so sánh này. rr cũng giữ đồng hồ tường cho hạn lease. Chưa thấy hậu quả thật với một việc mỗi lúc.

braces.py: không chạy vì không sửa file `.rs` nào.
| 25/12 08:38 | Gộp đợt 5 phần 2 (`merge/ppm396-w5d` @ea268564a) | `d33b8d3d4`; không lấy commit rr nào vùng memory_guard (34120f517, 9521aaaad theo QL #2; 591fe9055 đã có ở bên mình/ppm467; a8bd6b479 cần gom tiến trình theo dòng dõi = tính năng mới, N1 không áp vào ledger ppm467; f03507c83 chỉ phục vụ N1) |
| 25/12 08:40 | **Merge ghi lịch sử rr** tại `47c59f516` (fetch lại: rr vẫn 47c59f516; Thăng xác nhận dừng 01:00 UK) | `6bd1a36b2`, `-s ours`: cây không đổi (kiểm tree hash), `47c59f516` là tổ tiên. Thăng gộp tiếp từ nhánh chung sẽ bắt đầu từ đây |
| 25/12 08:41 | Test phủ thẻ nhánh Rust @6bd1a36b2 | 347 pass, 0 fail |

Hai điểm đợt 5 nêu cho QL (ngoài phạm vi gộp): (1) ppm467 giữ `ai.heavy_max_parallel` (mặc định 1, Assistant nâng tới 8 qua settings_set, CLI không nâng được) — có giữ đường nâng này không? (2) ledger ppm467 dùng giờ hệ thống cho `admitted_at` và hạn lease; giờ bị lùi có thể lệch so sánh, chưa thấy hậu quả khi một việc mỗi lúc.

| 25/12 10:42 | Mac: build test (`ppm396-ff07b08c8-testbuild`, xanh 1094 s), full test (`full2`: 5185 pass, 26 fail, 11 ignored), clippy (`clippy1`: exit 0, 712 warning ppm-server) | Phân loại 26 test hỏng: `C:\Users\PC\ppm\plans\reports\261225-ppm396-full-test-triage.md` (A môi trường 9, B sinh lại 2, C lỗi gộp 15). Sửa test upgrade `61f7eac8f`; giao C cho chat đợt 5 (w5e) và đợt 4 (w4e) |

## Lượt full @ff07b08c8, nhóm C (nhánh `merge/ppm396-w4e`, gốc `61f7eac8f`, không cargo)

| Test | Gốc lỗi | Sửa | Commit |
|---|---|---|---|
| `chat::feature_hints::tests::every_tool_has_a_line_or_a_reason` | `overnight_propose` (ppm-sessions) không có dòng gợi ý hay lý do | Lý do trong `unhinted` của `collab/feature-hints.json`: chỉ chat quản lý, và chỉ để trả lời tin nhắn lập kế hoạch Overnight của PPM (tin đó gọi tên nó) | `45c2bb1f2` |
| `overnight::e2e_tests::off_waits_for_the_evening_card…`, `overnight::route_tests::no_limits_and_switching_a_category_off…` | Lỗi thật từ đợt 4 (ppm/121): `card_ok_shown` đòi có chat quản lý, nên thẻ Overnight PPM tự hỏi (thẻ buổi tối, thẻ `raise.rs`, không có `sessionId`) mất `okOffered`: không bấm được trong PPM; Telegram ghi "no manager chat"; decision set vẽ "No manager chat" thay cho các lựa chọn | `card_ok_shown` cho qua cả `overnight_pressable`; `card_relay` không coi thẻ đó là `no_manager`; web thêm `cardOffersAnswers` (có chat quản lý hoặc là thẻ Overnight) cho decision set. Test: `an_overnight_card_ppm_asks_itself_keeps_its_choices` (Rust), ca mới trong `decision-set-no-manager.test.tsx`. Route test giữ nguyên: 4c chỉ đổi đường Assistant, còn người bấm với tên dự án đã gõ thì vẫn ra thẻ | `3d838c30f` |
| `overnight::e2e_tests::manager_decides…` (và hai chỗ cùng kiểu ở `off_waits`, `memory_search`) | Không phải hàng đợi lệnh nặng: chat của đêm chạy Bypass, và từ `567fe0c40` (16/12) hook của chat trả `permissionDecision: allow` rõ ràng cho lời gọi mà hàng rào cho qua, thay vì `{}` | Test mong `let_through()` (allow rõ ràng). heavy_gate không đụng | `76e195bc2` |
| `overnight::scope::tests::{work_inside_the_worktree_passes, reads_stay_out_of_ppm_and_credential_stores, a_folder_that_holds_a_browser_profile…}` | Đường được canonicalize trước khi so (`/tmp/x` → `/private/tmp/x` trên macOS), nhưng danh sách chỗ được dùng viết thẳng (`/tmp`, `/var/tmp`, `/etc`) → trên Mac đêm không dùng được `/tmp` | `Scope::allowed` so với từng chỗ cả dạng viết lẫn dạng hệ thống phân giải (`written_and_resolved`, tính một lần); luật "không gọi cả `/tmp`" giữ cho cả hai dạng. Linux không đổi | `0526ee21b` |

Test TS: 6 file decision set, 38 pass 0 fail. `braces.py` trên 4 file Rust đã sửa: cân.

## Sửa test lượt full, nhóm C (nhánh `merge/ppm396-w5e`, gốc `61f7eac8f`, không cargo)

Lượt full @ff07b08c8 (log `D:\ppm-wt\ppm396-full2.log`). Không xoá test nào.

| Test | Sửa | Lý do |
|---|---|---|
| `collab::create::tests::create_session_design_rejects_bad_combos_and_persists_session_designs` | test: `"model":"sonnet"` → `"claude-sonnet-5-5"` (cả câu kiểm pick đã lưu) | Mô tả tham số `model` của `create_session` (`collab/tools.json`) ghi rõ "Give an id its provider offers… an unknown model is refused"; `check_model` chỉ nhận id trong `claude_models::ids`. Alias không cần nhận. |
| `collab::send::card_withdrawal_tests::a_message_ppm_itself_started_never_withdraws_the_managers_card` | test: nửa sau (tin từ lượt Assistant do user mở) giờ chờ sau thẻ, nghe `waitingBehindCard`, user trả lời thẻ thì xong | Bên mình `ff9bed94a` (23/12): chỉ lời của chính user rút thẻ PPM; tin của AI (chat khác, quản lý dự án khác, PPM Assistant) luôn chờ sau thẻ (`card_withdrawal::withdraw_for_message`, `by != By::User`). Test rr (`6ad7a3e62`) có từ trước luật này. Không phải do `turn_origin`/`without_user` của ppm/285. |
| `chat::socket::codex_resume_tests::a_new_codex_chat_moved_to_another_account_resumes_without_its_history` | test: fixture duyệt 2 tài khoản làm fallback của dự án (`project_settings.extra.codexFallbackAccounts`) | Bên mình `ef131bc51` (15/12): tài khoản Codex bị từ chối chỉ đổi sang tài khoản dự án đã duyệt (`codex_fallback::allowed`); rr không có `codex_fallback.rs` nên fixture rr không duyệt gì → `codex_switch` trả None → lỗi "usage limit" hiện ra. Không phải cap/Daily guard (fixture tắt `dailyGuardEnabled`, quota 10%). |
| `chat::socket::restart_cut_tests::a_turn_the_cli_opened_by_itself_is_told_as_running_and_cut` | test: phase mong `thinking` thay `idle`; `ownTurn`, `lastTurn.outcome` giữ nguyên | Bên mình `0fedd7e24` + `dcd1e3596` (24/12): lượt CLI tự mở cho chat hiện đang làm từ block đầu (`queued_turn_started`), để tab có nút Stop và không vẽ block vào câu trả lời trước. Dòng status vẫn đánh dấu `ownTurn` nên deploy vẫn đếm là bị cắt. |
| `chat::socket::peer_turn_tests` × 3 (`tasks_of_the_user_and_of_another_session_that_end_together…`, `a_task_another_sessions_turn_started…`, `a_message_typed_during_the_turn_opened_from_idle_is_answered_once_as_the_users`) | **code** (`socket.rs`): hàm `cli_permission_mode`; tin chờ được đẩy vào CLI khi mode nó sẽ chạy bằng mode CLI đang chạy; thêm test `cli_permission_mode_tests` | **Lỗi thật bên mình (có từ 2dba5e494/69eecb641, trước gộp):** vòng steer so `requested` (mode của tin, vd `bypassPermissions`) với `mode` — mà `mode` đã bị đổi thành mode chạy CLI (`default` cho chat Assistant, `acceptEdits` cho chat có tool policy của extension). Nên ở chat Assistant, tin user gõ khi CLI đang chạy (giữa lượt, giữa lượt CLI tự mở, hoặc khi vòng frame còn chạy vì việc nền) **không bao giờ được đẩy vào CLI**: nằm trong `Turn::queue` tới khi lượt và mọi việc nền xong (có thể hàng giờ). rr so với `live.chat()` (mode của chat) nên không bị. Rig test không lấy `queue` sau lượt nên test thấy `[]`. Ba test này đều dùng chat Assistant; các ca peer_turn khác không gửi tin giữa lượt nên xanh. Chưa chạy: chờ lượt Mac của QL. |

## Lượt Mac @01609e900, phần còn lại của nhóm C (nhánh `merge/ppm396-w4f`, không cargo)
- `chat::feature_hints::…every_tool_has_a_line_or_a_reason`: `next_step` (ppm-tabs, đợt 4) có lý do trong `unhinted`: không phải việc người dùng yêu cầu; mô tả của tool nói khi nào gọi (lời gọi cuối của một lượt có làm việc). `44c538d46`.
- `overnight::e2e_tests::off_waits…` dòng "the item chat runs in its worktree": cwd của chat trả về đã phân giải (`/private/var/folders/…`), fixture giữ đường viết (`/var/folders/…`). Ý nghĩa là "cùng một thư mục" → test so hai bên sau `canonicalize`; code không đổi. `21a1492ea`.
- `overnight::scope::tests::reads_stay_out_of_ppm_and_credential_stores` ca `cat /proc/1/environ`: một từ tuyệt đối chỉ được coi là đường khi thư mục đầu có thật; macOS không có `/proc` nên lời gọi lọt qua không bị xét (vô hại ở đó vì không có gì để đọc). Giữ luật trên mọi OS: `/proc` luôn là đường. Linux không đổi. `eebc2dc0a`.
## Nhánh 0.28.1 gộp sau (25/12, trên HIEN-PC, chỉ git, chưa cargo)

Thứ tự QL giao: ppm470 → ppm468 → ppm462 → ppm475; mỗi nhánh một merge commit. ppm465 chưa gộp (QL báo sau).

| Merge | Nhánh (tip) | Xung đột | Cách giải |
|---|---|---|---|
| `c7c3b3ae5` | `fix/ppm470-reset-expiry` (`16c3de618`, chứa `3dbe07108`, `e4c00ce9f`) | Không | 9 file |
| `34a83adb6` | `feat/ppm468-card-snooze` (`1c8dbbe7f`) | `storage.rs`, `assistant/startup.rs`, `assistant/cards.rs`, `tests/contracts/instructions-golden/variants.json` | `storage.rs`: giữ `crate::learn::schema::ensure(&db)?` của đợt 4 và thêm vòng cột snooze + `idx_assistant_cards_snoozed`; schema lên **23** (`MERGED_SCHEMA_FIRST + 3`, ghi chú `23: assistant_cards snooze columns and their index`). `startup.rs`: thêm `snooze_wake` vào `mirror`; bỏ `stop_on_signals(s.clone())` của 468 vì đợt 6 đã thay bằng `ShutdownSignals`. `cards.rs`: giữ `okOffered` (`card_ok_shown`) và thêm `card_snooze::render_snooze`. Golden: lấy bản mình (`d1b53fdbe`); 468 đổi `assistant/instructions/read-tools.md` và `hub-tools.json` nên lượt Mac sau có thể phải ghi lại golden. Tool mới `card_snooze` thuộc `ppm-assistant` → chỉ cần tên đọc được (ngoại lệ trong luật thẻ). |
| `cdb24b4a0` | `fix/ppm462-db-conflict-before-handover` (`65c3ed8ef`) | `docs/known-gotchas.md` (cả 467 và 462 cùng thêm gotcha số 3) | Giữ cả hai; đánh lại số mục lục: 3 = hàng đợi việc nặng (467), 4 = supervisor 0.28 từ chối trước khi nhận máy (462) |
| `d1d5c6f34` | `fix/ppm475-cross-project-routing` (`d06a347ad`) | `src/web/components/chat/session-collab-tool-card.tsx` | Giữ class của khung tool một dòng (đợt 1b, bỏ `px-2.5 pb-2`); thêm dòng `routedTo` của 475 theo kiểu class đó, và `!routedTo` cho dòng lỗi. `routedTo`/`routedToText` có sẵn ở dòng 17/59. 475 đổi mô tả `send_to_session` (`for_project`, `about`) trong `collab/tools.json`: không phải tool mới |

### Lượt Mac @9c07ee8ef (25/12, lane a)
- check --tests (filter khớp 0 test): xanh, 643 s.
- Filter của các nhánh: 249 pass 0 fail (card_snooze 31, import::adopt 18, both_databases_message 2, start_refusal_log 3, ts_upgrade 7, collab 171, ai_messages 14). ppm470 chỉ có web: `reset-expiry-format.test.tsx` xanh trên HIEN-PC (381 pass gồm card coverage).
- Full test (`full3`): 5273 pass, 11 fail, 11 ignored. Không ca nào do 4 nhánh mới, trừ golden (468, dự kiến):
  - Môi trường Mac đã biết: claude_host ×5 (lane còn SDK 0.3.322; cây riêng với 0.3.357 xanh 19/19), tts runner, tunnel, references.
  - Golden `every_instruction_block_is_the_one_ts_builds`: ghi lại trong lane a (`RECORD_INSTRUCTION_GOLDEN=1`). Mọi biến thể có tool **+638 byte** (35083→35721, 35659→36297, 36039→36677 ×2, 37070→37708, 37450→38088), đúng bằng số byte ppm468 thêm vào `assistant/instructions/read-tools.md` (8674→9312); 3 biến thể không tool giữ nguyên hash. `b3096f53e`.
  - `feature_hints::every_tool_has_a_line_or_a_reason`: `find_references` (ppm-tabs, rr ppm/245) chưa có dòng hay lý do; trước đây bị `next_step` che (test dừng ở tool đầu tiên thiếu). Thêm lý do trong `unhinted`; đã soát hết 23 tool ppm-tabs và 45 tool collab: không thiếu tool nào khác. `1f6536c91`.
  - `provider_lint::repo_scan`: cả 105 mục baseline báo STALE (quét không thấy mục nào) chỉ khi chạy full; chạy riêng thì xanh (`ppm396-lint.log`). Đã như vậy ở full2 @ff07b08c8, trước 4 nhánh → không phải lỗi gộp mà là test bị test khác ảnh hưởng khi chạy chung; chưa tìm ra test nào.
- Sau fix @1f6536c91: golden và feature_hints xanh. tunnel chạy riêng 3 lần hỏng cả 3: hỏng chắc chắn trên Mac, chỉ ở test (`is_pid_running` chỉ loại zombie trên Linux; con chưa `wait` của test là zombie trên macOS mà `kill(pid,0)` vẫn thấy). repo_scan chạy riêng vẫn hỏng (quét không thấy chỗ nào) → cần bisect; không do 4 nhánh mà có từ full2.
- clippy @1578a000f: exit 0, **711** warning ppm-server (nền 712), +34 sea-g2p-rs, +2 ppm-walk.

### Exe Windows (25/12, lane a)
- Lần dựng đầu (`cross1` @50ea350b8) hỏng: `cargo build --locked` báo Cargo.lock cần cập nhật. Lock của nhánh gộp thiếu crate từ rr (ort, tokenizers, sea-g2p-rs và phụ thuộc) và minisign-verify; test không dùng `--locked` nên mỗi lần cargo tự bổ sung trên lane. Bổ sung offline bằng `cargo metadata --offline` (chỉ thêm; 5 dòng xoá là `"base64",` thành `"base64 0.22.1",`, cùng phiên bản; không dòng `version =` nào bị xoá). Phiên bản khớp lock của rr. `aa83654f9`.
- `cross2` @aa83654f9: xanh, 880 s; sha có trong exe 3 lần. Stage `D:\ppm-rs-aa83654f9-stage\packages\packages\ppm-win32-x64`, sha256 `0fc1b0e9…0e810`, 220 653 392 byte. Chạy thử: health 200, `/` 200, dừng sạch.

## Gộp tiếp cho 0.28.1 (25–26/12)

| Nhánh | Commit gộp | Xung đột |
|---|---|---|
| origin/merge/ppm396-rust-rewrite (Thăng, 7 commit tới 145430ae2) | d1d132e59 | không |
| ppm/343 (sửa review), ppm/478 | 70f4ef886, 6119b87ae | không (QL gộp) |
| fix/ppm465-windows-path-holes | 29c8968fa | không (chat 465 gộp) |
| fix/ppm494-toolline-alignment-0281 (e5e4ed25f) | 74ca7abdf | không |
| ppm404/p2-live-state (657356054) | fce085dd8 | 3 file, xem dưới |
| rust-beta4/ppm425-account-priority (d7e9647d2) | 5dd0056bd | không |
| fix/ppm485-schedule-auto-pause-notice (7e38e7ebe) | 451c62304 | không |
| feat/ppm482-presigned-paper-core (5869dedf0) | 2b03eeb2d | 1 file, xem dưới |

Cách giải (đều lấy cả hai bên):
- `assistant/settings_entries.rs` `KEPT_WHEN_UNNAMED`: giữ 3 khoá của 478 (`card_lint`, `card_weekly_stats`, `card_queue`) và thêm `watched_machines` của 404 sau `timezone_secondary`; mảng thành 31 phần tử (đếm lại: 31, không trùng).
- `assistant/startup.rs` `Started.mirror`: `vec![mirror, announcer, task_closure, snooze_wake, card_stats, card_queue, live_refresher]` (cùng kiểu `JoinHandle<()>`).
- `web/.../assistant-digest-quiet-section.tsx`: kiểu và giá trị đầu giữ `cardLint/cardWeeklyStats/cardQueue` (478) và thêm `watchedMachines` (404).
- `web/lib/ppm-tool-call.ts`: import cả `machinesToolSummary` (404) lẫn `paperToolSummary` (482); hai chuỗi `??` thành `… memory ?? paper ?? spec ?? machines` và `… memory ?? paper ?? machines ?? generic`.

Kiểm trên 6119b87ae (trước 465/494/404/425/485/482): Mac biên dịch test xanh 482 s; 8 filter 1763/0 (assistant:: 1321, ai_messages::blocked 1, smart_approval 27, machine_guard 21, notifications 76, supervisor::watchdog 12, tasks:: 133, collab:: 175); tsc 0; bun tests/web cả bộ 1670/14 hỏng/2 lỗi, 5 file hỏng chạy riêng đều xanh (38/38).
