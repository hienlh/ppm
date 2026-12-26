---
phase: 1
title: "Phase 1: chat-cli-token"
status: implemented (chưa build/test, chờ Mac)
priority: P1
effort: "1d"
dependencies: []
---

# Phase 1: Chat token cho shell AI

## Goal
Mỗi chat AI (Claude, Codex, Antigravity, Assistant) nhận một chat token riêng qua env (`PPM_CHAT_TOKEN`). Server nhận token này chỉ ở một danh sách route nhỏ, không bao giờ ở socket chat và không bao giờ cho trả lời thẻ.

## Files
- **Sửa:**
  - `ppm-server/src/tab_tools/mod.rs` (dùng lại kho `Tokens`: gắn với phiên, lưu dạng hash, thu hồi khi xoá chat, theo chat khi đổi tên), hoặc tách module mới `ppm-server/src/chat_token.rs` dùng chung `assistant/mcp_tokens.rs`;
  - `ppm-server/src/chat/claude_env.rs`, `ppm-server/src/codex.rs` (env app-server), `ppm-server/src/antigravity/connection.rs` (allowlist env), `ppm-server/src/main.rs` (`assistant_shell_env`, ~246): thêm `PPM_CHAT_TOKEN`;
  - `ppm-server/src/api.rs` (`protect` ~91): nhận chat token, đối chiếu danh sách route; `ws_authorized` ~507 và `chat/socket.rs` `upgrade` ~3630: từ chối chat token.
- **Tạo:** `ppm-server/src/chat_token_routes.rs` (danh sách route cho phép, có comment lý do từng dòng), kèm test.

## Steps
1. **Mint:** mint khi tiến trình provider khởi động cho phiên đó (cùng chỗ mint token tab-tools). Thu hồi khi xoá chat hoặc khi tiến trình kết thúc. Token mang `session_id` và `project`.
2. **Danh sách route ban đầu,** chỉ các việc chat vẫn phải làm qua CLI sau phase 4:
   - đọc chat của chính nó (list, turns, changes);
   - `ext` list/run;
   - `git` worktree/rebase/tags;
   - `design` list/create;
   - `logs` của project nó;
   - `cli/hello`.
   Mọi route khác trả 403 "this needs the user: use the PPM tool <x>". Route nhận `{project}` thì chỉ project của chính nó.
3. **Socket:** `/ws/*` từ chối chat token, kể cả `/ws/global`. `ppm chat send/resume` trong chat AI chuyển sang tool (phase 4).
4. **Header nhận diện:** request mang chat token được gắn `Caller::Chat{session}` trong request extensions. Các chỗ đang đọc `X-PPM-AI-Chat` thì đọc Caller thay vào; header vẫn giữ cho tương thích.

## Tests (chứng minh)
- `chat_token_reaches_only_its_routes`: mọi route trong router, ngoài danh sách, trả 403 với chat token và 200/2xx với token chính. Test duyệt bảng route thật, để route mới nào quên xếp hạng thì test đỏ.
- `chat_token_cannot_open_any_socket`: `/ws/global`, `/ws/project/x/chat/y`, terminal, lsp đều trả 401.
- `chat_token_cannot_reach_another_project`.
- `revoked_on_chat_delete` và `revoked_when_process_ends`.
- **Anh vẫn làm được:** test cũ với token chính giữ xanh. Thêm một test CLI ở terminal thường (không có `PPM_CHAT_TOKEN`) đi đường cũ.

## Có thể vỡ
- Extension chạy trong chat (`ppm-ext`) có token riêng, không đổi.
- Hook PreToolUse/command approvals: không đổi.
- Lệnh `ppm` mà chat đang dùng ngoài danh sách sẽ bị 403: phase 4 thêm tool thay thế trước khi bật.
- Thăng trên Linux: không khác.

## Assistant
Không có setting mới. Danh sách route là code, không phải setting (YAGNI).

## Trạng thái
- Đã viết code và test, chưa build (máy này không chạy cargo). Báo cáo: `plans/reports/261226-fullstack-p1-chat-cli-token.md`.
- Khác kế hoạch: module là `chat_cli_token.rs` / `chat_cli_token_routes.rs` (không phải `chat_token_routes.rs`); `cli/hello` không cần trong danh sách vì route đó nằm ngoài `protect`; header `X-PPM-AI-Chat` chưa đổi sang `Caller` (để phase sau).
