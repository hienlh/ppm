---
phase: 9
title: "Phase 9: console-host-rekey-and-rollout"
status: todo
priority: P1
effort: "1d"
dependencies: [5, 6, 7, 8]
---

# Phase 9: Cấp lại khoá Console Host và phát hành

## Goal
Khoá chủ của Console Host thôi rút từ token và rút từ server key. Có các bước cấp lại khoá rõ ràng. Phát hành kèm thẻ giải thích và hướng dẫn rollback.

## Files
- **Sửa:**
  - `ppm-server/src/ops/console_host_passkeys.rs` (~22-30): `signing_key` lấy HKDF(server key, "ppm-console-host-owner-signing-v2") thay vì sha256(token);
  - `ppm-server/src/assistant/remote_desktop_*.rs` (snapshot owner key);
  - `docs/deployment-guide.md` (Releasing, Rollback), `docs/known-gotchas.md`, `CHANGELOG.md` (theo kênh beta);
  - feature intro trong `FEATURE_INTROS`.

## Steps
1. **Cấp lại khoá Console Host** (Windows, HIEN-PC và máy văn phòng):
   1. sau khi lên bản, Console Host từ chối owner cũ (khoá đổi), giống như lúc anh đổi token hôm nay;
   2. anh mở Settings → Remote Desktop → "Bind owner again", Console Host hỏi admin unlock một lần (luồng có sẵn ở `console_host_admin_unlock.rs`);
   3. passkey đã đăng ký vẫn giữ, vì chỉ khoá owner đổi;
   4. kiểm: mở Remote Desktop từ điện thoại bằng passkey.
2. **Thẻ cho anh** (soạn sẵn, QL gửi): những gì đổi (đăng nhập bằng mật khẩu mới, CLI dùng kho khoá, AI không duyệt thẻ được), anh phải làm gì (đặt mật khẩu mới, bind lại Console Host), và cách hạ bản.
3. **Rollback:**
   1. `ppm auth legacy-restore` ở terminal (phase 5);
   2. hạ bản;
   3. đăng nhập bằng token cũ đã niêm phong.
   - Đã thử trên máy scratch trước khi phát hành.
4. **Kênh:** beta trước, theo `plans/261201-0757-release-channels/policy.md`.

## Tests
- `owner_key_comes_from_server_key_and_survives_password_change` (khoá không đổi khi anh đổi mật khẩu; chỉ đổi khi xoay server key).
- e2e trên Windows: bind lại, mở Remote Desktop.
- Thử rollback trên một `PPM_RS_HOME` scratch: lên bản → `legacy-restore` → bản cũ mở được.

## Có thể vỡ
- **Máy văn phòng** (MININT-HQAFGNS) cần bind lại Console Host qua SSH, đặt `USERDOMAIN` (memory office PC).
- **Mac:** không có Console Host.

## Assistant
| Tool | Mức |
|---|---|
| Bind lại owner Console Host | card (gọi luồng admin unlock có sẵn) |
| Xoay server key | never |
