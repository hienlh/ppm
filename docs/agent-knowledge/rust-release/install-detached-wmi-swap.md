# Cài bằng WMI tách khỏi lượt; swap tự trả lại bản cũ sau 5 phút không health

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.6
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

`Invoke-CimMethod Win32_Process Create` chạy
`powershell -File D:\ppm-rs-switch\swap-beta2.ps1 -NewExe <stage>\ppm-server.exe -StageDir <stage> -Reason <không có dấu cách>`.
Script giữ `ppm-prev.exe`, `web.pre-beta2-<stamp>`, `ppm-walk.pre-beta2-<stamp>.exe`; 5 phút không health 200 thì tự trả lại bản cũ.
Kết quả ở `swap-result.txt` và `swap.log`; file kết quả có thể chưa ghi xong tới ~3 phút sau restart.
