/**
 * Every tool `/api/sessions-mcp` (`ppm-sessions`) lists, in `tools/list` order: the session tools,
 * the schedule tools, `report_to_assistant`, `report_withdraw`, `open_for_user`, the vault's, the task store's, the agent org chart's
 * `session_set_mode` and `memory_wait`. Kept apart from the
 * endpoint so the chat's card coverage test reads the very list the server serves
 * (`tests/unit/web/ppm-tool-card-coverage.test.ts`).
 */
import { reportToolDefinition } from "../assistant-cards/manager-report-tool.ts";
import { reportWithdrawToolDefinition } from "../assistant-cards/report-withdraw-tool.ts";
import { VAULT_TOOL_DEFINITIONS } from "../vault/vault-tools.ts";
import { PPM_TASK_TOOL_DEFINITIONS } from "../ppm-tasks/tools/ppm-task-tool-definitions.ts";
import { sessionScheduleToolDefinitions } from "./collab-schedule-tool-definitions.ts";
import { sessionCollabToolDefinitions } from "./session-collab-tool.ts";
import { orgSessionToolDefinitions } from "./collab-org-tool-definitions.ts";
import { sessionSetModeToolDefinition } from "./collab-set-mode.ts";
import { memoryWaitToolDefinition } from "./collab-memory-wait.ts";
import { openForUserToolDefinition } from "../open-for-user/open-for-user-tool.ts";

export function sessionServerToolDefinitions() {
  return [...sessionCollabToolDefinitions(), ...sessionScheduleToolDefinitions(), reportToolDefinition(), reportWithdrawToolDefinition(), openForUserToolDefinition(), ...VAULT_TOOL_DEFINITIONS, ...PPM_TASK_TOOL_DEFINITIONS, ...orgSessionToolDefinitions(), sessionSetModeToolDefinition(), memoryWaitToolDefinition()];
}
