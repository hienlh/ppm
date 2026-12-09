/**
 * A turn the Claude CLI opens by itself, and the 401 recovery that has to keep it.
 *
 * On 09/12/2026 a chat's background `wait` was killed at the CLI's two-hour limit. The CLI
 * queued the task notification and opened a turn for it, with no message from PPM. That turn
 * hit a 401 (the token had been renewed by another chat), and PPM's recovery rebuilt the
 * subprocess and pushed `lastUserContent` into it: the wake message PPM had sent 2.5 hours
 * earlier, already answered. The notification that opened the turn got no reply. Five seconds
 * later PPM released the new subprocess as idle, because nothing told it a turn was running.
 *
 * The rules pinned here:
 * - the provider says a turn is running from the moment the CLI submits a prompt, whoever sent
 *   it, until that turn's result;
 * - a 401 recovery re-sends PPM's own message only while PPM is waiting for its reply; a turn
 *   the CLI opened is resumed with the continuation nudge, so the notification already in the
 *   transcript is what the model answers.
 */
import { describe, it, expect, beforeEach, afterEach, mock, spyOn } from "bun:test";
import { accountService } from "../../../src/services/account.service.ts";
import { accountSelector } from "../../../src/services/account-selector.service.ts";
import { CONTINUE_NUDGE } from "../../../src/shared/user-prompt-kind.ts";
import { _setClaudeProjectsRoot } from "../../../src/services/agent-transcript/claude-projects-root.ts";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

let mockQueryFn: ReturnType<typeof mock>;

mock.module("@anthropic-ai/claude-agent-sdk", () => {
  mockQueryFn = mock(() => scripted().stream);
  return {
    query: (...args: any[]) => mockQueryFn(...args),
    listSessions: mock(() => Promise.resolve([])),
    getSessionInfo: mock(() => Promise.resolve(undefined)),
    getSessionMessages: mock(() => Promise.resolve([])),
    forkSession: mock(() => Promise.resolve({ sessionId: "mock-fork-id" })),
    renameSession: mock(() => Promise.resolve()),
  };
});

const { ClaudeAgentSdkProvider } = await import("../../../src/providers/claude-agent-sdk.ts");

/** An SDK stream the test feeds message by message; it waits when nothing is queued. */
function scripted() {
  const queue: any[] = [];
  let wake: (() => void) | undefined;
  let closed = false;
  let crash: Error | undefined;
  const stream = {
    close() { closed = true; wake?.(); },
    [Symbol.asyncIterator]() { return this; },
    async next(): Promise<IteratorResult<any>> {
      while (!closed && !crash && queue.length === 0) await new Promise<void>((r) => { wake = r; });
      if (closed) return { done: true, value: undefined };
      if (crash && queue.length === 0) throw crash;
      return { done: false, value: queue.shift() };
    },
  };
  return {
    stream,
    emit(msg: any) { queue.push(msg); wake?.(); },
    /** The CLI process dies, the way a killed one does. */
    die(message = "Claude Code process exited with code 9") { crash = new Error(message); wake?.(); },
  };
}

/** The text of a message the provider pushed into a subprocess's input stream. */
function pushedText(m: any): string {
  const c = m?.message?.content;
  if (typeof c === "string") return c;
  if (Array.isArray(c)) return c.filter((b: any) => b?.type === "text").map((b: any) => b.text).join("");
  return "";
}

const tick = (ms = 30) => new Promise((r) => setTimeout(r, ms));

const WAKE = "[PPM] Memory is back: you asked PPM (memory_wait) to wake you at 10 GB free.";
const NOTIFICATION = "<task-notification>\n<task-id>bbo8f9lgc</task-id>\n<status>killed</status>\n</task-notification>";
const ASSISTANT = (text: string) => ({ type: "assistant", message: { id: `msg-${text}`, content: [{ type: "text", text }] } });
const RESULT = { type: "result", subtype: "success", num_turns: 1 };
const API_RETRY_401 = { type: "system", subtype: "api_retry", error_status: 401 };

interface Cli {
  stream: ReturnType<typeof scripted>;
  pushed: string[];
  /** The options the subprocess was started with. */
  options: any;
  /** Runs the CLI's `UserPromptSubmit` hook, as it does when it submits a prompt. */
  submit(prompt: string): Promise<unknown>;
}

describe("a turn the CLI opens by itself", () => {
  const account = {
    id: "acc-self", email: "self@example.com", label: "Self", accessToken: "sk-ant-oat01-old",
    expiresAt: Math.floor(Date.now() / 1000) + 3600,
  } as any;
  let spies: Array<{ mockRestore(): void }> = [];
  let clis: Cli[];
  /** The token the account store holds; another chat renewing it is `renewElsewhere()`. */
  let stored: any;
  const renewElsewhere = () => { stored = { ...account, accessToken: "sk-ant-oat01-new" }; };
  let provider: InstanceType<typeof ClaudeAgentSdkProvider>;

  beforeEach(() => {
    mockQueryFn.mockReset();
    clis = [];
    stored = account;
    mockQueryFn.mockImplementation((args: any) => {
      const s = scripted();
      const pushed: string[] = [];
      void (async () => {
        try { for await (const m of args.prompt) pushed.push(pushedText(m)); } catch { /* closed */ }
      })();
      const hook = args.options?.hooks?.UserPromptSubmit?.[0]?.hooks?.[0];
      clis.push({
        stream: s,
        pushed,
        options: args.options,
        submit: (prompt) => hook?.({ hook_event_name: "UserPromptSubmit", prompt, prompt_id: crypto.randomUUID() }),
      });
      return s.stream;
    });
    spies = [
      spyOn(accountSelector, "isEnabled").mockReturnValue(true),
      spyOn(accountSelector, "canServe").mockReturnValue(true),
      spyOn(accountSelector, "forSession").mockReturnValue(account),
      spyOn(accountService, "ensureFreshToken").mockResolvedValue(account),
      // The recovery adopts a newer token it finds stored, as it did on 09/12.
      spyOn(accountService, "getWithTokens").mockImplementation(() => stored),
    ];
    provider = new ClaudeAgentSdkProvider();
  });
  afterEach(() => {
    for (const spy of spies) spy.mockRestore();
  });

  /** Opens a session with PPM's wake message and lets that turn finish. */
  async function wokenSession() {
    const session = await provider.createSession({});
    const events: any[] = [];
    const run = (async () => {
      try { for await (const e of provider.sendMessage(session.id, WAKE)) events.push(e); } catch { /* aborted */ }
    })();
    for (let i = 0; i < 50 && clis.length === 0; i++) await tick(10);
    const first = clis[0]!;
    await first.submit(WAKE);
    first.stream.emit(ASSISTANT("waiting in the background"));
    first.stream.emit(RESULT);
    for (let i = 0; i < 50 && !events.some((e) => e.type === "done"); i++) await tick(10);
    expect(events.some((e) => e.type === "done")).toBe(true);
    return { session, events, run, first };
  }

  it("counts as a running turn from the moment the CLI submits it until its result", async () => {
    const { session, run, first } = await wokenSession();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    // The background task ended: the CLI submits its notification as a prompt of its own.
    await first.submit(NOTIFICATION);
    expect(provider.isTurnInFlight(session.id)).toBe(true);

    first.stream.emit(ASSISTANT("the wait was killed, rescheduling"));
    first.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a 401 in that turn resumes it with the nudge, never with PPM's old message, and stays a running turn", async () => {
    const { session, run, first } = await wokenSession();

    await first.submit(NOTIFICATION);
    renewElsewhere();
    first.stream.emit(API_RETRY_401);
    for (let i = 0; i < 50 && clis.length < 2; i++) await tick(10);
    expect(clis).toHaveLength(2);
    await tick();

    const rebuilt = clis[1]!;
    // The whole bug: the wake message was answered hours ago and must not arrive again.
    expect(rebuilt.pushed).not.toContain(WAKE);
    expect(rebuilt.pushed).toEqual([CONTINUE_NUDGE]);
    // Between the rebuild and the new CLI's first answer nothing may treat the chat as idle.
    expect(provider.isTurnInFlight(session.id)).toBe(true);

    rebuilt.stream.emit(ASSISTANT("answering the notification"));
    rebuilt.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("stays a running turn when the resumed CLI replays an empty notification result", async () => {
    const { session, run, first } = await wokenSession();
    await first.submit(NOTIFICATION);
    renewElsewhere();
    first.stream.emit(API_RETRY_401);
    for (let i = 0; i < 50 && clis.length < 2; i++) await tick(10);
    const rebuilt = clis[1]!;
    await rebuilt.submit(CONTINUE_NUDGE);

    // On resume the CLI closes out orphaned background deliveries with empty results of their own.
    rebuilt.stream.emit({ type: "result", subtype: "success", num_turns: 0, origin: { kind: "task-notification" } });
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(true);

    rebuilt.stream.emit(ASSISTANT("answering the notification"));
    rebuilt.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("an empty notification result ends the notification turn it belongs to", async () => {
    const { session, run, first } = await wokenSession();
    await first.submit(NOTIFICATION);
    first.stream.emit({ type: "result", subtype: "success", num_turns: 0, origin: { kind: "task-notification" } });
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("the next prompt submitted before the previous turn's result is read still counts", async () => {
    const session = await provider.createSession({});
    const run = (async () => {
      try { for await (const _ of provider.sendMessage(session.id, WAKE)) { /* drain */ } } catch { /* aborted */ }
    })();
    for (let i = 0; i < 50 && clis.length === 0; i++) await tick(10);
    const cli = clis[0]!;
    await cli.submit(WAKE);
    cli.stream.emit(ASSISTANT("waiting in the background"));
    // The hook runs as soon as the CLI submits the notification, ahead of the result still queued.
    await cli.submit(NOTIFICATION);
    cli.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(true);

    cli.stream.emit(ASSISTANT("the wait was killed"));
    cli.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a 401 with no turn running (a background agent's request) rebuilds without opening one", async () => {
    const { session, run, first } = await wokenSession();
    renewElsewhere();
    first.stream.emit(API_RETRY_401);
    for (let i = 0; i < 50 && clis.length < 2; i++) await tick(10);
    expect(clis).toHaveLength(2);
    await tick();
    expect(clis[1]!.pushed).toEqual([]);
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a turn given up on because every account is rate limited is no longer running", async () => {
    const { session, run, first } = await wokenSession();
    const other = { ...account, id: "acc-other", accessToken: "sk-ant-oat01-other" };
    const next = spyOn(accountSelector, "next").mockReturnValueOnce(other).mockReturnValue(null);
    spies.push(
      next,
      spyOn(accountSelector, "onRateLimit").mockImplementation(() => {}),
      spyOn(accountSelector, "bindSession").mockImplementation(() => {}),
    );
    const limited = { type: "result", subtype: "error_during_execution", num_turns: 1, errors: ["429 rate limit exceeded"] };

    await first.submit(NOTIFICATION);
    first.stream.emit(limited); // switches to the other account and resumes
    for (let i = 0; i < 50 && clis.length < 2; i++) await tick(10);
    await clis[1]!.submit(CONTINUE_NUDGE);
    clis[1]!.stream.emit(limited); // that one is limited too, and there is no third
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a crash in that turn resumes it with the nudge, so the notification is still answered", async () => {
    const { session, run, first } = await wokenSession();

    await first.submit(NOTIFICATION);
    first.stream.die();
    // The crash retry waits a second before it respawns.
    for (let i = 0; i < 300 && clis.length < 2; i++) await tick(10);
    expect(clis).toHaveLength(2);
    await tick();

    const rebuilt = clis[1]!;
    expect(rebuilt.pushed).not.toContain(WAKE);
    expect(rebuilt.pushed).toEqual([CONTINUE_NUDGE]);
    expect(provider.isTurnInFlight(session.id)).toBe(true);

    rebuilt.stream.emit(ASSISTANT("answering the notification"));
    rebuilt.stream.emit(RESULT);
    await tick();
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a crash in a new chat's first stream resumes the transcript the dead CLI wrote", async () => {
    // Measured with the real CLI: starting again under the same id is refused once the transcript
    // exists ("Session ID … is already in use"), so the retry died and the notification with it.
    const root = mkdtempSync(join(tmpdir(), "ppm-crash-resume-"));
    _setClaudeProjectsRoot(root);
    try {
      const { session, run, first } = await wokenSession();
      expect(first.options.sessionId).toBe(session.id);
      mkdirSync(join(root, "project"), { recursive: true });
      writeFileSync(join(root, "project", `${session.id}.jsonl`), "{}");

      await first.submit(NOTIFICATION);
      first.stream.die();
      for (let i = 0; i < 300 && clis.length < 2; i++) await tick(10);
      expect(clis).toHaveLength(2);
      expect(clis[1]!.options.resume).toBe(session.id);
      expect(clis[1]!.options.sessionId).toBeUndefined();

      provider.abortQuery(session.id, "test");
      await Promise.race([run, tick(500)]);
    } finally {
      _setClaudeProjectsRoot(null);
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("a crash between turns still re-sends nothing", async () => {
    const { session, run, first } = await wokenSession();

    first.stream.die();
    for (let i = 0; i < 300 && clis.length < 2; i++) await tick(10);
    expect(clis).toHaveLength(2);
    await tick();
    expect(clis[1]!.pushed).toEqual([]);
    expect(provider.isTurnInFlight(session.id)).toBe(false);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });

  it("a 401 in PPM's own turn still re-sends that message, again after a second rebuild", async () => {
    const session = await provider.createSession({});
    const run = (async () => {
      try { for await (const _ of provider.sendMessage(session.id, "deploy the fix")) { /* drain */ } } catch { /* aborted */ }
    })();
    for (let i = 0; i < 50 && clis.length === 0; i++) await tick(10);
    await clis[0]!.submit("deploy the fix");
    renewElsewhere();
    clis[0]!.stream.emit(API_RETRY_401);
    for (let i = 0; i < 50 && clis.length < 2; i++) await tick(10);
    await tick();
    expect(clis[1]!.pushed).toEqual(["deploy the fix"]);

    // The rebuilt subprocess is still waiting on the same message: a second 401 (recovered by
    // switching account) re-sends it too.
    const other = { ...account, id: "acc-other", accessToken: "sk-ant-oat01-other" };
    spies.push(
      spyOn(accountSelector, "onAuthError").mockImplementation(() => {}),
      spyOn(accountSelector, "next").mockReturnValue(other),
      spyOn(accountSelector, "bindSession").mockImplementation(() => {}),
    );
    await clis[1]!.submit("deploy the fix");
    clis[1]!.stream.emit(API_RETRY_401);
    for (let i = 0; i < 50 && clis.length < 3; i++) await tick(10);
    await tick();
    expect(clis[2]!.pushed).toEqual(["deploy the fix"]);

    provider.abortQuery(session.id, "test");
    await Promise.race([run, tick(500)]);
  });
});
