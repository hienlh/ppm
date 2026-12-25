# Chỉ đổi web: swap-web.ps1, không restart

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.9
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Khi thay đổi không đụng Rust/server/app: `swap-web.ps1` (không restart; cần ≥ 10 GB commit trống; `-StageOnly`, `-AllowApiDrift`).
Trả lại: `rollback-web.ps1`.
