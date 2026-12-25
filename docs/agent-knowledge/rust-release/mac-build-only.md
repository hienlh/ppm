# Build Rust chỉ trên Mac, qua lane-send; không bao giờ cargo trên HIEN-PC

- Chủ đề: build Mac
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1, §1.14, §3; .ppm/child.md
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Mọi `cargo build/check/test/clippy` của ppm-server chạy trên Mac (`ssh.exe hienlh@100.84.122.101` từ PowerShell).
Dùng làn `lane.sh` qua `lane-send.ps1` (ppm/338); script cũ của 9a151044 đã bỏ.
Tối đa 2 cargo trên Mac; kiểm đĩa Mac trước (dừng nếu dưới 5 GB).
