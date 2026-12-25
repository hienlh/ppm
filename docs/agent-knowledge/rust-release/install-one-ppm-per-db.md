# Hai supervisor trên một database: Telegram trả lời đôi, manager nhận hai lệnh

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-09
- Nguồn: docs/known-gotchas.md, mục "One PPM per database is a lock the OS holds, never a pid file"
- Rà lại trước: 2027-03-09
- Trạng thái: đang đúng

09/12: tác vụ watchdog chạy hai lần sau reboot, cách 12 giây; khoá bằng file pid để lọt cả hai, nên hai supervisor và hai server chạy trên một `ppm.db` trong 6 phút.
Telegram giao tin cho mọi người đọc: mọi tin được trả lời hai lần, một chat manager nhận hai lệnh khác nhau.
Bài học cho người cài: hậu kiểm luôn đếm **đúng 1 supervisor**; thấy 2 thì báo ngay.
