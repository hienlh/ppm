# Đẩy nhánh ff-only sau khi gộp xanh; không đẩy tag v* trước khi publish

- Chủ đề: phát hành
- Ngày: 2026-12-14
- Nguồn: memory Claude feedback_merge-to-main-local-only (cập nhật 14/12, thẻ 7f4f6217)
- Rà lại trước: 2027-03-14
- Trạng thái: đang đúng

Người dùng (thẻ 7f4f6217, 14/12) chọn đẩy nhánh lên origin ngay sau mỗi lần gộp đã qua test, để code không chỉ nằm trên HIEN-PC.
Chỉ fast-forward, không tag: đẩy tag `v*` sẽ kích hoạt publish.yml, nên tag phát hành chỉ đẩy sau khi người dùng publish npm.
Lưu ý: việc đẩy và gộp vẫn cần OK do QL PPM chuyển (xem luật của vai).
