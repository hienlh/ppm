// Sweep: every method/route pair docs/p1-p7-route-coverage.md listed as 501 (GAP-501) or 405 (405-FALSE-GREEN) and that belongs to
// P1-P7 (the account credential endpoints are P10, the Clawbot ones P8, query-audit P9) is sent to both servers. Each must now be
// answered by a handler on ppm-rs: neither 501 nor 405. The per-route behaviour is paired in the other basic-*.mjs suites; this
// only proves no listed pair is left unmounted.
import { call, check, finish } from "/contracts/basic-lib.mjs";

const rows = `
DELETE /api/approval-rules/x
DELETE /api/mcp-auth/flows/x
DELETE /api/project/p/chat/sessions
DELETE /api/project/p/chat/sessions/x
DELETE /api/project/p/chat/sessions/x/pin
DELETE /api/project/p/chat/sessions/x/tag
DELETE /api/project/p/chat/slash-items/cache
DELETE /api/project/p/chat/uploads/x
DELETE /api/project/p/tags/x
DELETE /api/projects/x
DELETE /api/projects/x/image
DELETE /api/settings/approval-rules
DELETE /api/settings/mcp/x
DELETE /api/settings/themes/x
DELETE /api/tab-tools-mcp
GET /api/approval-rules
GET /api/chat/sessions/status
GET /api/mcp-auth/callback
GET /api/mcp-auth/flows/x
GET /api/mcp-auth/status
GET /api/project/p/chat/pre-compact-messages
GET /api/project/p/chat/providers/claude/models
GET /api/project/p/chat/search
GET /api/project/p/chat/sessions/x/context-usage
GET /api/project/p/chat/sessions/x/debug
GET /api/project/p/chat/sessions/x/export.md
GET /api/project/p/chat/sessions/x/file-changes/diff
GET /api/project/p/chat/sessions/x/file-changes/turns
GET /api/project/p/chat/sessions/x/images
GET /api/project/p/chat/sessions/x/tasks
GET /api/project/p/chat/sessions/x/turns
GET /api/project/p/chat/sessions/x/turns/x
GET /api/project/p/chat/sessions/x/turn-window
GET /api/project/p/chat/sessions/x/usage
GET /api/project/p/chat/sessions/running
GET /api/project/p/chat/uploads/x
GET /api/projects/last-clone-dir
GET /api/projects/x/image
GET /api/projects/suggest-dirs
GET /api/settings/ai/providers/antigravity/account
GET /api/settings/ai/providers/x/effort-status
GET /api/settings/ai/providers/x/models
GET /api/settings/ai/providers/status
GET /api/settings/mcp/import/preview
GET /api/settings/mcp/x
GET /api/system/app-icon/x
GET /api/system/event-loop
GET /api/system/hardware
GET /api/system/host
GET /api/system/resources
GET /api/system/resources/process/1
GET /api/system/services
GET /api/system/services/user/x
GET /api/tab-tools-mcp
HEAD /api/tab-tools-mcp
OPTIONS /api/tab-tools-mcp
PATCH /api/project/p/chat/sessions/bulk-tag
PATCH /api/project/p/chat/sessions/x
PATCH /api/project/p/chat/sessions/x/tag
PATCH /api/project/p/tags/default-tag
PATCH /api/project/p/tags/x
PATCH /api/projects/x
PATCH /api/projects/x/color
PATCH /api/projects/reorder
PATCH /api/settings/themes/x
PATCH /api/tab-tools-mcp
POST /api/chat/sessions/read
POST /api/mcp-auth/flows/x/callback
POST /api/mcp-auth/flows/x/confirm
POST /api/mcp-auth/start
POST /api/project/p/chat/prewarm
POST /api/project/p/chat/sessions/x/cancel
POST /api/project/p/chat/sessions/x/file-changes
POST /api/project/p/chat/sessions/x/file-changes/answer
POST /api/project/p/chat/sessions/x/file-changes/revert-turn
POST /api/project/p/chat/sessions/x/file-changes/reviewed
POST /api/project/p/chat/sessions/x/file-changes/undo
POST /api/project/p/chat/sessions/x/fork
POST /api/project/p/chat/sessions/x/images/strip
POST /api/project/p/chat/sessions/x/messages
POST /api/project/p/chat/sessions/x/read
POST /api/project/p/chat/sessions/x/side-question
POST /api/project/p/chat/sessions/x/unread
POST /api/project/p/chat/upload
POST /api/project/p/tags
POST /api/project/p/tags/reset
POST /api/projects/x/image
POST /api/settings/ai/providers/x/probe
POST /api/settings/design/skill
POST /api/settings/mcp
POST /api/settings/mcp/import
POST /api/settings/themes
POST /api/system/resources/kill
POST /api/system/resources/signal
POST /api/system/services/user/x/start
POST /api/tab-tools-mcp
PUT /api/approval-rules/enabled
PUT /api/project/p/chat/sessions/x/account
PUT /api/project/p/chat/sessions/x/archive
PUT /api/project/p/chat/sessions/x/pin
PUT /api/settings/auth/password
PUT /api/settings/config-key
PUT /api/settings/design
PUT /api/settings/device-name
PUT /api/settings/keybindings
PUT /api/settings/mcp/x
PUT /api/settings/proxy
PUT /api/settings/session-trace
PUT /api/settings/theme
PUT /api/tab-tools-mcp
`.trim().split("\n").map((line) => line.split(" "));

const left = [];
const answers = [];
for (const [method, path] of rows) {
  const body = ["POST", "PUT", "PATCH"].includes(method) ? {} : undefined;
  // the delete-all-chats and auth-password routes are given nothing that could change this scratch state
  const r = await call("rs", path, method, body, { login: path !== "/api/mcp-auth/callback" && path !== "/api/tab-tools-mcp" });
  answers.push(method + " " + path + " -> " + r.status);
  if (r.status === 501 || r.status === 405) left.push(method + " " + path + " -> " + r.status);
}
console.log(answers.join("\n"));
check("none of the " + rows.length + " listed pairs is left unmounted", left.length === 0, left);
finish("basic-coverage-sweep");
