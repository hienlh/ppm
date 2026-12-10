import type { LiveModeSwitch } from "../types/chat.ts";

/**
 * The permission mode a Claude CLI runs in, which can change while it runs.
 *
 * A chat's subprocess lives across turns, and its hooks and `canUseTool` callback are the closures
 * of the turn that started it. They read the mode from here on every call rather than capturing
 * it, so a change made with `Query.setPermissionMode` decides the very next tool call, the turn
 * already running included (measured with the real CLI: the call after the switch reaches the
 * PreToolUse hook with the new `permission_mode`, and in bypass `canUseTool` is no longer asked).
 *
 * A PPM Assistant session or one an extension bound with a tool policy is not switchable: its mode
 * is its policy's, fixed when the CLI starts.
 */
export const BYPASS_MODE = "bypassPermissions";

export class LivePermissionMode {
  private current: string;
  /** Told of every accepted change, so a CLI restarted for a retry starts in the new mode. */
  onChange?: (mode: string) => void;

  constructor(initial: string, readonly switchable: boolean) {
    this.current = initial;
  }

  get mode(): string {
    return this.current;
  }

  isBypass(): boolean {
    return this.current === BYPASS_MODE;
  }

  /** Record a mode the CLI accepted. */
  set(mode: string): void {
    if (mode === this.current) return;
    this.current = mode;
    this.onChange?.(mode);
  }
}

/** The part of the SDK's `Query` a switch needs; absent on a CLI too old to offer it. */
export interface ModeSwitchableQuery {
  setPermissionMode?: (mode: any) => Promise<void>;
}

/**
 * Ask the running CLI to take `mode` and, once it has, record it. Nothing is recorded when the
 * CLI refuses, so the hooks never act on a mode the CLI itself is not in.
 */
export async function switchLivePermissionMode(
  live: LivePermissionMode | undefined, query: ModeSwitchableQuery | undefined, mode: string,
): Promise<LiveModeSwitch> {
  if (!live || !query) return { ok: false, reason: "no running CLI" };
  if (!live.switchable) return { ok: false, reason: "the session's mode is its policy's" };
  if (live.mode === mode) return { ok: true, takesEffect: "next_tool_call" };
  if (typeof query.setPermissionMode !== "function") return { ok: false, reason: "the CLI cannot change mode" };
  try {
    await query.setPermissionMode(mode);
  } catch (e) {
    return { ok: false, reason: (e as Error)?.message ?? String(e) };
  }
  live.set(mode);
  return { ok: true, takesEffect: "next_tool_call" };
}
