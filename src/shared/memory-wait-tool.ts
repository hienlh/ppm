/**
 * The session tool a chat calls instead of waiting for memory in a loop (`memory_wait` on
 * `ppm-sessions`). Kept in a file of its own with no imports, because the tool lists
 * (`ppm-tools.ts`, `session-server-tool-list.ts`), the heavy-command gate's refusal and the chat's
 * card all name it.
 *
 * A chat that waits for free memory with a background watcher keeps its Claude CLI and MCP servers
 * (~1.2 GB) for the whole wait, and PPM never releases a chat with background work: on 01/12/2026
 * two chats waiting for 12 GB free held 2.4 GB between them. With this tool the chat ends its turn,
 * PPM releases its CLI and sends it a message once free commit reaches the asked amount.
 */
export const MEMORY_WAIT_TOOL = "memory_wait";

/** The Settings → Tools switches of waiting for memory (one). */
export const MEMORY_WAIT_TOOLS = [MEMORY_WAIT_TOOL] as const;

/** The least and most free memory a chat may wait for, in GB. */
export const MIN_MEMORY_WAIT_FREE_GB = 1;
export const MAX_MEMORY_WAIT_FREE_GB = 512;
/** How long a wait lasts unless the chat asks for another length, and at most, in hours. */
export const DEFAULT_MEMORY_WAIT_HOURS = 6;
export const MAX_MEMORY_WAIT_HOURS = 24;
/** The longest note a chat may leave itself, in characters. */
export const MAX_MEMORY_WAIT_NOTE_CHARS = 500;
