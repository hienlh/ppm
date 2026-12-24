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
