# ppm/89 nhóm L — Console Host sau pin (TS main 677f457df..bf4c50172)

Ngày lập: 15/12/2026. Nhánh `feat/p89-l` từ ppm-rs main `29d5ecd6`, worktree `~/.cache/p89-l`.

## TL;DR

- 10 commit L chia làm ba loại:
  - Server Rust: `ppm_status` có thêm `remoteDesktop`.
  - Web: Add a device có QR, thẻ địa chỉ Tailscale, mời đưa phiên về màn hình khi RDP đã lấy mất.
  - Gói viewer v0.27.0 chép lại nguyên bản.
- 5 commit native (reclaim trong service) là **N/A**: ppm-rs không build và không ship `ppm-console-host.exe`, và relay của ppm-rs chỉ chuyển byte, không đọc `hello`/`bye`.
- Không dời pin `local_test_synced`, vì việc đó phải rebase `~/Projects/ppm` (không được đụng). Thay vào đó:
  - web và viewer lấy thẳng từ TS `bf4c50172`;
  - TS ref của suite cặp (`scripts/build-ts-ref.sh`) thêm các commit L có phần server.
- Cỡ: **vừa**, khoảng 4 commit.

## 1. ppm-rs đã có gì

- `ops/console_host.rs` (routes, path stats, `PUT /files`).
- `ops/console_host_service.rs`:
  - pipe điều khiển (`status_at`, `reduce_status` có sẵn `directOrigin`, `directListening`, `relayEnabled`);
  - `off`, copied files, restart.
- `ops/console_host_relay.rs`: `/ws/console-host-relay`, chuyển frame nguyên vẹn.
- CLI `console-host status|off`.
- Gói viewer chép từ pin `62d8b6e2b` (`ui-pin.json`).
- Web Console Host ở bản pin, cộng nhóm M (cửa sổ riêng).

## 2. Còn thiếu (theo commit)

| Commit | Phần cho ppm-rs | Việc |
|---|---|---|
| f04c72f11 | server | `ppm_status.remoteDesktop`, port `console-host-links.ts` + `isStablePasskeyHost`. Hỏi pipe điều khiển với hạn 1,5 s mỗi request; lỗi thì trả `{consoleHost:"error"}`, không làm hỏng cả status. Sửa mô tả tool trong `system-tools.json`. Thêm gạch đầu dòng "Asked for the Remote Desktop link" vào hướng dẫn Assistant, rồi tạo lại `instructions-golden/variants.json` mà **không** xoá gạch đầu dòng đó nữa. |
| f04c72f11, 60bac5a35 | web | `console-host-add-device.ts`, `console-host-tailscale-link.tsx` (mới); `relay-code`, `escape`, `gate`, `session-bar`, `viewer`, `container`, `path-choice`; `src/shared/console-host.ts` |
| b8b29ffbb | web | `hello{reclaim}`, `bye{reclaim}`, nút "Bring the session back": `service-protocol.ts`, `service-transport.ts`, `use-console-host-connection.ts`, `gate`, `viewer`, `native/ppm-console-host/protocol/console-host-protocol.ts` |
| 22fd3673e | web | một dòng trong `console-host-gate.tsx` (phần còn lại là native) |
| c9a88d997, 22fd3673e, 57fe8f6f7, 1eed7548c, c75e26286 | native service | N/A: service binary không ở trong ppm-rs. Relay không cần sửa (không phân tích `hello`). |
| b3e94580d | viewer | chép lại `native/ppm-console-host/ui*` từ `b3e94580d` (giống origin/main), `ui-pin.json` → `b3e94580d`. Skill assets: ppm-rs không có, N/A. |
| 000393372 | e2e TS | bỏ qua |

Cách lấy web:
- File đang đúng bản pin và giữa pin..main chỉ L đụng tới: lấy nguyên bản `bf4c50172`.
- 4 file ppm-rs đã khác pin (`container`, `session-bar`, `viewer`, `service-transport`, do nhóm M): `git merge-file`, với base là pin, ours là ppm-rs, theirs là `bf4c50172`.

## 3. Thay cho việc dời pin

`scripts/build-ts-ref.sh` (TS ref của p1 và các suite cặp) thêm f04c72f11, b8b29ffbb, 60bac5a35, rồi ghi lại `EXPECTED_COMMIT`/`TREE`. Suite `p8-assistant-tools-system-tunnels` (ghi `Object.keys(ppm_status)`) khi đó so cùng một bộ key ở hai bên. Ref chỉ được build trong `~/.cache/ppm-rs-ts-ref`, không sửa `~/Projects/ppm`.

## 4. Kiểm thử

- **Rust:**
  - unit test cho `remote_desktop_links` (port `console-host-links.test.ts`) và `ppm_status` có/không có service;
  - test golden hướng dẫn Assistant;
  - gate 12G `cargo test -p ppm-server`;
  - suite cặp p1 với TS ref mới.
- **Web:**
  - `tsc` không thêm lỗi;
  - test TS `console-host-add-device.test.ts`, `console-host-reclaim.test.ts`, các ca reclaim của `service-transport.test.ts` (ca nào không cần mock console host của TS);
  - `bun test tests/web`;
  - `build:web`.
- **Windows:**
  - `cargo check --target x86_64-pc-windows-gnu`, bộ warning giống base;
  - test Rust chỉ chạy trên Windows: một pipe điều khiển giả ngay trong test, `status_at` → `remote_desktop_links`. Build chéo `--no-run`, chép sang VM `~/vms/win11-ppm`, chạy ở đó;
  - chạy lại kit `tests/windows-vm/console-host/` (status/relay) với exe mới.
  - Test target Windows hiện không build được vì `dev_build.rs` gọi `std::os::unix::fs::symlink` trong test. Nếu cần, sửa bằng `#[cfg(unix)]` trong một commit riêng.

## 5. Commit dự kiến

1. `feat(assistant): ppm_status reports the Remote Desktop links` (server + golden + ts-ref)
2. `feat(console-host): add a device with a QR code, the Tailscale card, bring the session back` (web + test)
3. `chore(console-host): vendor the viewer package of v0.27.0`
4. `docs(ts-sync): L ported, G row` (+ ghi chú VM)
