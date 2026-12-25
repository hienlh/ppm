# Chat đang chạy: chỉ chờ chat đang ghi file, chạy git hay publish

- Chủ đề: cài HIEN-PC
- Ngày: 2026-12-22
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.5 (QL PPM 22/12, ppm/432); thay luật cũ ở memory Claude feedback_check-heavy-jobs-before-ppm-update (11/12)
- Rà lại trước: 2027-03-22
- Trạng thái: đang đúng

Luật hiện hành (22/12, ppm/432): chỉ chờ chat đang **ghi file, chạy git hay publish**. Chat chỉ đọc hoặc đang nghĩ thì được cắt.
Quét 2 lần liên tiếp cách vài giây; ghi danh sách chat (id, project, đang làm gì) ngay trước khi cài.
Công cụ: `busy-chats.ps1` (`D:\ppm-rs-switch`, `-RecentMinutes`).
Thay cho: luật 11/12 "có bất kỳ chat nào đang chạy lượt hay đang canh thì không restart, gửi danh sách cho manager" (nay đã nới).
