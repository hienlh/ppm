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
