# Rules gate: điều kiện chạy, cách chạy tách, đạt khi nào

- Chủ đề: gate
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.12 (ppm/309, memory m-a6b42172)
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

`rules-gate.ps1 -Stage <gói> -Revision <tip>` (harness `D:\ppm-wt\rules-gate-harness`, có thêm `rules-gate-harness-v2`).
- **Đạt:** 462 dòng = 404 PASS + 58 N/A, `complete=true`, đường entry-paths exit 0.
- **Bắt đầu khi:** commit trống ≥ 17 GB (6 mẫu cách 5 giây đều ≥ 16,8 GB; `memory_wait` đặt 18 GB), ổ D ≥ 5 GB, không có Sandbox.
- **Chạy:** `Start-Process powershell -File <run-gate-*.ps1>` ẩn, tách khỏi lượt (chạy kiểu tác vụ nền của lượt từng chết giữa chừng 22/12). Ghi PID.
- **Lưu:** chép `matrix.json`, output, samples, `entry-paths.json` vào `plans/reports/gates/<tip>-*` trước khi xoá thư mục chạy.
- Dừng vì sàn memory (`complete=false`) không phải FAIL: lưu `<tip>-ABORTED-N-*`, chờ memory, thử lại một lần.
- FAIL thật: báo ngay, **không rollback** trước khi QL PPM / người dùng xem.
- Stage của gate từ 24/12: `D:\ppm-rs-<tip>-stage\packages\ppm-win32-x64`.
