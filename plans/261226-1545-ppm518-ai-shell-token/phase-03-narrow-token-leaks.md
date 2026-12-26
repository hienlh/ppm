---
phase: 3
title: "Phase 3: narrow-token-leaks"
status: implemented (chưa build/test, chờ Mac)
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

## Trạng thái
- Đã viết code và test, chưa build (máy này không chạy cargo). Báo cáo: `plans/reports/261226-fullstack-p3-narrow-token-leaks.md`.
- Spike (27/12, Claude CLI 0.3.357 ghim, HOME và CLAUDE_CONFIG_DIR tạm, server giả ở máy): CLI **có** mở rộng `${VAR}` trong header của `--mcp-config` (server nhận `Bearer spike-value-123`).
- Khác kế hoạch (QL đã đồng ý):
  - Vẫn chọn cách "file tạm rồi xoá" cho **mọi** server, không dùng `${VAR}`: biến env của CLI lọt vào mọi shell Bash/PowerShell nó mở, shell gọi thẳng được MCP của PPM. File nằm ở `<PPM dir>/claude-cli-mcp/cli-*/mcp.json`, chỉ được ghi ngay trước khi spawn, xoá khi CLI trả lời `initialize` (hoặc spawn/handshake lỗi); lần thử lại ghi lại đúng đường dẫn đó (`mcp_handoff.rs`).
  - Codex: không dùng `shell_environment_policy` (Codex 0.163 báo lỗi khi trộn `filters` với `exclude` cũ, và override `exclude` thay mất danh sách của anh). Thay vào đó mọi server MCP của PPM (tabs, db, design, sessions, specs, Assistant) nhận token qua `http_headers` trong config của thread, đi qua pipe; app-server không còn biến `PPM_*_MCP_TOKEN` nào.
  - Thêm (không có trong plan): lịch chạy Codex áp machine guard (Bypass giờ mang lệnh về PPM khi guard bật); terminal, Run, script lịch chạy và extension không thừa hưởng `PPM_CHAT_TOKEN`/`PPM_AI_CHAT` của server.
- Cần kiểm trên Mac: chat thật dùng `ppm-tabs` và `ppm-assistant` (Claude và Codex), rollout của Codex không chứa token, `printenv` trong shell Codex không có `PPM_*_MCP_TOKEN`.
