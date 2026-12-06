/**
 * One reply per answer at a time. Listen pressed while Auto-listen is still making the same
 * answer's reply, or pressed on two devices at once, waits for the reply already being made instead
 * of making a second: each costs a Haiku call and a speech run, and the second write would leave
 * the first audio file in `uploads/` with nothing pointing at it.
 */

const inflight = new Map<string, Promise<unknown>>();

/** Runs `make` for this session's answer unless it is already running; both callers get one result. */
export function onceForAnswer<T>(sessionId: string, textKey: string, make: () => Promise<T>): Promise<T> {
  const key = `${sessionId}\u0000${textKey}`;
  const running = inflight.get(key) as Promise<T> | undefined;
  if (running) return running;
  const job = make().finally(() => { inflight.delete(key); });
  inflight.set(key, job);
  return job;
}

/** Tests only. */
export function _inflightSize(): number {
  return inflight.size;
}
