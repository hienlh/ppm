/**
 * A database change an AI chat waits on, answered on its Waiting-on-you card: it reads the change live,
 * shows what will run (environment, chat, connection, exact SQL, reason, expected rows), asks for
 * PPM's password where the server needs it, and sends the answer to the one route the chat's card
 * uses. A refused or already-settled answer is said in words, and a card that cannot be answered
 * here (a design's, an answered one) stays a pointer to the chat.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { AssistantCard } = await import("../../src/web/components/assistant/cards/assistant-card");
const { DbExecuteApprovalCard } = await import("../../src/web/components/chat/db-execute-approval-card");
const { api, ApiError } = await import("../../src/web/lib/api-client");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
type Live = import("../../src/shared/db-ai-tools").DbApprovalLive;

const REQUEST = "req-1";
const SQL = "UPDATE payroll\n  SET status = 'paid'  \nWHERE run_id IN (7, 8);";
const live = (over: Partial<Live["input"]> = {}): Live => ({
  requestId: REQUEST, sessionId: "chat-1", expiresAt: Date.now() + 25 * 60_000,
  input: {
    connectionId: 3, connectionName: "payroll", dbType: "postgres", group: "Prod", color: "#e5484d", readonly: false,
    database: "umbrella", sql: SQL, reason: "Mark the two runs as paid", expectedRows: 2, passwordRequired: true, ...over,
  },
});
const card = (over: Partial<Card> = {}, payload: Partial<Card["payload"]> = {}): Card => ({
  id: "11111111-1111-4111-8111-111111111111", kind: "approval", projectName: "nxsys", projectKey: "k", sessionId: "chat-1",
  title: "A database change waits for your approval", body: "", status: "open", answer: null, provenance: null,
  createdAt: Date.now(), updatedAt: Date.now(),
  payload: { requestId: REQUEST, answerInPpm: "db_execute", chat: { title: "Fix payroll run", providerId: "claude" }, deciding: { kind: "db_execute", title: "x", facts: [], text: "", complete: false, incompleteReason: "Answer it in the chat in PPM." }, ...payload },
  ...over,
});

let view: Mounted | null = null;
let gets: string[] = [];
let posts: Array<{ url: string; body: unknown }> = [];
let getResult: () => Promise<unknown> = async () => live();
let postResult: () => Promise<unknown> = async () => ({ approved: true });
const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  gets = []; posts = [];
  getResult = async () => live();
  postResult = async () => ({ approved: true });
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => { gets.push(url); return getResult(); }) as never));
  spies.push(spyOn(api, "post").mockImplementation((async (url: string, body: unknown) => { posts.push({ url, body }); return postResult(); }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
});

const root = () => view!.container;
const button = (text: string) => [...root().querySelectorAll("button")].find((b) => b.textContent?.includes(text)) as HTMLButtonElement | undefined;
const password = () => root().querySelector<HTMLInputElement>("[data-db-approval-password]");
async function type(input: HTMLInputElement, value: string) {
  const { act } = await import("react");
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("the Waiting-on-you card of a database change", () => {
  it("shows what will run, character for character, and who asks", async () => {
    view = await mount(<AssistantCard card={card()} />);
    expect(gets).toEqual([`/api/db/ai-approvals/${REQUEST}`]);
    const text = root().textContent ?? "";
    expect(text).toContain("Fix payroll run");
    expect(text).toContain("nxsys");
    expect(text).toContain("payroll");
    expect(text).toContain("umbrella");
    expect(text).toContain("Mark the two runs as paid");
    expect(text).toContain("exactly 2 rows change");
    expect(root().querySelector("[data-db-environment]")?.textContent).toBe("PROD");
    // The SQL on screen is the SQL that runs: no trimming, no re-indenting.
    expect(root().querySelector("[data-sql-code]")?.textContent).toBe(SQL);
    expect(button("Run once")).toBeTruthy();
    expect(button("Decline")).toBeTruthy();
  });

  it("keeps the SQL out of the card store: the card itself holds no SQL", () => {
    expect(JSON.stringify(card())).not.toContain("run_id");
  });

  it("needs the password before it can run, and sends it to the chat card's route only", async () => {
    view = await mount(<AssistantCard card={card()} />);
    expect(button("Run once")!.disabled).toBe(true);
    await type(password()!, "hunter2");
    expect(button("Run once")!.disabled).toBe(false);
    await click(button("Run once")!);
    expect(posts).toEqual([{ url: `/api/db/ai-approvals/${REQUEST}`, body: { approved: true, password: "hunter2", from: "waiting" } }]);
    expect(root().textContent).toContain("Sent. Waiting for PPM to confirm.");
    // Only the password field holds it: never drawn as text.
    expect(root().textContent).not.toContain("hunter2");
  });

  it("declines with no password and never sends one", async () => {
    view = await mount(<AssistantCard card={card()} />);
    await type(password()!, "hunter2");
    await click(button("Decline")!);
    expect(posts).toEqual([{ url: `/api/db/ai-approvals/${REQUEST}`, body: { approved: false, from: "waiting" } }]);
  });

  it("asks for no password when PPM runs without one", async () => {
    getResult = async () => live({ passwordRequired: false });
    view = await mount(<AssistantCard card={card()} />);
    expect(password()).toBeNull();
    await click(button("Run once")!);
    expect(posts).toEqual([{ url: `/api/db/ai-approvals/${REQUEST}`, body: { approved: true, from: "waiting" } }]);
  });

  it("says a wrong password in words and lets the user try again", async () => {
    postResult = async () => { throw new ApiError("Wrong password", 403, null); };
    view = await mount(<AssistantCard card={card()} />);
    await type(password()!, "nope");
    await click(button("Run once")!);
    expect(root().querySelector("[role=alert]")?.textContent).toBe("Wrong password");
    expect(button("Run once")!.disabled).toBe(false);
    expect(root().textContent).not.toContain("Sent. Waiting");
  });

  it("is a pointer to the chat once nothing waits on the change", async () => {
    getResult = async () => { throw new ApiError("This approval is no longer waiting", 404, null); };
    view = await mount(<AssistantCard card={card()} />);
    expect(root().querySelector("[data-db-approval-state=gone]")?.textContent).toContain("no longer waiting");
    expect(button("Run once")).toBeUndefined();
    expect(button("Open in PPM")).toBeTruthy();
  });

  it("stays a pointer for a design's chat and for a card already answered", async () => {
    view = await mount(<AssistantCard card={card({}, { design: { slug: "landing" } })} />);
    expect(gets).toEqual([]);
    expect(button("Run once")).toBeUndefined();
    await view.unmount();
    view = await mount(<AssistantCard card={card({ status: "answered", answer: { by: "user", channel: "chat", at: Date.now(), approved: true, note: "Answered in the chat" } })} />);
    expect(gets).toEqual([]);
    expect(button("Run once")).toBeUndefined();
  });

  it("sends the answer when Enter is pressed in the password field", async () => {
    view = await mount(<AssistantCard card={card()} />);
    const input = password()!;
    await type(input, "hunter2");
    const { act } = await import("react");
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
    expect(posts).toEqual([{ url: `/api/db/ai-approvals/${REQUEST}`, body: { approved: true, password: "hunter2", from: "waiting" } }]);
  });

  it("offers to read the change again when the first read failed", async () => {
    getResult = async () => { throw new Error("network down"); };
    view = await mount(<AssistantCard card={card()} />);
    expect(root().querySelector("[data-db-approval-state=failed]")?.textContent).toContain("network down");
    getResult = async () => live();
    await click(root().querySelector("[data-db-approval-retry]"));
    expect(gets.length).toBe(2);
    expect(root().querySelector("[data-sql-code]")?.textContent).toBe(SQL);
  });

  it("warns when the SQL holds a character that is invisible or reorders text, and not for Windows line ends", async () => {
    getResult = async () => live({ sql: "SELECT 'a\u202Eb';" });
    view = await mount(<AssistantCard card={card()} />);
    expect(root().querySelector("[data-db-hidden-characters]")?.textContent).toContain("invisible or text-direction");
    expect(root().querySelector("[data-sql-code]")?.textContent).toBe("SELECT 'a⟨U+202E⟩b';");
    await view.unmount();
    getResult = async () => live({ sql: "SELECT 1;\r\nSELECT 2;" });
    view = await mount(<AssistantCard card={card()} />);
    expect(root().querySelector("[data-db-hidden-characters]")).toBeNull();
    expect(root().querySelector("[data-sql-code]")?.textContent).toBe("SELECT 1;\r\nSELECT 2;");
  });

  it("labels an unlabelled connection as such instead of guessing", async () => {
    getResult = async () => live({ group: null, connectionName: "main" });
    view = await mount(<AssistantCard card={card()} />);
    expect(root().querySelector("[data-db-environment]")?.getAttribute("data-db-environment")).toBe("unlabelled");
  });
});

describe("the chat's own card, with the same SQL", () => {
  it("shows the same exact text and the environment, and answers through the same route", async () => {
    view = await mount(<DbExecuteApprovalCard requestId={REQUEST} input={live().input} />);
    expect(root().querySelector("[data-sql-code]")?.textContent).toBe(SQL);
    expect(root().querySelector("[data-db-environment]")?.textContent).toBe("PROD");
    await click(button("Decline")!);
    expect(posts).toEqual([{ url: `/api/db/ai-approvals/${REQUEST}`, body: { approved: false } }]);
  });
});
