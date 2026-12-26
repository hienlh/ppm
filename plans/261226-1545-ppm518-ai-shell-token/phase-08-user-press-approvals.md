---
phase: 8
title: "Phase 8: user-press-approvals"
status: todo
priority: P1
effort: "1d"
dependencies: [5, 6, 7]
---

# Phase 8: Thẻ duyệt chỉ nhận lần bấm của người

## Goal
Lần bấm trên thẻ duyệt chỉ được tính là "anh bấm" khi đến từ socket có phiên thiết bị, hoặc từ Telegram. Service token và chat token không trả lời được thẻ. Đây là sửa đúng gốc cho lớp lỗ của ppm/513 (nhánh `fix/ppm513-paper-ws-sign` giữ làm tham khảo; dùng lại test socket thật trong `papers/ws_signing_tests.rs`).

## Files
- **Sửa:**
  - `ppm-server/src/chat/socket.rs`: `upgrade` ghi Caller của socket; khi có `approval_response` (~5003) thì chỉ nhận lúc Caller là `Device`;
  - `ppm-server/src/assistant/approval_broker.rs` (`settle` ghi kênh `ws_device`);
  - `ppm-server/src/papers/store.rs`: `SIGNING_CHANNELS = ["ws_device","telegram"]`; giấy cũ `ws` vẫn dùng được;
  - route `POST /api/assistant/cards/:id/answer` (`assistant_card`): chỉ nhận phiên thiết bị;
  - collab và các approval HTTP khác: cùng luật.
- **Không đụng** `papers/target_shell.rs`.

## Steps
1. Socket không có phiên thiết bị thì vẫn xem được thẻ. Bấm Allow thì nhận `approval_stale` kèm lời "Đăng nhập PPM trên thiết bị này để duyệt". Deny vẫn được nhận.
2. `reviewInPpm` và `alwaysAsk` đòi `ws_device`; thẻ thường cũng đòi `ws_device`, vì sau phase 6 mọi trình duyệt đều có phiên thiết bị. Như vậy không thêm bước nào cho anh.
3. `ppm chat resume` ở terminal của anh (service token) vẫn xem được turn, nhưng không trả lời thẻ, và in ra hướng dẫn "trả lời trong PPM hoặc trên Telegram".

## Tests
- Chuyển `papers/ws_signing_tests.rs` sang nhánh này:
  - token-only / service-token / chat-token bấm Allow qua socket: không ký, không duyệt;
  - phiên thiết bị bấm: ký và duyệt;
  - Telegram: ký và duyệt.
- `assistant_card_route_needs_device_session`.
- `provider_tool_card_answer_needs_device_session` (thẻ Bash).
- **Anh vẫn làm được:** e2e trên Windows: bấm Allow một thẻ Bash, một thẻ ký giấy, một thẻ `reviewInPpm` trong PPM; bấm trên Telegram.

## Có thể vỡ
- Test đang trả lời thẻ bằng token qua socket (socket_internal_tests, smart tests…) phải tạo phiên thiết bị.
- Extension tự trả lời thẻ (hết giờ, extension timeouts): giữ đường nội bộ, không qua socket.

## Assistant
Không có tool mới. `chat_answer_approval` của Assistant vẫn là "assistant" và không bao giờ tính là anh bấm.
