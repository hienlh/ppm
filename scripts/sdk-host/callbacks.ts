// Callbacks the SDK waits on (canUseTool, hooks), sent to Rust as `call` frames (docs/design/sdk-host.md §2,
// "Callbacks are bound"). A reply settles a call only when its gen, q and id all match one still held; anything
// else is dropped, so a late answer can never approve another call.

export type Reply = { t: "reply"; gen?: unknown; q?: unknown; id?: unknown; ok?: unknown; result?: unknown; error?: unknown };

type Held = { q: string; resolve: (value: unknown) => void; reject: (error: Error) => void; detach: () => void };

export class CallClosed extends Error {}

export class Callbacks {
  private held = new Map<string, Held>();
  private closed = new Set<string>();

  constructor(
    readonly gen: number,
    private send: (frame: Record<string, unknown>) => void,
    private log: (line: string) => void,
  ) {}

  /** Sends a `call` and resolves with Rust's `result`. The SDK's abort signal becomes a `cancel` frame. */
  call(q: string, fields: Record<string, unknown>, signal?: AbortSignal): Promise<unknown> {
    if (this.closed.has(q)) return Promise.reject(new CallClosed(`query ${q} is closed`));
    const id = crypto.randomUUID();
    return new Promise((resolve, reject) => {
      const onAbort = () => {
        if (!this.held.delete(id)) return;
        this.send({ t: "cancel", gen: this.gen, q, id });
        reject(new CallClosed("aborted"));
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      this.held.set(id, { q, resolve, reject, detach: () => signal?.removeEventListener("abort", onAbort) });
      this.send({ ...fields, t: "call", gen: this.gen, q, id });
    });
  }

  /** Settles the call a reply names, or drops the reply. True when it settled one. */
  settle(reply: Reply): boolean {
    const id = typeof reply.id === "string" ? reply.id : "";
    const held = this.held.get(id);
    if (!held || reply.gen !== this.gen || reply.q !== held.q) {
      this.log(`stale reply dropped (gen ${String(reply.gen)}, q ${String(reply.q)})`);
      return false;
    }
    this.held.delete(id);
    held.detach();
    if (reply.ok === false) held.reject(new Error(String((reply.error as { message?: string })?.message ?? "call failed")));
    else held.resolve(reply.result);
    return true;
  }

  /** A closed query's calls are rejected, and later replies naming it find nothing to settle. */
  closeQuery(q: string): void {
    this.closed.add(q);
    for (const [id, held] of this.held) {
      if (held.q !== q) continue;
      this.held.delete(id);
      held.detach();
      held.reject(new CallClosed(`query ${q} closed`));
    }
  }

  pending(): number {
    return this.held.size;
  }
}
