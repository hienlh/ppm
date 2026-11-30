/**
 * One tool call as Smart approvals judge it, whichever provider asked: a shell command, a set of
 * file edits, or any other tool (a built-in, an MCP tool) with its input. Claude's calls are read
 * from the tool name and input the permission hook sees; Codex's from its approval requests
 * (`codex-approval-input.ts`), which carry a command or the files a patch touches.
 */

export type SmartCall =
  | { kind: "shell"; tool: string; command: string; cwd?: string }
  | { kind: "edit"; tool: string; paths: string[] }
  | { kind: "tool"; tool: string; input: Record<string, unknown> };

const SHELL_TOOLS = new Set(["Bash", "PowerShell"]);
const EDIT_TOOLS = new Set(["Edit", "Write", "MultiEdit", "NotebookEdit"]);

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/** A Claude tool call as the permission hook receives it. */
export function claudeSmartCall(tool: string, input: unknown, cwd?: string): SmartCall {
  const args = isObj(input) ? input : {};
  if (SHELL_TOOLS.has(tool)) {
    const command = typeof args.command === "string" ? args.command : "";
    // Codex's command approvals carry the folder the command runs in.
    const dir = cwd ?? (typeof args.cwd === "string" && args.cwd ? args.cwd : undefined);
    return { kind: "shell", tool, command, ...(dir ? { cwd: dir } : {}) };
  }
  // Codex's file-change approvals name their files (`files`), or none in its current protocol.
  if (tool === "Edit" && Array.isArray(args.files)) {
    return { kind: "edit", tool, paths: args.files.filter((f): f is string => typeof f === "string") };
  }
  if (EDIT_TOOLS.has(tool)) {
    const path = typeof args.file_path === "string" ? args.file_path : typeof args.notebook_path === "string" ? args.notebook_path : "";
    return { kind: "edit", tool, paths: path ? [path] : [] };
  }
  return { kind: "tool", tool, input: args };
}

/** `mcp__server__tool` → its parts (Claude); `server:tool` (Codex) the same; null for a built-in. */
export function mcpParts(tool: string): { server: string; name: string } | null {
  const claude = /^mcp__(.+?)__(.+)$/.exec(tool);
  if (claude) return { server: claude[1]!, name: claude[2]! };
  const codex = /^([A-Za-z0-9_.-]+):([A-Za-z0-9_.-]+)$/.exec(tool);
  return codex ? { server: codex[1]!, name: codex[2]! } : null;
}

/**
 * PPM's own MCP servers, by their exact names (Claude's and Codex's spelling). A server the user
 * named `ppm-something` is not one: only these carry PPM's own cards for what they do.
 */
const PPM_SERVERS = new Set([
  "ppm-sessions", "ppm_sessions", "ppm-tabs", "ppm_tabs", "ppm-db", "ppm_db",
  "ppm-assistant", "ppm_assistant", "ppm-design", "ppm_design",
]);

export const isPpmServer = (server: string | undefined): boolean => !!server && PPM_SERVERS.has(server);

/** The text a rule may search: the command, the paths, or the input as JSON. */
export function callText(call: SmartCall): string {
  if (call.kind === "shell") return call.command;
  if (call.kind === "edit") return call.paths.join("\n");
  try {
    return JSON.stringify(call.input);
  } catch {
    return "";
  }
}
