# Sau restart: connector share cũ còn sót làm link /s/… trả 502

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.11 (ppm/388, memory m-13d9b221)
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Tìm `cloudflared.exe` dùng `C:\Users\PC\.ppm\cloudflared-share.yml` mà cha đã chết và cổng gốc không ai nghe; dừng **đúng PID đó**.
Không đụng connector `cloudflared-named-ingress.yml`.
Rồi thử link `https://nxsys.hienle.tech/s/…` 8 lần, hai vòng, tới khi đủ 200 (vòng 1 có thể có 1 lần 502).
