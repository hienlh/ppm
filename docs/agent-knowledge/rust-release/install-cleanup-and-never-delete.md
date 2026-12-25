# Dọn sau cài, và những thứ không bao giờ xoá

- Chủ đề: dọn dẹp
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §1.13; memory Claude feedback_cleanup-after-every-install (thẻ 5fe244cd)
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Người dùng (thẻ 5fe244cd, 17/12): "nhớ dọn dẹp lại sau khi cài xong". Mỗi lượt e2e/gate/cài để lại ~250 MB trên D:; target Mac ~12 GiB mỗi chat.
Cách làm: `cleanup-after-install.ps1` chạy thử, đọc từng dòng, rồi `-Apply` **chỉ khi QL PPM giao** (22/12: "không chạy tổng").
Gỡ worktree: nạp `switch-common.ps1`, `Unlink-ReparsePoints` trước, kiểm đích junction còn nguyên, `git worktree remove --force`, `git worktree prune`, giữ nhánh.
**Không bao giờ xoá:** `D:\ppm-wt\rules-gate-harness`, `rules-gate-harness-v2`, `D:\ppm-wt\web-swap-src`, stage của bản đang chạy và bản trước,
và danh sách trong memory m-7952e92d, m-a278aa9d. Ba thư mục bị lệnh chặn xoá (`D:\ppm-rs-feea0df50-stage`, `D:\ppm-console-host-382-ui2`, `-ui3`) vẫn để nguyên.
