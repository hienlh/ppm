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
