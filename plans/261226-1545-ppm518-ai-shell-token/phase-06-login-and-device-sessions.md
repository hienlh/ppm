---
phase: 6
title: "Phase 6: login-and-device-sessions"
status: todo
priority: P1
effort: "2d"
dependencies: [5]
---

# Phase 6: Đăng nhập và phiên thiết bị

## Goal
Web đăng nhập bằng mật khẩu và nhận phiên thiết bị trong cookie HttpOnly. Web thôi giữ token trong localStorage. Mật khẩu web tách khỏi token.

## Files
- **Server:**
  - tạo `ppm-server/src/auth/login_routes.rs`: `POST /api/auth/login`, `POST /api/auth/logout`, `POST /api/auth/password` (cần mật khẩu hiện tại), `GET/DELETE /api/auth/devices`;
  - sửa `basic/settings_access.rs` (~142-169): đổi mật khẩu theo route mới, bỏ `UPDATE auth SET token=password`;
  - sửa `database/ppm_password.rs`: "PPM password" gõ để duyệt thành verify scrypt;
  - sửa `api.rs` (`protect`, `ws_authorized`) và `chat/socket.rs` `upgrade` (~3630): đọc cookie `ppm_session`.
- **Web:**
  - `src/web/lib/api-client.ts` (~4, ~290): bỏ localStorage token, dùng `credentials: 'same-origin'`;
  - `src/web/lib/ws-auth.ts`: bỏ `?token=`;
  - `src/web/lib/media-url.ts`: bỏ `?token=`;
  - `src/web/components/auth/login-screen.tsx`: thêm màn đặt mật khẩu mới khi `must_change`;
  - Settings → Access: danh sách thiết bị và nút thu hồi;
  - theo `docs/design-guidelines.md` (bottom sheet trên điện thoại, cỡ nút rule 3).

## Steps
1. **Cookie:** `ppm_session`, HttpOnly, SameSite=Lax (để mở link PPM từ Telegram vẫn chạy), Secure khi https/x-forwarded-proto, sống 180 ngày, gia hạn khi dùng.
2. **Bước anh phải làm khi lên bản:**
   1. mở PPM → thấy màn đăng nhập;
   2. gõ mật khẩu tạm (token cũ, PPM điền sẵn được trên thiết bị đang giữ token trong localStorage);
   3. PPM bắt đặt mật khẩu mới;
   4. từ đó mọi thiết bị khác đăng nhập bằng mật khẩu mới.
   - Thiết bị cũ còn token trong localStorage: web gửi nó **một lần** tới `/api/auth/exchange` để đổi lấy phiên, rồi xoá khỏi localStorage. Chỉ chạy được khi `must_change=1`; sau khi đổi mật khẩu thì exchange bị tắt.
3. **Giới hạn đoán mật khẩu:** dùng lại lockout của `ppm_password`.
4. **Truy cập qua tunnel/Tailscale:** cookie theo origin, mỗi origin đăng nhập riêng một lần.

## Tests
- `login_sets_httponly_cookie_and_cookie_opens_api_and_sockets`.
- `bearer_main_token_no_longer_accepted_after_password_change`.
- `exchange_works_once_and_only_before_password_change`.
- `device_revoke_closes_its_sockets`.
- e2e trình duyệt trên Windows (HIEN-PC): đăng nhập, đặt mật khẩu, chat, ảnh/video (media không còn `?token=`), điện thoại 390px.
- **Anh vẫn làm được:** mở link PPM từ Telegram, dùng PWA.

## Có thể vỡ
- **Webview extension** dùng bản token của web (`extension-webview.tsx:55`): chuyển sang cookie cùng origin, hoặc token extension (phase 7).
- **Link chia sẻ thiết kế** (`/s`): không dùng token, không đổi.
- **PWA và service worker** cache `?token=`: dọn cache.
- **Thăng trên Linux:** đăng nhập lại như mọi người.

## Assistant
| Tool | Mức |
|---|---|
| `auth_devices_list` | direct (tên, lần dùng cuối; không có giá trị) |
| `auth_device_revoke` | card |
| Đổi mật khẩu | never (chỉ ở Settings) |
| Setting `auth.session_days` (mặc định 180) | đọc: direct; đổi: card; không cho dưới 1 ngày |
