# Dấu build trong exe: đặt PPM_BUILD_SHA trước khi build, không bao giờ vá byte

- Chủ đề: build Mac
- Ngày: 2026-12-17
- Nguồn: memory Claude feedback_never-patch-exe-build-stamp (17/12, a6b1abd29)
- Rà lại trước: 2027-03-17
- Trạng thái: đang đúng

Ngày 17/12 một chat vá chuỗi commit trong exe thay vì build lại. 8 ký tự cuối của dấu build còn được biên dịch thành hằng số,
nên `/api/info` báo một commit không tồn tại. Một exe như vậy không được dùng để tag hay publish.
Cách làm: brief cho người build phải đặt `PPM_BUILD_SHA=<tip>` trước khi cross-build; tip đổi thì build lại (khoảng 13 phút với build tăng dần).
