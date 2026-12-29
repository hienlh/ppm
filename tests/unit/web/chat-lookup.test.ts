import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { api } from "../../../src/web/lib/api-client";
import { lookupChat, parseChatIndex, resetChatLookupForTest } from "../../../src/web/lib/chat-lookup";

const body = {
  generatedAt: "2026-12-29T17:00:00.000Z",
  sessions: [
    { sessionId: "s-ql", providerId: "claude", projectName: "nxsys", title: "QL Nxsys", phase: "idle" },
    { sessionId: "s-untitled", providerId: "codex", projectName: "ppm", title: "  " },
    { sessionId: "s-noprovider", projectName: "ppm", title: "x" },
    { providerId: "claude", projectName: "ppm" },
    { sessionId: "s-noproject", providerId: "claude" },
    null,
  ],
};

afterEach(() => resetChatLookupForTest());

describe("parseChatIndex", () => {
  test("reads project, provider and title by id and drops rows without an id or a project", () => {
    const index = parseChatIndex(body);
    expect([...index.keys()]).toEqual(["s-ql", "s-untitled", "s-noprovider"]);
    expect(index.get("s-ql")).toEqual({ sessionId: "s-ql", projectName: "nxsys", providerId: "claude", title: "QL Nxsys" });
    expect(index.get("s-untitled")).toMatchObject({ providerId: "codex", title: null });
    expect(index.get("s-noprovider")?.providerId).toBe("claude");
  });

  test("a body that is not a status list is an empty index", () => {
    for (const odd of [null, undefined, 5, "x", {}, { sessions: "no" }]) expect(parseChatIndex(odd).size).toBe(0);
  });
});

describe("lookupChat", () => {
  test("finds a chat of any project with one request, shared by every card", async () => {
    const get = spyOn(api, "get").mockResolvedValue(body as never);
    const [a, b] = await Promise.all([lookupChat("s-ql"), lookupChat("s-untitled")]);
    expect(a).toMatchObject({ projectName: "nxsys", title: "QL Nxsys" });
    expect(b).toMatchObject({ projectName: "ppm" });
    expect(get).toHaveBeenCalledTimes(1);
    expect(String(get.mock.calls[0]![0])).toStartWith("/api/chat/sessions/status?sinceHours=");
    get.mockRestore();
  });

  test("a chat no project lists is null, not an error", async () => {
    const get = spyOn(api, "get").mockResolvedValue(body as never);
    expect(await lookupChat("nope")).toBeNull();
    get.mockRestore();
  });

  test("a request that fails rejects, so the card can say it could not look", async () => {
    const get = spyOn(api, "get").mockRejectedValue(new Error("offline"));
    await expect(lookupChat("s-ql")).rejects.toThrow("offline");
    get.mockRestore();
  });
});
