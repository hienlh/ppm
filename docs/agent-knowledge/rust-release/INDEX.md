# Kiến thức nghề: Gộp nhánh, build, cài và phát hành bản Rust

Thư mục kiến thức của agent (chat e50bd7be). Mỗi bài học một file, có chủ đề, ngày, nguồn, hạn rà lại và trạng thái.
Cách dùng (ppm/473, bộ đo 25/12: "ghi chú gốc có ngày + tìm" thắng các cách chưng cất):
- Trước khi làm việc trong lĩnh vực này: tìm bằng Grep trong thư mục này theo từ khoá, đọc file khớp.
- Tìm 3 lần không thấy thì nói rõ là chưa có, đừng đoán.
- Một điều đổi: sửa file tại chỗ, đổi "Ngày", thêm dòng "Trước là: … (đến ngày …)". Không xoá lịch sử.
- Sau mỗi lỗi được sửa: thêm hoặc sửa một bài học, ghi nguồn (thẻ, chat, lượt).

## Mục lục

### cài HIEN-PC
- [Chỉ cài khi đã có OK và máy rảnh việc nguy hiểm](install-start-conditions.md)
- [Kiểm stage trước khi cài: sha, dấu build, manifest web, ff-only](install-verify-stage.md)
- [Chuẩn bị stage để trả lại bản cũ trước khi cài](install-rollback-stage.md)
- [Chat đang chạy: chỉ chờ chat đang ghi file, chạy git hay publish](install-running-chats-rule.md)
- [Cài bằng WMI tách khỏi lượt; swap tự trả lại bản cũ sau 5 phút không health](install-detached-wmi-swap.md)
- [Restart cắt lượt của chính chat cài: đọc /api/info trước, không swap lần hai](install-restart-cuts-turn.md)
- [Build đổi ghim Claude Agent SDK: dùng swap-beta2-sdk.ps1](install-sdk-pin-change.md)
- [Chỉ đổi web: swap-web.ps1, không restart](install-web-only-swap.md)
- [Hậu kiểm sau cài](install-post-checks.md)
- [Hai supervisor trên một database: Telegram trả lời đôi, manager nhận hai lệnh](install-one-ppm-per-db.md)
- [Windows: PID cha có thể là của tiến trình đã chết — từng làm PPM tắt 11 phút khi nâng cấp](install-windows-parent-pid.md)
- [Sau restart: connector share cũ còn sót làm link /s/… trả 502](install-stale-share-connector.md)

### build Mac
- [Dấu build trong exe: đặt PPM_BUILD_SHA trước khi build, không bao giờ vá byte](build-stamp-never-patch.md)
- [Build Rust chỉ trên Mac, qua lane-send; không bao giờ cargo trên HIEN-PC](mac-build-only.md)

### gate
- [Rules gate: điều kiện chạy, cách chạy tách, đạt khi nào](rules-gate.md)

### dọn dẹp
- [Dọn sau cài, và những thứ không bao giờ xoá](install-cleanup-and-never-delete.md)

### phát hành
- [Quy trình phát hành Rust: build tay trên Mac, publish từ Git Bash của HIEN-PC](release-rust-flow.md)
- [dist-tag npm: latest = stable, rust-beta = beta Rust; next đã bỏ](release-dist-tags.md)
- [Đẩy nhánh ff-only sau khi gộp xanh; không đẩy tag v* trước khi publish](release-push-and-tags.md)
- [Mặc định tăng số patch; minor/major chỉ khi người dùng nói](release-version-bump.md)
- [CHANGELOG: nháp mỗi bản, một dòng mỗi mục, đọc mọi commit từ tag trước](release-changelog.md)
- [Chỉ phát hành code đã commit](release-committed-code-only.md)
- [Các tài liệu phát hành đã cũ cho dòng Rust: đừng làm theo](release-stale-docs.md)

### công cụ
- [Trên HIEN-PC, gõ `bash` trong PowerShell là WSL: gọi Git Bash bằng đường dẫn đầy đủ](windows-bash-is-wsl.md)
