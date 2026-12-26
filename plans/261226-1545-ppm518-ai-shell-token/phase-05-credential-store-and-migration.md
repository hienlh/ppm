---
phase: 5
title: "Phase 5: credential-store-and-migration"
status: todo
priority: P1
effort: "2d"
dependencies: [1, 2, 3, 4]
---

# Phase 5: Kho bí mật và migration

## Goal
DB không còn credential dạng chữ thường. Một khoá máy chủ (server key) nằm trong kho khoá của OS. Mật khẩu lưu dạng scrypt. Phiên thiết bị và service token lưu dạng HMAC(server key, giá trị), nên chèn dòng giả vào DB mà không có khoá thì vô dụng.

## Files
- **Tạo:**
  - `ppm-server/src/auth/keystore.rs`: một trait, ba bản cài đặt.
    - Windows: DPAPI qua `windows-sys` (`CryptProtectData`, phạm vi user), blob để trong thư mục PPM.
    - macOS: Keychain (`security-framework`, item của ppm-server).
    - Linux: file 0600 dưới `$XDG_CONFIG_HOME/ppm-rs/` kèm cảnh báo một lần. Dành cho máy không có secret-service, như máy Linux của Thăng.
  - `ppm-server/src/auth/password.rs`: scrypt hash và verify, so sánh thời gian hằng.
  - `ppm-server/src/auth/sessions.rs`: bảng `auth_sessions(id, kind[device|service], mac, label, created, last_used, revoked_at)`.
- **Sửa:**
  - `ppm-server/src/storage.rs` (~588-592): bảng `auth` thêm `password_hash`; cột `token` thành rỗng sau migration. Migration theo tên (`schema_once`).
  - `ppm-server/src/api.rs`: `LiveToken` được thay bằng bộ kiểm credential ba hạng.
  - `ppm-server/src/import/settings_config.rs` (~75-87): không chép token TS sang dạng chữ thường nữa.

## Steps
1. **Lần đầu chạy bản mới:** tạo server key trong kho khoá. Lấy token cũ làm **mật khẩu tạm**: lưu scrypt hash, đánh dấu `must_change=1`, rồi xoá cột `token`. Ghi một dòng log, không in giá trị.
2. **Service token đầu tiên** (phase 7) sinh ngay lúc migration và cất vào kho khoá.
3. **Rollback:** bản cũ đọc `auth.token`, thấy rỗng là khoá cửa (memory m-971cb14b: bản cũ mở được DB mới). Vì vậy migration ghi thêm một token cũ "đã niêm phong" vào kho khoá, và có lệnh `ppm auth legacy-restore` (chỉ ở terminal thường, có `ppm` của bản mới) để ghi lại token trước khi hạ bản. Ghi trong hướng dẫn rollback.
4. **Backup** (`~/.ppm-rs-backups`) chứa token cũ dạng chữ thường. Token đó vô dụng sau khi anh đổi mật khẩu (bắt buộc ở phase 6). Không sửa backup cũ.

## Tests
- `after_migration_no_auth_column_value_works_as_bearer`: đọc mọi cột text của `auth` và `auth_sessions`, thử từng giá trị làm Bearer, tất cả 401.
- `inserted_session_row_without_server_key_is_rejected`.
- `keystore_roundtrip` (scratch, theo OS); `linux_fallback_file_is_0600`.
- `legacy_restore_writes_a_working_token_for_old_builds`.
- **Anh vẫn làm được:** đăng nhập bằng mật khẩu tạm (giá trị token cũ) một lần để đặt mật khẩu mới.

## Có thể vỡ
- **Máy không có kho khoá dùng được** (Linux headless): rơi về file 0600, cảnh báo một lần, ghi rõ là yếu hơn.
- **`PPM_HOME` scratch trong test:** kho khoá cần chế độ test (khoá trong bộ nhớ), để test không chạm Keychain hay DPAPI thật.
- **Rollback:** xem bước 3.

## Assistant
- Không có setting mới.
- `ppm auth legacy-restore` không có tool: mức **never**, chỉ dùng ở terminal của anh.
