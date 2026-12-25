# Kiểm stage trước khi cài: sha, dấu build, manifest web, ff-only

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.2
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Stage ở `D:\ppm-rs-<9 ký tự tip>-stage`: `ppm-server.exe` (+ `.sha256`), `ppm-walk.exe`, `web\` + `web-manifest.sha256`.
Kiểm:
- sha256 exe khớp tin người giao và file `.sha256`;
- sha đầy đủ 40 ký tự có trong exe (đọc byte theo Latin1, thường gặp 3 lần), không còn sha của bản cha;
- từng file web khớp manifest; 0 file `._`;
- tip là con trực tiếp của build đang chạy (ff-only).
