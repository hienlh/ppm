---
phase: 4
title: "Phase 4: mcp-replacements-and-cards"
status: implemented (chưa build/test, chờ Mac)
priority: P1
effort: "1.5d"
dependencies: [1]
---

# Phase 4: Tool MCP thay CLI, thẻ, instructions

## Goal
Những việc chat còn được dặn làm bằng CLI có tool MCP thay thế, có thẻ, có tool cho Assistant. Instructions bỏ lời dặn dùng CLI cho các việc đó.

## Tool mới (ppm-sessions, mọi chat)
| Tool | Việc | Mức bảo vệ khi chat gọi | Assistant |
|---|---|---|---|
| `ext_list` | Liệt kê extension | direct | direct |
| `ext_run` | Chạy lệnh của extension | card (như `ppm ext run` cần duyệt hôm nay) | card |
| `ext_install` | Cài extension | card | card |
| `git_worktree` | Tạo/xoá worktree, rebase, tag cục bộ trên repo của project | card khi xoá hoặc rebase; direct khi tạo | như chat |
| `design_create` | Tạo design | direct | direct |
| `chat_send` / thay `ppm chat send` | Đã có `send_to_session` | — | — |
| `session_stop` | Dừng turn đang chạy của một chat do chính chat gọi mở ra (hoặc chat con của nó, theo `spawnedBy`). Thay `ppm chat stop`, vì luật đã ghi: dừng chat thử qua PPM, không kill PID | direct với chat con/cháu của mình; chat khác: từ chối | Assistant đã có `chat_stop` (card), giữ nguyên |
| `session_delete` | Xoá một chat do chính chat gọi mở ra (hoặc chat con của nó). Thay `ppm chat delete` | direct với chat con/cháu của mình; chat khác: từ chối | Assistant đã có `chat_delete` (card), giữ nguyên |

Lý do: P2 làm `ppm chat stop` từ chối trong chat AI (vì đi qua socket), còn `ppm chat delete` dùng route không có trong danh sách của chat token. Hai tool này phải có trong cùng bản với P2, để phần 1 chỉ được cài khi đã xong P4. Lịch chạy dạng script không bị ảnh hưởng: script không mang `PPM_AI_CHAT`/`PPM_CHAT_TOKEN` (schedules/script/process.rs ~230), nên `ppm` trong script vẫn đi đường cũ.

## Files
- **Sửa:**
  - `ppm-server/src/collab/tools.json` cùng tool list của sessions server;
  - `ppm-server/src/assistant/cli_reference.rs` (`TOOLS_INSTEAD_OF_CLI` ~76-108);
  - `ppm-server/src/assistant/instructions/approval.md` (~75), `ppm-server/src/assistant/instructions/ops.md` (~46-48), `ppm-server/src/collab/create.rs` (~297), `assets/skills/ppm/SKILL.md` (~42).
- **Thẻ (quy định "Every PPM tool gets a card"):**
  - sửa `src/web/lib/ppm-tool-summaries-sessions.ts`;
  - nếu cần thì sửa `src/web/lib/ppm-tool-call.ts`;
  - chạy test coverage thẻ của nhánh Rust (khác file với test bên TS main).
- **Tạo:** `ppm-server/src/collab/ext_tools.rs`, `ppm-server/src/collab/git_worktree_tools.rs` (mỗi file < 200 dòng).

## Steps
1. Viết tool, dùng lại logic sẵn có của các route CLI (gọi hàm, không gọi HTTP).
2. Thêm thẻ: dòng tóm tắt đọc từ input/output; các trạng thái running, done, failed, stopped; nút mở khi tool nêu tên một chat.
3. Sửa instructions và skill export. Chạy test golden của instructions (`RECORD_INSTRUCTION_GOLDEN=1` trên Mac) khi `assistant/instructions/*.md` đổi.
4. Sau khi tool có rồi mới thu hẹp danh sách route của chat token ở phase 1 (bỏ ext/git/design khỏi danh sách nếu tool đủ).

## Tests
- Test đơn vị cho từng tool: output thật, lỗi, output lạ.
- Test coverage thẻ xanh.
- e2e `tests/e2e/ppm-tool-cards-e2e.mjs` cho tool mới, trên desktop và trên điện thoại 390px (HIEN-PC, giữ bộ nhớ commit > 10 GB).

## Có thể vỡ
- Instructions golden phải ghi lại.
- Skill `ppm` export cho người khác.

## Assistant
Bảng trên.

## Trạng thái
- Đã viết code và test, chưa build (máy này không chạy cargo, bun test, tsc). Báo cáo: `plans/reports/261227-fullstack-p4-mcp-tools-cards.md`.
- 7 tool trên `ppm-sessions` (`collab/cli_tools.rs`, `ext_tools.rs`, `git_worktree_tools.rs`, `session_control_tools.rs`), gọi route thật trong tiến trình. Thẻ duyệt mới `kind: "tool_action"` (không Full mode, không nhớ), đọc được ở web, Telegram và bản sao của Assistant.
- Khác kế hoạch:
  - `git_worktree`: card cả khi `prune` và `tag` (bảng ghi "card khi xoá hoặc rebase"; chỉ dẫn của QL thêm prune, tag).
  - Server `ppm-sessions` giờ gắn cho **mọi** chat (trước chỉ khi bật một tool session): tool thay CLI phải có ở chat mặc định. `collab::any_enabled` luôn đúng; 2 test cũ đổi theo.
  - Danh sách route của chat token còn 4 (logs issues + 3 route chat changes). Bỏ cả `GET designs` (design list), như chỉ dẫn.
  - Thêm (QL yêu cầu giữa chừng): terminal do `run_in_terminal` của chat mở mang `PPM_CHAT_TOKEN` của chat đó suốt đời terminal. Terminal người dùng mở, và `terminal_type` của Assistant, không đổi.
  - e2e `tests/e2e/ppm-tool-cards-e2e.mjs` chưa có trên nhánh Rust: viết mới theo mẫu `card-open-chat-e2e.mjs`.
- Vòng 2 (QL quyết, 27/12):
  - Không thêm thẻ nơi lệnh CLI không có: `ext_run`, `ext_install`, `git_worktree` remove/prune/continue/abort/tag chạy thẳng khi chat ở Bypass (cả turn không người), mode khác thì thẻ; Assistant theo Full mode như với lệnh Bash tương ứng, `ext_install` luôn hỏi.
  - Assistant giữ chat token chặt. Báo cáo liệt kê mọi nhóm lệnh `ppm` giờ 403 với tool thay hoặc mục "cần quyết định"; instructions và `ppm_cli_reference` nói rõ shell chỉ còn `ppm logs issues` qua server.
  - Đo context: chat mặc định thêm ~8 775 ký tự (~2 194 token), 7 tool mới ~5 123 ký tự (~1 281 token).
- Vòng 4 (QL quyết): Assistant có thêm `console_host_off` (card, luôn hỏi kể cả Full mode), `account_set_enabled` và `account_pick` (card), `jira_config_test` (direct); đếm dùng `ppm` 14 ngày ghi trong báo cáo; ẩn `paper_use`/`blind_check_submit` hoãn (không có dấu hiệu "đang giữ giấy" lúc liệt kê tool).
- Cần trên Mac: `cargo test` (bộ lọc trong báo cáo), ghi lại golden instructions (`RECORD_INSTRUCTION_GOLDEN=1`), `bun test tests/unit/web`, `tsc`, e2e.
