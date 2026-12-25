# ppm/475 — Tin của dự án khác tự về đúng QL (thiết kế ngắn, bản 2)

Nhánh `fix/ppm475-cross-project-routing` từ `5a367397c` (0.28.0). Bản 2 thêm (a) nguồn gốc theo nhân quả và (b) lưới an toàn cuối lượt, theo QL 25/12 01:36 UK: ca thật không ai ghi `about.task`, nên mọi thứ cần AI nhớ đều cùng kiểu hỏng với một câu luật.

## Hiện trạng (file:line ở `ppm-server/src`, trước khi sửa)

- `send_to_session` chỉ đi trong một dự án (`collab/send.rs:168`); không có `about` hay dự án đích.
- `message_manager` chỉ QL gọi (`collab/message_manager.rs:110`); phong bì `:36`; ghi `ai_messages` qua `ai_messages/mod.rs:47`.
- Chặn vòng lặp: `ai_messages/pairs.rs` (8 tin liền không có lời anh → dừng cặp), `ai_messages/guard.rs:88` (mức, secret, trùng 1 giờ, 8 tin/giờ), `collab/pair_limit.rs`.
- "Gửi thẳng QL, không được thì nhờ Miu" chỉ có cho thẻ blocked: `ai_messages/blocked.rs:46`.
- Sự kiện chat có sẵn để dựa vào: `Lifecycle::UserMessage` (origin `session` cho tin từ chat khác, chữ còn nguyên khối from-session; `chat/socket.rs:5543`, `assistant/full_mode.rs:87`), `Stream` (tool_use), `TurnEnded` (final_text, outcome).

## Thiết kế (không bảng mới, không migration)

1. **Dự án đích trên tin** — `send_to_session` nhận `for_project` và `about {task, card, chat}`; `session_id` tuỳ chọn khi có `for_project`. Đích = `for_project`, hoặc dự án của `about.task` (`ppm/396` → `ppm`, phải là dự án đã đăng ký). Gửi lên QL của mình (hoặc không ghi chat) mà đích là dự án khác → PPM đưa thẳng tới QL dự án đó, trả `routedTo`. Giao xuống chat khác trong dự án → giao như cũ, khối from-session thêm `forProject` + `about`.
2. **(a) Nguồn gốc theo nhân quả** — `collab/turn_routing.rs` nghe sự kiện chat. Lượt mở bởi tin từ dự án khác (`message_manager`, tin đã route, tin mang `forProject`) nhớ dự án + task của tin đó cho tới hết lượt. Mọi `send_to_session` và `create_session` trong lượt tự mang origin đó, trừ khi chat ghi `for_project`/`about.task` (ghi dự án của mình = giữ ở nhà). Chat con nhận tin mang `forProject` thì lượt của nó cũng có origin, nên báo cáo quay về tự tới đúng QL.
3. **(b) Lưới an toàn cuối lượt** — lượt của QL được chat khác mở, kết thúc `done`, không gọi tool gửi đi nào (`send_to_session`, `message_manager`, `report_to_assistant`, `report_reply`, `message_assistant`, `create_session`), anh không viết gì trong lượt, và chữ cuối lượt nhắc đúng **một** dự án đã đăng ký khác (tên, không phân biệt hoa thường, đứng thành từ riêng; `ppm/396` cũng tính; tên dưới 3 ký tự bỏ qua) → PPM chuyển chữ cuối lượt kèm các tin đã mở lượt (ghi rõ chat nào viết) tới QL dự án đó, phong bì "Passed on by PPM … never an approval". Nhắc nhiều dự án → đưa Miu. Không nhắc dự án nào → không làm gì. So chuỗi, không đoán ý. Projects không có cột "tên hiển thị", nên chỉ so tên.
4. **`collab/route.rs`** — một đường dùng chung cho cả ba (via `route`, `forward`, `auto`): gửi thẳng QL đích qua `message_manager::send_as` (tách từ `send`, nhận cả chat thường); không tới (không có QL, mức `ai_messaging_level` thấp, QL kia nhiều quyền hơn, bị từ chối) → xếp cho Miu (`via route_failed`, `about.forProject`, `about.reason`), trả `handed_to_assistant`.
5. **Đỡ lưng cho QL** — `message_manager` thêm `forward {from}`. Khối from-session kind `routed` ghi ai viết, ai chuyển; `forwardedFrom` trong JSON.
6. **Chặn vòng lặp** — `forward` và `auto` bị từ chối khi chữ đến từ chính dự án đích, hoặc QL đích đã `forward`/`auto` cho mình trong 1 giờ; bị từ chối thì Miu nhận một dòng. Giữ `PAIR_CAP` 8, trùng 1 giờ, 8 tin/giờ.
7. **Miu đọc trạng thái** — `ai_messages_read` hiện "từ (dự án) → QL dự án X [state, via]"; tin `route_failed` vào hàng chờ của Miu như tin QL khác (`wake_source` không đổi).
8. **Không báo QL của người gửi** khi tin được route (QL chốt, bớt thẻ).

## File đã sửa

- Rust mới: `collab/route.rs`, `collab/turn_routing.rs`, `collab/cross_project_routing_tests.rs`.
- Rust sửa: `collab/{send.rs (plan_send + envelope_with), message_manager.rs (send_as, forward, about trong khối), create.rs (origin cho tin giao việc), tools.json, mod.rs}`, `ai_messages/{read_tool.rs, store.rs, mod.rs}` (chú thích, dòng đọc), `main.rs` (khởi động listener).
- Web: `src/shared/chat-from-session.ts` (kind `routed`, header khớp từng byte), `src/web/components/chat/from-session-bubble.tsx` (tên người gửi), `src/web/lib/session-collab-tool-call.ts` + `components/chat/session-collab-tool-card.tsx` (card `send_to_session` "Routed to …", dòng kết quả), `src/web/lib/ppm-tool-summaries-ai-messages.ts` ("Passed on to …", `handed_to_assistant`), `src/web/lib/linked-sessions.ts`.
- Không tool mới; tham số mới có dòng card + test reader.

## Test

Rust `collab/cross_project_routing_tests.rs` (9 ca, dùng hàm thật, id riêng mỗi ca; 2 ca thêm sau review: chờ trả lời không bị route, forward.from lạ bị từ chối):
1. `a_watch_chats_report_on_another_projects_task_reaches_that_projects_manager_by_itself` — about.task / for_project.
2. `the_origin_of_a_turn_follows_what_it_hands_down_and_what_comes_back_up` — (a): QL PPM hỏi nxsys về ppm/396 → QL Nxsys giao QL Slack không ghi gì → QL Slack báo lên không ghi gì → tới QL PPM; ghi `for_project: nxsys` thì ở nhà.
3. `a_manager_that_says_it_is_another_projects_work_and_sends_nothing_is_passed_on` — (b) đúng chữ thật "Việc này thuộc chat quản lý dự án PPM, không phải Nxsys, nên em không làm gì" → tới QL PPM, kèm báo cáo của QL Slack.
4. `a_manager_that_sent_something_is_not_passed_on` — chữ nhắc "PPM" nhưng lượt có `report_to_assistant` → không chuyển.
5. `a_manager_whose_words_name_no_project_is_not_passed_on` — không chuyển, Miu không bị làm phiền.
6. `a_message_that_cannot_reach_its_projects_manager_goes_to_the_assistant` — ppm không có QL: route và forward đều tới Miu.
7. `two_managers_cannot_pass_a_message_back_and_forth` — forward ngược, forward khác trong giờ, và `auto` ngược đều bị chặn; Miu được báo.

Cộng unit test trong `route.rs`, `turn_routing.rs`, `message_manager.rs` (parse forward, about trong khối, header khớp web). Web: `tests/web/from-session-routed-kind.test.ts`, `tests/web/cross-project-routing-cards.test.tsx`.

Chưa chạy Rust: không cargo trên HIEN-PC; cần 1 lượt Mac (`cargo test -p ppm-server collab:: ai_messages::`) + `cargo clippy`.

## Sửa theo review (261225-ppm475-code-review.md)

- C1 clippy: bỏ `send::envelope`, `envelope_for` chỉ còn cho test.
- L1: trả lời cho chat đang `wait: true` chờ mình không bao giờ bị route (`route::plan_send`, `collab_waits.is_waiting`). Test `an_answer_a_manager_waits_for_is_never_routed_away`.
- L2: origin chỉ lấy từ tin **mở** lượt; tin chen vào lượt do anh hay lịch mở không đặt origin.
- L3: so tên chặt hơn: không khớp trong `ppm-rs`, URL, đường dẫn, `ppm.db`; `ppm/396`, "PPM.", "PPM's" vẫn khớp. Vẫn so tên như QL chốt (không giới hạn vào origin/task ref).
- L4: `for_project` của QL cũng qua kiểm vòng lặp; tin đã được chuyển một lần (forward/auto) không bao giờ được PPM tự chuyển tiếp lần hai, mà đưa Miu.
- L5: chỉ tin khối from-session do PPM giao (`deliver_collab` bảo chứng bằng sha256, dùng một lần); khối giả trong prompt thô bị bỏ qua.
- L6: `forward.from` phải là chat của dự án mình, hoặc chat có tin tới mình trong 24 giờ.
- L8: header route đổi thành "because the work it is about is this project's" (Rust + TS + test).
- L9: mọi tool `ppm-sessions` không phải chỉ đọc đều tính là đã hành động (ppm_task_create, report_update…).
- L10: lời anh qua thẻ (`<ppm-user-words-v1>`) tính là anh có mặt.
- L11: tin route tối đa 4000 ký tự như `message_manager`; tin auto cắt về 4000.
- N5–N8: không gọi DB khi không có gì để route; ghi chú `ai_messages_read`; log; lỗi thiếu `session_id` nhắc `for_project`.
- L7 (QL quyết 25/12 02:22 UK): chỉ chat QL tự `for_project`/route tới dự án khác. Chat thường chỉ route được tới dự án mà lượt của nó được mở cho (origin, tức `forProject`/`about.task` QL giao xuống); ngoài ra bị từ chối với lời "báo QL dự án mình; QL chuyển được bằng for_project". Vẫn không báo QL của người gửi, vì đường tin giờ đi qua QL. Test `an_ordinary_chat_routes_only_to_the_project_its_turn_was_opened_for`.
- L3, phần đề nghị chỉ bắn theo task ref/origin: GIỮ như QL chốt (bắn khi chữ cuối nhắc đúng một dự án đăng ký khác). Lý do: ca 01:05 thật chỉ có chữ "PPM" và lượt không có origin, nên thu hẹp thì lưới không bắt được ca cần bắt. Các rào đã đủ: chỉ lượt QL do chat khác mở, không gọi tool hành động, anh không có mặt, đúng một dự án, so tên chặt (không trong URL/đường dẫn/tên gạch nối), chặn vòng lặp, và chỉ chuyển một lần.

## Rủi ro còn lại

- (b) có thể bắn khi QL đã tự xử lý tại chỗ (sửa file, không gửi gì) mà chữ cuối nhắc dự án khác. Hậu quả: một tin thừa, có giới hạn cặp và chặn trùng.
- Origin (a) giữ trong bộ nhớ, mất khi PPM khởi động lại giữa lượt; khi đó còn (b).
- Tin xếp sau một lượt đang chạy có thể được tính vào lượt cũ nếu sự kiện tới lệch thứ tự; chỉ ảnh hưởng (a)/(b) của lượt đó.
