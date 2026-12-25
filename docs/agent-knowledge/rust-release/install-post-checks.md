# Hậu kiểm sau cài

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.10, §3
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

- `/api/info` build = tip; đúng **1 supervisor** và 1 server có HOME;
- `/api/health` 200 (`/api/waiting`, `/api/teams` trả 401 khi không có token là bình thường);
- sha exe đang chạy = stage; `ppm-prev.exe` = bản trước; web đang chạy khớp manifest;
- `ppm.log` từ lúc khởi động không có dòng mức error (dùng `ppm_logs_search` với from/to; tìm chữ "ERROR" khớp quá rộng);
- các dòng `[backup]`: chỉ đọc tên file snapshot, không mở;
- Telegram (Miu), voice, Console Host.
