# Quy trình phát hành Rust: build tay trên Mac, publish từ Git Bash của HIEN-PC

- Chủ đề: phát hành
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §2 (cuối) (memory m-3b59cac4)
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

1. Build trên Mac, một job một lúc, theo thứ tự darwin-arm64 → linux-x64 → darwin-x64; đóng gói.
2. Chép tarball về `D:\ppm-rel\<ver>\tarballs`, smoke test.
3. Publish **từ Git Bash của HIEN-PC bằng đường dẫn đầy đủ** (gõ `bash` trong PowerShell là WSL), **sau thẻ OK**.
4. Tag `v*` chỉ đẩy **sau** khi publish xong.
5. npm báo "đang xử lý" 3–15 phút: `npm view` trả E404 ngay sau publish là bình thường, **không đăng lại**.
Script: `scripts/release-darwin.sh`, `scripts/npm-packages.ts --pack`, `scripts/npm-publish.sh` với `NPM_DIST_TAG`, gói theo nền tảng;
xem `plans/reports/release-howto-261216-0144-rust-beta-npm-publish.md`.
