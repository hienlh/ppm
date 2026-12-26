---
phase: 7
title: "Phase 7: service-token-cli-and-extensions"
status: todo
priority: P1
effort: "1d"
dependencies: [5]
---

# Phase 7: Service token cho CLI và extension

## Goal
CLI ở terminal của anh và extension host dùng service token cất trong kho khoá, không đọc DB. Service token gọi API được, nhưng không trả lời được thẻ, không đổi được mật khẩu, không cấp được phiên thiết bị.

## Files
- **Sửa:**
  - `ppm-server/src/cli/client.rs` (~203): đọc service token từ kho khoá thay vì `SELECT token FROM auth`;
  - `ppm-server/src/cli/discovery.rs` (~103), `ppm-server/src/ops/cli_hello.rs` (~201): HMAC hello lấy khoá từ service token;
  - `ppm-server/src/extensions/catalog.rs` (~108): extension host nhận token extension riêng (hạng service, có danh sách route như hôm nay extension cần);
  - `scripts/cutover.sh` (~347, ~482): bỏ đọc token từ SQLite, gọi qua `ppm`.
- **Tạo:** `ppm auth rotate-service-token` (terminal thường).

## Steps
1. Bộ kiểm credential (phase 5) gắn `Caller::Service` hoặc `Caller::Extension`. Route đổi mật khẩu, cấp phiên và trả lời thẻ (phase 8) từ chối hai hạng này.
2. **Lệnh `ppm` trên Mac/Linux qua SSH:** Keychain có thể khoá khi vào bằng SSH (đã gặp: Keychain không mở được qua SSH trên Mac). Vì vậy CLI có thêm đường `PPM_SERVICE_TOKEN` env, cho anh tự đặt trong phiên SSH. Có ghi trong docs.
3. **Chat AI:** CLI trong chat dùng `PPM_CHAT_TOKEN` (phase 1) và **không** đọc kho khoá khi có env này.
   - Đây vẫn là "khuyên": trên Windows, shell gọi DPAPI được.
   - Vì thế service token không trả lời được thẻ (phase 8).

## Tests
- `cli_reads_service_token_from_keystore_not_db`.
- `service_token_cannot_change_password_or_mint_device_session`.
- `extension_token_scope`.
- `cli_hello_with_service_key`.
- **Anh vẫn làm được:** `ppm status`, `ppm chat list`, `ppm config set` ở terminal thường trên Windows, Mac và Linux (Linux theo đường file 0600).

## Có thể vỡ
- **Script riêng của anh** gọi API bằng token đọc từ DB: hết chạy, phải dùng `ppm` hoặc `PPM_SERVICE_TOKEN`.
- **`test-tool.mjs`** (ở `C:\Users\PC\ppm`): không dùng token, không ảnh hưởng.
- **Thăng trên Linux:** đường file 0600; phải chạy `ppm` từ đúng user đó.

## Assistant
| Tool | Mức |
|---|---|
| `ppm auth rotate-service-token` | never (chỉ ở terminal) |
| Xem service token có hay không, tạo lúc nào | direct, qua `settings_get auth` (không có giá trị) |
