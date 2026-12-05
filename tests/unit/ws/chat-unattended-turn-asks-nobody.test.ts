/**
 * A turn PPM opens on its own to report a deferred card's outcome asks nobody for anything: a
 * provider's own approval (a Bash command) is refused at once, as in a watch report's turn, with
 * no card shown. The same message in an ordinary `ppm_ui` turn (a PPM Tasks decision the user
 * chose) shows its card as before.
 */
import { afterAll, afterEach, beforeAll, expect, it, spyOn } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import "../../test-setup.ts";
import "../../../src/server/ws/chat.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { configService } from "../../../src/services/config.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { chatControl, isUnattendedTurn, markTurnUnattended, type ChatControl } from "../../../src/services/chat-control/chat-control.ts";
import { QueuedTurnsProvider, until } from "../../helpers/queued-turns-provider.ts";
import type { ChatEvent, SendMessageOpts } from "../../../src/types/chat.ts";

let root: string;
let savedProjects: unknown;
beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "ppm-unattended-turn-"));
  savedProjects = configService.get("projects");
  configService.set("projects", [{ name: "web", path: root }]);
});
afterAll(() => {
  configService.set("projects", savedProjects as never);
  try { rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }); } catch { /* left in the temp folder */ }
});

const cleanups: Array<() => void> = [];
afterEach(() => { for (const c of cleanups.splice(0)) c(); });

const ctl = (): ChatControl => {
  const c = chatControl();
  if (!c) throw new Error("the chat socket layer registered no chat control");
  return c;
};

/** Announces each turn under a known id, as the real providers do with `turn_started`. */
class NamedTurnsProvider extends QueuedTurnsProvider {
  constructor(id: string, private readonly turnId: string) { super(id); }
  override async *sendMessage(sessionId: string, message: string, opts?: SendMessageOpts): AsyncIterable<ChatEvent> {
    yield { type: "turn_started", turnId: this.turnId } as ChatEvent;
    yield* super.sendMessage(sessionId, message, opts);
  }
}

async function chatWith(turnId: string) {
  const p = new NamedTurnsProvider(`unattended-${turnId}`, turnId);
  providerRegistry.register(p);
  const id = (await chatService.createSession(p.id, { projectName: "web", projectPath: root })).id;
  cleanups.push(() => p.abortQuery(id));
  const answers = spyOn(p, "resolveApproval");
  return { p, id, answers };
}

it("refuses a provider's approval with no card in a turn PPM opened with nobody in it", async () => {
  const { p, id, answers } = await chatWith("turn-outcome-1");
  markTurnUnattended("turn-outcome-1");
  const sent = await ctl().sendUserMessage(id, "ask:clean the build after the schedule was denied", { origin: "ppm_ui", projectName: "web", providerId: p.id });
  expect(sent.ok).toBe(true);
  await until(() => answers.mock.calls.length === 1, "the refusal");
  expect(answers.mock.calls[0]!.slice(0, 2)).toEqual(["req-1", false]);
  expect(isUnattendedTurn(id)).toBe(true);
  expect(ctl().liveState(id)?.card).toBeUndefined();
});

it("still shows the card in an ordinary ppm_ui turn", async () => {
  const { p, id, answers } = await chatWith("turn-ordinary-1");
  const sent = await ctl().sendUserMessage(id, "ask:clean the build", { origin: "ppm_ui", projectName: "web", providerId: p.id });
  expect(sent.ok).toBe(true);
  await until(() => !!ctl().liveState(id)?.card, "the card");
  expect(answers).not.toHaveBeenCalled();
});
