# Windows: PID cha có thể là của tiến trình đã chết — từng làm PPM tắt 11 phút khi nâng cấp

- Chủ đề: cài HIEN-PC
- Ngày: 2026-11-14
- Nguồn: docs/known-gotchas.md, mục "On Windows a parent PID is a claim about a process that may no longer exist…"
- Rà lại trước: 2027-02-12
- Trạng thái: đang đúng

Windows không gán lại cha. Edge, tunnel và supervisor tự thay thế đều vẫn ghi PID của supervisor cũ đã thoát.
Lần nâng cấp 0.25.6 → 0.25.7 (14/11), một lượt quét theo PID cha xếp cả supervisor đang chạy vào "con của server";
dừng server kéo theo nó, PPM tắt 11 phút mà log không nói vì sao.
Bài học cho người cài: sau restart mà health không lên, xem có tiến trình nào bị dừng nhầm; không tự dừng tiến trình theo cây PID cha.
