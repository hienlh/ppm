---
phase: 2
title: "Phase 2: cli-doors-and-guards"
status: todo
priority: P1
effort: "0.5d"
dependencies: [1]
---

# Phase 2: Đóng cửa CLI và guard

## Goal
Có `PPM_CHAT_TOKEN` thì CLI không đọc bảng `auth`. Đóng cửa `ppm token` và `ppm init --password` trong chat AI. Machine guard áp cho cả Antigravity.

## Files
- **Sửa:**
  - `ppm-server/src/cli/client.rs` (~182-237, ~445): có `PPM_CHAT_TOKEN` thì gửi nó, không mở bảng `auth`;
  - `ppm-server/src/cli/discovery.rs` / `ops/cli_hello.rs`: hello với chat token (HMAC theo chat token, server tra kho chat token);
  - `ppm-server/src/cli/unknown_command.rs` (~32-36, 100): `ppm token` từ chối khi có `PPM_AI_CHAT` hoặc `PPM_CHAT_TOKEN`;
  - `ppm-server/src/cli/lifecycle.rs` (`init`, ~2132-2246): `--password`/`--no-auth` từ chối trong chat AI;
  - `ppm-server/src/machine_guard/mod.rs` (~185, ~386) và chỗ gọi cho Antigravity (tìm điểm duyệt lệnh của Antigravity): áp `block_ppm_db`, bỏ miễn trừ `ppm` cho `token`/`init`.

## Steps
1. CLI chọn credential: `PPM_CHAT_TOKEN` trước, rồi tới bảng `auth` (terminal thường). Có `PPM_CHAT_TOKEN` mà server từ chối thì báo lỗi rõ, không thử lại bằng `auth`.
2. Hai cửa: từ chối khi có `PPM_AI_CHAT=1` **hoặc** có `PPM_CHAT_TOKEN`. Ghi rõ trong comment và docs rằng đây là "khuyên": shell gỡ được env. Chặn thật nằm ở phần 2: token chính không còn trong DB.
3. Machine guard: thêm Antigravity; thêm mẫu chặn `ppm token`, `ppm init … --password|--no-auth`, và đọc trực tiếp `ppm-rs.db` hay `ppm.db` bằng `python`/`node -e`/`sqlite3`. Vẫn chỉ soi chữ, ghi rõ giới hạn.

## Tests
- `cli_in_ai_chat_never_reads_auth_table`: DB scratch có bảng `auth`; chạy client với `PPM_CHAT_TOKEN`; kiểm Bearer gửi đi là chat token, và kiểm không có lần đọc nào vào `auth` (bọc hàm đọc bằng một bộ đếm khi test).
- `dev_door_token_refused_in_ai_chat`, `init_password_refused_in_ai_chat`.
- `machine_guard_covers_antigravity_commands`.
- **Anh vẫn làm được:** `ppm token` và `ppm init --password` ở terminal thường (không có env AI) chạy như cũ.

## Có thể vỡ
- Script của anh đặt `PPM_AI_CHAT` bằng tay: không có.
- `scripts/cutover.sh` không chạy trong chat: không ảnh hưởng.

## Assistant
Không có tool hay setting mới.
