---
phase: 3
title: "Phase 3: narrow-token-leaks"
status: todo
priority: P1
effort: "0.5d"
dependencies: [1]
---

# Phase 3: Chặn lộ token hẹp

## Goal
Chat không đọc được token hẹp của chat khác, kể cả token của Assistant.

## Files
- **Sửa:**
  - `ppm-server/src/tab_tools/mod.rs` (~228-236), `ppm-server/src/specs/mcp.rs` (~72-81), `ppm-server/src/assistant/mcp.rs` (~85-91): file `--mcp-config` tạm của Claude.
  - `ppm-server/src/codex.rs` (~81-93): xem lại env token hẹp có rò vào shell của Codex không.

## Steps
1. **File mcp-config:**
   - Không để header token trong file. Header trỏ tới biến môi trường (`"Authorization": "Bearer ${PPM_TAB_TOOLS_MCP_TOKEN}"`), nếu Claude CLI đang ghim hỗ trợ mở rộng biến env trong `--mcp-config` (kiểm bằng spike trên Mac với CLI đang ghim).
   - Nếu không hỗ trợ: ghi file vào thư mục riêng cho từng tiến trình, rồi xoá ngay sau khi CLI báo MCP đã nối (sự kiện init của SDK).
2. **Codex:** token hẹp trong env của app-server lọt vào shell của nó. Đọc chính sách env của Codex; nếu shell thừa hưởng thì cho token đó chỉ gọi được MCP của chính phiên (đã đúng), và ghi lại.
3. **Assistant:** token của Assistant mạnh hơn (settings, terminal). Không để nó trong env của shell Assistant; chỉ tiến trình MCP client của provider được giữ.

## Tests
- `mcp_config_file_holds_no_token`, hoặc `mcp_config_file_removed_after_connect` tuỳ cách ở bước 1.
- `assistant_token_not_in_shell_env`.
- **Anh vẫn làm được:** e2e chat có dùng tool `ppm-tabs` và `ppm-assistant` vẫn chạy (lượt Mac + một chat thật trên HIEN-PC).

## Có thể vỡ
- Claude CLI đổi cách đọc `--mcp-config` theo phiên bản. Ghim theo SDK đang dùng; ghi gotcha.

## Assistant
Không có.
