/**
 * The deferred cards above a chat's composer (TS `deferred-approvals-bar.tsx`, ported with ppm/96): a script schedule
 * the AI proposed waits here without holding the chat. The list comes from `GET /api/sessions-collab/deferred`, is read
 * again on every `deferred-approvals:changed`, and each card is answered over the collab approvals route.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { DeferredApprovalsBar } = await import("../../src/web/components/chat/deferred-approvals-bar");
const { DEFERRED_APPROVALS_CHANGED_EVENT } = await import("../../src/shared/deferred-approvals");

afterAll(uninstallDom);

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 20) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

const CREATED = Date.UTC(2026, 11, 9, 14, 9);
const card = (id: string, name: string) => ({
  id,
  sessionId: "chat/1",
  projectName: "site",
  kind: "create_script",
  input: {
    kind: "schedule",
    action: "create_script",
    summary: {
      headline: `Create the script schedule "${name}"`,
      facts: [{ label: "Runs", value: "every 5 minutes" }],
      body: { label: "Script", text: "export default async (ctx) => ctx.log('hi');", format: "code" },
      reviewInPpm: "A script schedule runs code unattended: allow it in PPM.",
    },
  },
  createdAt: CREATED,
  expiresAt: CREATED + 24 * 60 * 60_000,
});

/** A server whose deferred list the test sets, recording every request. */
function fakeServer() {
  const asked: Array<{ method: string; path: string; search: string; body?: unknown }> = [];
  let cards: unknown[] = [];
  let failNext = false;
  installGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost");
    const method = init?.method ?? "GET";
    asked.push({ method, path: url.pathname, search: url.search, body: init?.body ? JSON.parse(String(init.body)) : undefined });
    if (url.pathname === "/api/sessions-collab/deferred") {
      if (failNext) { failNext = false; return new Response("boom", { status: 500 }); }
      return envelope({ cards });
    }
    if (url.pathname.startsWith("/api/sessions-collab/approvals/")) return envelope({ status: "allowed" });
    return new Response("not found", { status: 404 });
  });
  return {
    asked,
    lists: () => asked.filter((a) => a.path === "/api/sessions-collab/deferred"),
    set: (next: unknown[]) => { cards = next; },
    failNextList: () => { failNext = true; },
  };
}

const changed = () =>
  act(async () => {
    window.dispatchEvent(new CustomEvent(DEFERRED_APPROVALS_CHANGED_EVENT, { detail: { projectName: "site", sessionId: "chat/1" } }));
  });

describe("DeferredApprovalsBar", () => {
  it("shows nothing and asks nothing for a chat with no id yet", async () => {
    const server = fakeServer();
    const view = await mount(<DeferredApprovalsBar sessionId={null} />);
    try {
      await settle();
      expect(server.asked).toEqual([]);
      expect(view.container.querySelector("[data-deferred-approvals]")).toBeNull();
    } finally {
      await view.unmount();
    }
  });

  it("shows nothing when the chat has no deferred card", async () => {
    const server = fakeServer();
    const view = await mount(<DeferredApprovalsBar sessionId="chat/1" />);
    try {
      await settle();
      expect(server.lists().map((a) => a.search)).toEqual(["?session=chat%2F1"]);
      expect(view.container.querySelector("[data-deferred-approvals]")).toBeNull();
    } finally {
      await view.unmount();
    }
  });

  it("shows each card with when it was asked and until when it waits, and re-reads the list on every change", async () => {
    const server = fakeServer();
    server.set([card("deferred-a", "backup"), card("deferred-b", "cleanup")]);
    const view = await mount(<DeferredApprovalsBar sessionId="chat/1" />);
    try {
      await settle();
      const bar = view.container.querySelector("[data-deferred-approvals]");
      expect(bar).not.toBeNull();
      const text = bar!.textContent ?? "";
      const asked = new Date(CREATED).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      const until = new Date(CREATED + 24 * 60 * 60_000).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });
      expect(text).toContain(`Asked at ${asked}, waits until ${until}. The chat goes on meanwhile; PPM tells it your answer.`);
      expect(text).toContain("The AI proposes a script schedule");
      expect(text).toContain('Create the script schedule "backup"');
      expect(text).toContain('Create the script schedule "cleanup"');

      // Answered on another device: the server says the list changed, and the card leaves here too.
      server.set([card("deferred-b", "cleanup")]);
      await changed();
      await settle();
      expect(server.lists()).toHaveLength(2);
      const after = view.container.querySelector("[data-deferred-approvals]")!.textContent ?? "";
      expect(after).not.toContain('"backup"');
      expect(after).toContain('"cleanup"');

      // A list that cannot be read keeps the cards shown; the next change reads it again.
      server.failNextList();
      await changed();
      await settle();
      expect(view.container.querySelector("[data-deferred-approvals]")!.textContent).toContain('"cleanup"');

      // The last card answered: the bar goes away.
      server.set([]);
      await changed();
      await settle();
      expect(view.container.querySelector("[data-deferred-approvals]")).toBeNull();
    } finally {
      await view.unmount();
    }
  });

  it("answers a card over the collab approvals route, by the deferred card's id", async () => {
    const server = fakeServer();
    server.set([card("deferred-a", "backup")]);
    const view = await mount(<DeferredApprovalsBar sessionId="chat/1" />);
    try {
      await settle();
      const buttons = [...view.container.querySelectorAll("button")] as HTMLButtonElement[];
      const deny = buttons.find((b) => b.textContent?.trim() === "Deny");
      expect(deny, buttons.map((b) => b.textContent).join(" | ")).toBeDefined();
      await act(async () => { deny!.click(); });
      await settle();
      const posted = server.asked.filter((a) => a.method === "POST");
      expect(posted.map((a) => a.path)).toEqual(["/api/sessions-collab/approvals/deferred-a"]);
      expect(posted[0].body).toEqual({ answer: "deny" });
    } finally {
      await view.unmount();
    }
  });

  it("stops listening once it is gone", async () => {
    const server = fakeServer();
    const view = await mount(<DeferredApprovalsBar sessionId="chat/1" />);
    await settle();
    await view.unmount();
    await changed();
    await settle();
    expect(server.lists()).toHaveLength(1);
  });
});
