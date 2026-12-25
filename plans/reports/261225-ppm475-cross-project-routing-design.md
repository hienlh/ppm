# ppm/475 — Tin của dự án khác tự về đúng QL (thiết kế ngắn)

Nhánh `fix/ppm475-cross-project-routing` từ `5a367397c` (0.28.0). Chưa sửa code; chỉ có test (đỏ).

## Hiện trạng (đọc code, file:line ở `ppm-server/src`)

- `send_to_session` chỉ đi trong một dự án: `collab/send.rs:168` từ chối chat của dự án khác. Không có trường `about` hay dự án đích.
- `message_manager` chỉ QL gọi được: `collab/message_manager.rs:110` (`manager_for_session`), tới QL dự án khác qua `target_manager` (`:20`). Phong bì from-session ở `:36`, ghi `ai_messages` qua `ai_messages::enqueue` (`ai_messages/mod.rs:47`).
- Chặn vòng lặp hiện có: `ai_messages/pairs.rs` (8 tin liền giữa hai chat không có lời anh → dừng cặp, chỉ anh mở), `ai_messages/guard.rs:88` (mức `ai_messaging_level`, secret, trùng trong 1 giờ, 8 tin/giờ mỗi chat), `collab/pair_limit.rs` (giới hạn cặp trong một dự án).
- Đường "không tới thì nhờ Miu" đã có, nhưng chỉ cho thẻ blocked: `ai_messages/blocked.rs:46` `hand_inner` thử gửi thẳng QL kia, không được thì `message_assistant::hand_needs` (`ai_messages/message_assistant.rs:169`) xếp tin cho Miu với `about.forProject`.
- Việc canh hộ không có bản ghi nào: ca 25/12 là Miu gửi QL Nxsys bằng `send_to_session` (Assistant → QL, `collab/send.rs:349`, không ghi `ai_messages`), QL Nxsys giao lại QL Slack bằng lời. Dự án đích chỉ nằm trong chữ, nên mất ở bước QL Nxsys.

## Thay đổi (cách nhỏ nhất, không bảng mới, không migration)

1. **Dự án đích trên tin** — `send_to_session` nhận thêm `about {task, card, chat}` (giống `message_manager`) và `for_project`; `session_id` thành tuỳ chọn khi có `for_project`. Dự án đích = `for_project`, hoặc phần trước `/` của `about.task` (`ppm/396` → `ppm`), phải là dự án đã đăng ký. Mã chữ không bao giờ được đoán.
   - Đích là dự án khác → PPM không giao cho chat trong dự án, mà gọi `route::deliver` (mới) tới QL dự án đích. Kết quả trả `routedTo {project, state, messageId}`.
   - Đích là chính dự án mình nhưng tin mang `about.task` của dự án khác (QL Nxsys giao việc canh cho QL Slack) → giao bình thường, phong bì thêm `forProject` + `about` vào meta và một câu "kết quả gửi với about này, PPM tự đưa tới QL dự án đó". Đây là chỗ "việc canh hộ lưu sẵn dự án": nằm trên tin giao việc, không cần bảng riêng.
2. **`collab/route.rs` (mới, ~150 dòng)**: tổng quát hoá `blocked::hand_inner`. Người gửi là chat bất kỳ (`from_kind = "session"`). Thử gửi thẳng QL đích bằng `message_manager::send` (tách phần "người gửi phải là QL" ra để nhận chat thường). Không được (dự án không có QL, mức `ai_messaging_level` < managers, QL đích nhiều quyền hơn, bị từ chối, giao lỗi) → xếp cho Miu (`to_kind assistant`, `via route_failed`, `about.forProject`), trả `state handed_to_assistant`. Người gửi không phải tự xử lý lỗi.
3. **Đỡ lưng cho QL**: `message_manager` thêm `forward {from: <chat id>}` = "không phải việc dự án này, chuyển cho X". Phong bì ghi ai viết (chat `from`, dự án của nó) và ai chuyển, vẫn là "another AI… never an approval". Ghi `ai_messages` `via forward`, `about.forwardedFrom`. Không tới → Miu như mục 2.
4. **Chặn vòng lặp** (thêm vào `guard`/`route`): forward bị từ chối khi chat viết ra nó thuộc dự án đích ("nó đến từ đó"), hoặc QL đích đã forward cho mình trong 1 giờ qua. Bị từ chối thì Miu nhận một dòng (tin không ai nhận) để anh biết. Giữ nguyên `PAIR_CAP` 8, trùng 1 giờ, 8 tin/giờ.
5. **Assistant đọc trạng thái**: không cần bảng mới; `ai_messages` đã có `state`/`via`/`about`. `ai_messages_read` (`ai_messages/read_tool.rs:39`) đổi dòng thành "từ → tới [state, via]" thay vì luôn "→ you"; `wake_source.rs` thêm lời cho tin `route_failed`.

## File sẽ sửa

- Rust: `collab/route.rs` (mới), `collab/send.rs`, `collab/message_manager.rs`, `collab/tools.json` (schema + mô tả send_to_session, message_manager), `ai_messages/{guard,store,read_tool,wake_source}.rs` (from_kind `session`, via mới), `chat/allowed_tools.rs` nếu mô tả thay đổi.
- Web: `src/shared/chat-from-session.ts` (header cho tin route/forward, khớp từng byte với Rust), `src/web/lib/ppm-tool-summaries-ai-messages.ts` (dòng card `message_manager` forward), `src/web/lib/session-collab-tool-call.ts` (card `send_to_session`: "→ QL ppm (đã chuyển)" / "→ Miu (không tới)").
- Card: không có tool mới; tham số mới có dòng card + unit test reader (kết quả thật, lỗi, kết quả lạ). Gate card chạy `tests/unit/web/ppm-tool-card-coverage.test.ts` của nhánh Rust (file này chưa có ở `5a367397c`; có từ ppm/396 wave 1b).

## Test (đã commit, đỏ cho tới khi sửa) — `ppm-server/src/collab/cross_project_routing_tests.rs`

1. `a_watch_chats_report_on_another_projects_task_reaches_that_projects_manager_by_itself` — ca 01:05: QL Nxsys giao việc canh có `about.task ppm/396` → QL Slack thấy `forProject ppm`; QL Slack báo QL Nxsys với about đó → tin tới QL PPM (from-session ghi QL Slack, nxsys, crossProject), QL Nxsys không nhận gì, `ai_messages` có dòng `via route, delivered`. Thêm ca `for_project` không `session_id`.
2. `a_message_that_cannot_reach_its_projects_manager_goes_to_the_assistant` — ppm không có QL: tin route và tin forward đều thành dòng chờ Miu (`forProject ppm`, `forwardedFrom`).
3. `two_managers_cannot_pass_a_message_back_and_forth` — QL Nxsys forward sang ppm được; QL PPM forward ngược (cùng chat viết, hoặc tin khác trong giờ) bị từ chối, QL Nxsys không nhận gì, Miu có dòng.

Chưa chạy: không cargo trên HIEN-PC. Test chỉ dùng hàm có sẵn (`send::call`, `message_manager::call`, `store::list`), nên biên dịch được và đỏ lúc chạy (trường mới hiện bị bỏ qua hoặc từ chối).

## Ước lượng

Rust ~1 ngày (route.rs + tách sender của message_manager + loop check + tests xanh), web ~0.5 ngày (header + 2 card + test), 1 lượt Mac cho `cargo test collab::cross_project_routing ai_messages message_manager send`. Không cần migration.

## Câu hỏi còn mở

- Phần tất định vẫn cần chat giao việc chép `about.task` khi giao xuống (QL Nxsys → QL Slack). Nếu QL quên, chỉ còn đỡ lưng (forward). Có muốn PPM tự chép `about` của tin cross-project gần nhất mà QL nhận sang tin giao việc kế tiếp? Em không đề xuất: đó là đoán.
- Tin route có nên báo một dòng cho QL của người gửi (QL Nxsys) không? Thiết kế hiện tại: không (tránh tốn lượt); kết quả tool và `ai_messages` đủ để tra.
