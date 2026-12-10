# ppm/108 — "Chat completed" chỉ khi chat xong và đang chờ anh

## Hiện trạng (main c2d68364)

- Nguồn duy nhất của thông báo `done` từ chat: `Turn::emit_with` nhánh `"done"` (`chat/socket.rs`) gọi
  `chat_notify::on_chat_done_sampled`; nhánh Stop của Cursor gọi `on_chat_done`. Bản port đúng y TS
  (`ws/chat.ts` ~2385): **mọi** turn kết thúc đều đi tới `broadcast("done")`, trừ:
  - chat do AI tạo (`chat_spawns`) mà turn không dừng vì lỗi;
  - turn của extension không xin `notifyOnDone`;
  - turn `Internal` (group chat, prompt schedule cũ);
  - `done_suppressed`: Telegram bridge đang trả lời, wake turn của Assistant, spec hold.
- Không quan tâm ai mở turn: báo cáo qua `send_to_session` (origin `session`), schedule của session (trace ghi
  origin `session`, clientMessageId `schedule-…`), tin `ppm_ui`, news, watch, CLI tự chạy tiếp sau background task
  — tất cả đều gửi.
- Không quan tâm chat còn việc: gửi cả khi còn background task (`running_tasks`), còn tin xếp hàng, còn thẻ đang chờ.
  Thẻ còn chờ còn tệ hơn: `done` dùng chung slot chờ theo session với approval, nên nó **huỷ** thông báo approval
  đang chờ delay.
- Dispatcher (`notifications/dispatcher.rs`) có đủ phần TS: chờ `delay_seconds` (mặc định 60, live không đổi),
  mỗi session một thông báo đang chờ (mới thay cũ), rồi hỏi `still_unseen` = `session_unread.count > 0`. Nhưng:
  - mỗi `done` lại tăng unread, nên chat chưa mở thì luôn "unseen" → mỗi turn cách nhau > delay là một thông báo;
  - chat chạy lại trong lúc delay **không** huỷ thông báo đang chờ (chỉ một `done` mới thay nó).
- "error" không phải loại riêng: turn dừng vì lỗi đi qua `done` với tiêu đề "Chat stopped", cùng lỗi trên.
- Watch của Assistant cũng gửi kind `done` (`assistant/startup.rs`, `watch-push.ts`): đó là thông báo anh tự đặt,
  không qua chat turn, không đổi.

### Số đo (log + `notification_feed`, bản sao chỉ đọc)

- 13:00–16:45 (+07) 10-12: **63** "Chat completed" (feed 63, log 62), không phải ~970. 1307 là cả file log
  từ 12-05; từ 12-09 13:00 tới 16:45 hôm nay là 430 (feed).
- Trace cùng cửa sổ: 237 turn kết thúc; 132 turn mở bởi origin `session` (báo cáo + schedule 15 phút), 87 bởi `ws`.

## Luật mới

Một `DoneGate` cho mỗi chat (giữ trong actor, `chat_notify.rs`):

1. **Đang chờ anh**: cờ `owed` bật khi một tin của anh (`TurnOrigin::is_user`: gõ trong PPM — web, app — hoặc
   Telegram) đi vào provider (`Turn::trace_message`). Turn chỉ do chat khác, PPM (`ppm_ui`, news, wake/watch của
   Assistant), schedule, extension mở thì không bật cờ → không có "done".
2. **Idle thật** lúc turn kết thúc: không còn tin xếp hàng (`queue_ready`), không còn background task
   (`running_tasks`: shell nền, subagent nền, Monitor), không còn thẻ chờ (thẻ có thông báo question/approval riêng).
   Không thoả → bỏ qua turn này, cờ vẫn giữ → turn cuối của chuỗi sẽ gửi.
3. **Vẫn đúng sau delay**: mỗi lần chat chạy lại (phase rời idle, `turn_started`, text/tool của turn mới) tăng số
   `runs`; lúc hết delay nếu `runs` đổi → huỷ (không gửi, cờ giữ). Chat đã được đọc (unread = 0) → huỷ và tắt cờ.
4. **Gộp**: gửi xong hoặc đã đọc → tắt cờ. Mỗi lần anh nhắn tối đa một "Chat completed", dù chuỗi có nhiều turn
   con, báo cáo từ chat khác hay background chạy tiếp.
5. **Dừng vì lỗi** ("Chat stopped": Max Turns, rate limit, mất session) vẫn báo dù ai mở turn — chat không tự đi
   tiếp được, phải có anh — nhưng vẫn phải idle và qua kiểm tra delay/đọc như trên.
6. Giữ nguyên: chat do AI tạo, extension, `Internal`, `done_suppressed`, unread badge (vẫn tăng mỗi turn), các loại
   question/approval/collab_approval/memory/schedule/spec_review, watch push của Assistant.

### Lựa chọn và lý do

- "Turn kết thúc bằng câu hỏi": chỉ tính câu hỏi/thẻ thật (AskUserQuestion, approval) — chúng đã có thông báo
  riêng, nên `done` không gửi chồng (và không còn huỷ thông báo thẻ). Không đoán câu hỏi từ chữ (dấu "?"):
  manager chat hay kết thúc bằng câu hỏi tu từ, sẽ ồn lại.
- Schedule của session: mặc định **không** báo (đây là nguồn ồn lớn nhất: lịch 15 phút). Schedule cần báo đã có
  kind `schedule` / `send_to_session` tới anh qua Telegram.
- "watch" trong ppm-rs là wake turn của Assistant (`_watchTurn`), không phải người → không bật cờ.
- Lời anh trả lời thẻ trên Telegram được chuyển vào manager chat với origin `session` (`deliver_user_words`): không
  bật cờ, vì câu trả lời đã quay về Telegram qua card follow-up.
- Stop (Cursor) đi qua cùng luật.

## Ước tính với log hôm nay

Mô phỏng trên trace + feed (`~/.cache/p108/sim.py`, delay 60 s, "đã đọc" = feed cũ không có dòng lúc đó):

| Cửa sổ | Luật cũ | Luật mới |
|---|---|---|
| 10-12 13:00–16:45 | 63 | ~12 |
| 12-09 13:00 → 12-10 16:45 | 430 | ~81 |

Phần lớn bị bỏ vì turn không do anh mở (158 turn trong cửa sổ hôm nay), số còn lại vì chat chạy lại trong delay.

## Test

- Unit (`chat_notify.rs`): từng nhánh của `DoneGate` (chưa nhắn, xếp hàng, background, thẻ, lỗi, chạy lại, gộp, đọc).
- Tích hợp (`chat/socket_notify_done_tests.rs`, actor thật + CLI giả, delay 1 s): chuỗi turn có background của anh
  → đúng 1; chỉ nhận báo cáo từ chat khác → 0; chạy lại trong delay → 0 lúc hết delay (và đúng 1 khi chuỗi xong).
