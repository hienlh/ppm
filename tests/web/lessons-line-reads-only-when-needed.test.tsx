/**
 * The line under a chat read `/api/learn/sessions/:id/lessons` on every `learn:changed`, and every graded turn on the
 * machine sends one: with six chats open that was 130–186 reads every 30 minutes, nearly all for a chat the turn was
 * not in, and many while the chat was busy and the line hidden. It now reads when its own chat, or an unnamed lesson,
 * changed, once for a burst, only while the chat is idle and the page is shown.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { api } = await import("../../src/web/lib/api-client");
const { LessonsLine, concernsChat, LESSONS_COALESCE_MS } = await import("../../src/web/components/chat/lessons-line");

const CHATS = ["A", "B", "C", "D", "E", "F"].map((x) => `chat-${x}`);
const PROJECT_OF = (id: string) => (id < "chat-E" ? "ppm" : "nxsys");
const lessonsUrl = (id: string) => `/api/learn/sessions/${encodeURIComponent(id)}/lessons`;

let reads: string[] = [];
const spies: Array<{ mockRestore(): void }> = [];
let view: Mounted | null = null;
let visibility: "visible" | "hidden" = "visible";

const emit = (detail: Record<string, unknown>) => window.dispatchEvent(new CustomEvent("learn:changed", { detail: { type: "learn:changed", ...detail } }));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const settle = () => sleep(LESSONS_COALESCE_MS + 300);
const readsOf = (id: string) => reads.filter((u) => u === lessonsUrl(id)).length;

function Lines({ idle }: { idle: Record<string, boolean> | boolean }) {
  return <>{CHATS.map((id) => (
    <LessonsLine key={id} sessionId={id} projectName={PROJECT_OF(id)} idle={typeof idle === "boolean" ? idle : idle[id] ?? true} />
  ))}</>;
}

beforeEach(() => {
  reads = [];
  visibility = "visible";
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => { reads.push(url); return { proposed: [], learned: [] }; }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
});

describe("which events concern a chat's line", () => {
  it("a graded turn concerns its own chat only", () => {
    expect(concernsChat({ projects: ["ppm"], sessions: ["chat-A"] }, "chat-A", "ppm")).toBe(true);
    expect(concernsChat({ projects: ["ppm"], sessions: ["chat-A"] }, "chat-B", "ppm")).toBe(false);
    expect(concernsChat({ projects: ["ppm"], sessions: ["chat-A"] }, "chat-E", "nxsys")).toBe(false);
  });

  it("a change that names a project, not a chat, concerns every chat of the project", () => {
    expect(concernsChat({ projects: ["ppm"] }, "chat-A", "ppm")).toBe(true);
    expect(concernsChat({ projects: ["ppm"] }, "chat-E", "nxsys")).toBe(false);
  });

  it("an event that names nothing might concern any chat", () => {
    expect(concernsChat({}, "chat-A", "ppm")).toBe(true);
    expect(concernsChat(undefined, "chat-A", "ppm")).toBe(true);
  });
});

describe("six open chats", () => {
  it("each reads once on opening, and twenty graded turns in one chat make one more read, in that chat", async () => {
    view = await mount(<Lines idle />);
    expect(reads).toHaveLength(6);
    for (let i = 0; i < 20; i++) emit({ projects: ["ppm"], sessions: ["chat-A"] });
    await settle();
    // Before: 6 + 20 × 6 = 126 reads. Now: 6 + 1.
    expect(reads).toHaveLength(7);
    expect(readsOf("chat-A")).toBe(2);
    for (const id of CHATS.slice(1)) expect(readsOf(id)).toBe(1);
  });

  it("a lesson saved or undone, which names only the project, reads each chat of that project once", async () => {
    view = await mount(<Lines idle />);
    reads = [];
    for (let i = 0; i < 5; i++) emit({ projects: ["ppm"] });
    await settle();
    expect(reads.sort()).toEqual(["chat-A", "chat-B", "chat-C", "chat-D"].map(lessonsUrl));
  });

  it("a busy chat reads nothing, then once when it is idle again", async () => {
    view = await mount(<Lines idle={{ "chat-A": false }} />);
    expect(readsOf("chat-A")).toBe(0);
    expect(reads).toHaveLength(5);
    emit({ projects: ["ppm"], sessions: ["chat-A"] });
    emit({ projects: ["ppm"], sessions: ["chat-A"] });
    await settle();
    expect(readsOf("chat-A")).toBe(0);
    await view.rerender(<Lines idle />);
    expect(readsOf("chat-A")).toBe(1);
    await view.rerender(<Lines idle={{ "chat-A": false }} />);
    await view.rerender(<Lines idle />);
    expect(readsOf("chat-A")).toBe(1);
  });

  it("a hidden page reads nothing, then once when it is shown", async () => {
    view = await mount(<Lines idle />);
    reads = [];
    visibility = "hidden";
    emit({ projects: ["ppm"], sessions: ["chat-B"] });
    await settle();
    expect(reads).toHaveLength(0);
    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(reads).toEqual([lessonsUrl("chat-B")]);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(reads).toHaveLength(1);
  });
});
