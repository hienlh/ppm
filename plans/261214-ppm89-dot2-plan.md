# ppm/89 đợt 2 — kế hoạch port `677f457df..7b6a99815` (hienlh/ppm origin/main)

Ngày lập: 14/12/2026. Gốc so sánh: ppm-rs `main` = `79629d81`. Chỉ lập kế hoạch, chưa viết code.

## TL;DR

- 177 commit = 140 commit thường + 37 merge. **Gần như tất cả đã có trong ppm-rs**, vì `main_synced` trong `docs/ts-sync.md` đã là `bf4c50172` (chỉ thiếu 1 commit cuối, `90b6a92a5` = ppm/253, cũng đã port trong `df7cd7b2`).
- Việc còn lại rất ít:
  - 1 sửa web 2 dòng (`3c606f0b5`).
  - Sổ sách `ts-sync.md` (19 SHA chưa được ghi tên, ghi chú known gap, dời `main_synced`).
  - Nhóm L (Console Host, 10 commit) vẫn chờ đổi pin như đã thống nhất.
- Migration: **không lệch số**. TS main chỉ thêm migration 90 (`schedule_runs.turn_id`); ppm-rs đã có (`storage.rs` `SCHEMA_VERSION = 5`, fixture `ts_schema_v90.sql` trong `import/adopt.rs`).

## 1. Phân loại 140 commit

Cách kiểm:
- Liệt kê `git log --no-merges 677f457df..origin/main`.
- Tìm từng SHA trong `ts-sync.md`, kể cả các dải `A … B`.
- Với file web: so sha1 file TS origin/main với ppm-rs main, rồi `git apply -R --check`.
- Với server: đọc commit ppm-rs tương ứng và tìm hành vi trong code.

| Loại | Số commit | Trạng thái |
|---|---|---|
| Server/Rust đã port (nhóm C2, N, W, Q, R, T, S, V, P, J, O, I/U, M, pin/recent, X, K, ppm/253) | ~105 | xong, đã live hoặc trên main |
| Chỉ web, đã chép (I/U web, R-web, S6, P4…) | ~15 | xong (file giống TS hoặc diff đã áp) |
| Bỏ qua: release (Y), changelog/test (chore), docs, e2e TS | ~10 | bỏ qua đúng chính sách |
| L — Console Host sau pin | 10 | **chờ pin** (PM, ppm/89 mục 7) |
| Còn thiếu thật | 1 (`3c606f0b5`, 2 dòng web) | **batch B1** |

### 19 commit chưa được ghi tên trong ts-sync (đã kiểm từng cái)

| Commit | Nội dung | Kết luận |
|---|---|---|
| c71334201, a2d951bbb, 95589a655, 8aacb1525 | sửa nhỏ server/web | đã có trong ppm-rs |
| 42b906dde, 2500a121d, 4d07a8b18 | web nhóm I/U | file ppm-rs giống hệt TS |
| 606cce758 | `cardFileId` trong code-editor | bị `44b26e4d5` (I/U, đã port) thay thế; TS main cũng không còn |
| 4e699dd09, bcacddb53, b44f53eeb, e547d9f21, 13f704d6f | fix-up nhóm T (merge `2cab863cd`) | đã port trong `p89-t` (`chat/live_mode.rs`, `chat/socket.rs`). Các fix-up này nằm trong "15 commits" của dòng T nhưng không bị bắt khi mở dải bằng `rev-list` |
| 0496a5f87 | đóng session khi respawn khỏi Bypass thất bại | N/A: ppm-rs không respawn (mỗi turn Codex mở app-server riêng) |
| 3c606f0b5 | ô nhập trên điện thoại giãn tới 128px khi trình duyệt thiếu `field-sizing` | **thiếu 2/3 chỗ** (`message-input.tsx` dòng 380 và 1121 vẫn là 80) → B1 |
| 1a40b960e, b83f99506 | docs | bỏ qua |
| 4e67efc48, bc4a9de40 | e2e TS | bỏ qua |

Nhóm T dùng tên sự kiện khác TS:
- TS đẩy `mode_applied` và `approval_withdrawn` qua channel của provider.
- ppm-rs làm cùng hành vi trong actor của chat (`live_mode.rs`, `socket.rs` `followModeOrRestart` / `restartForModeAtIdle`).
- Giao thức với trình duyệt (`takesEffect`, `waitingFor: "agent"`) vẫn giữ.
- Ghi điểm này vào mục "Deliberate differences" (B2).

## 2. Migration

| | Số cuối | Ghi chú |
|---|---|---|
| TS `677f457df` | 89 | `install_milestones` |
| TS origin/main `7b6a99815` | 90 | chỉ thêm `schedule_runs.turn_id` (`f383e6933`) |
| TS local/test (live) | 89 | 84–86 là số riêng của local (feed, journal, manager approvals) |
| ppm-rs `storage.rs` | `SCHEMA_VERSION = 5` | v5 = `schedule_runs.turn_id` (TS 90); adopt nhận TS 88–90 (`MIN_TS_SCHEMA = 88`, fixture v89, v90) |

- Kết luận: **không lệch**, không cần batch migration.
- Rủi ro sắp tới (không thuộc đợt này): main vẫn giữ chỗ 84–86 cho các nhánh cross-machine. TS đã ghi là các nhánh đó "phải lấy số sau số cao nhất", tức là từ 91 trở lên. Khi chúng vào main:
  - ppm-rs cần thêm fixture `ts_schema_v91+` vào `adopt.rs`.
  - ppm-rs cần thêm bước schema của riêng mình.
- Cần kiểm lại số đó ngay khi các nhánh này merge, để không lặp lại bài học 83/91.

## 3. Các batch

Mỗi batch là một nhánh riêng, review và gate riêng.

### B1 — ô nhập điện thoại 128px (`3c606f0b5`) — **dễ**

- **Phạm vi:** `src/web/components/chat/message-input.tsx`, đổi 2 chỗ `? 80 : 160` thành `? 128 : 160` (chỗ thứ ba đã đúng).
- **Gate:**
  - `tsc` không thêm lỗi so với base;
  - `bun test tests/web` xanh;
  - `build:web` ok.
- **Model gợi ý:** Haiku/Sonnet.

### B2 — sổ sách `docs/ts-sync.md` — **dễ**

- Dời `main_synced` từ `bf4c50172` lên `7b6a99815`, vì `90b6a92a5` đã port (ppm/253).
- Ghi tên 19 commit ở bảng trên vào đúng dòng nhóm:
  - fix-up T và 0496a5f87 (N/A) vào dòng T;
  - 42b906dde, 2500a121d, 4d07a8b18, 606cce758 vào dòng I/U;
  - docs và e2e vào dòng chore.
- "Deliberate differences": thêm `mode_applied` / `approval_withdrawn` ↔ actor của ppm-rs.
- "Known gaps shared with TS": thêm lỗi timer gợi ý native sau khi đổi tên chat. TS vẫn hẹn bằng id cũ; ppm-rs đã sửa trong `79193c02`. Không soạn tin cho Hiển (PM đã dặn).
- **Gate:** chỉ docs, chạy `scripts/ts-main-drift.sh` để xác nhận không còn commit nào ngoài danh sách.
- **Model gợi ý:** Sonnet. Có thể gộp B1+B2 thành một nhánh nếu PM muốn ít vòng review hơn.

### B3 — nhóm L: Console Host (10 commit) — **khó**, chờ pin

- **Commit:** f04c72f11, b8b29ffbb, c9a88d997, 22fd3673e, 57fe8f6f7, 1eed7548c, c75e26286, 60bac5a35, b3e94580d, 000393372.
- **Điều kiện bắt đầu:** chỉ khi PM đổi pin `local_test_synced` qua `62d8b6e2b` (ppm/89 mục 7). Nhóm này đi cùng G (PTY/console, có phần Windows).
- **Gate:**
  - gate 12G đầy đủ;
  - paired suite console;
  - test Windows trên VM.
- **Model gợi ý:** Opus.

## 4. Thứ tự đề xuất

1. B1 + B2: nhỏ, độc lập, làm ngay được.
2. B3: khi PM đổi pin.

Không có việc server/Rust mới nào trong đợt 2 ngoài L.
