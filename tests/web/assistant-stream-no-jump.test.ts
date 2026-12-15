/**
 * The Assistant's stream must not jump (ppm/161).
 *
 * - A `/ws/global` reconnect reads the cards again without shrinking the list: replacing every
 *   loaded card with the newest page emptied the stream above the reader, and the chain that
 *   follows the history back then put it back a page at a time.
 * - A list that follows its bottom is at the bottom in the same frame its content grows, so growth
 *   above the view (older cards placed there) is never drawn shifted; away from the bottom it writes
 *   nothing and leaves the reader's place to the reading anchor.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { ensureAssistantCards, loadEarlierAssistantCards, resyncAssistantCards, useAssistantCardsStore } =
  await import("../../src/web/stores/assistant-cards-store");
const { api } = await import("../../src/web/lib/api-client");
const { followBottomBeforePaint } = await import("../../src/web/components/chat/follow-bottom-before-paint");
type Card = import("../../src/shared/assistant-cards").AssistantCard;

const card = (n: number, over: Partial<Card> = {}): Card => ({
  id: `card-${String(n).padStart(4, "0")}`, kind: "done", projectName: "ppm", projectKey: "k", sessionId: null,
  title: `Card ${n}`, body: "", payload: {}, status: "info", answer: null, provenance: null,
  createdAt: 10_000 + n * 10, updatedAt: 10_000 + n * 10, ...over,
});

/** The server: newest first, `before` exclusive, at most 100 a page, `nextBefore` the oldest sent. */
let server: Card[] = [];
const requests: string[] = [];
function page(url: string) {
  const q = new URL(url, "http://x").searchParams;
  const limit = Number(q.get("limit") ?? 30);
  if (limit > 100) throw new Error("limit must be 1–100");
  const before = q.has("before") ? Number(q.get("before")) : Number.POSITIVE_INFINITY;
  const all = [...server].sort((a, b) => b.createdAt - a.createdAt).filter((c) => c.createdAt < before);
  const cards = all.slice(0, limit);
  return { cards, nextBefore: all.length > limit ? cards[cards.length - 1]!.createdAt : null };
}

const spies: Array<{ mockRestore(): void }> = [];
beforeEach(() => {
  requests.length = 0;
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
    requests.push(url);
    return page(url);
  }) as never));
});
afterEach(() => { for (const s of spies.splice(0)) s.mockRestore(); });

const flush = async () => { for (let i = 0; i < 20; i++) await new Promise((r) => setTimeout(r, 0)); };
const ids = () => (useAssistantCardsStore.getState().cards ?? []).map((c) => c.id);

describe("cards after a /ws/global reconnect", () => {
  it("are read again back to the oldest loaded card, swapped in one go, never fewer", async () => {
    server = Array.from({ length: 400 }, (_, i) => card(i));
    // The store is module state other files may have started already: begin from an empty list.
    useAssistantCardsStore.setState({ cards: null, nextBefore: null, filter: null, loadingEarlier: false });
    ensureAssistantCards();
    resyncAssistantCards();
    await flush();
    expect(ids()).toHaveLength(30);
    // The history chain (or Load earlier) brought older pages in: 150 cards loaded.
    for (let i = 0; i < 4; i++) await loadEarlierAssistantCards();
    expect(ids()).toHaveLength(150);
    const loaded = ids();
    const oldest = useAssistantCardsStore.getState().cards!.at(-1)!;
    const nextBefore = useAssistantCardsStore.getState().nextBefore;

    // While the socket was down: one new card, and an old loaded card changed.
    server.push(card(400));
    server = server.map((c) => (c.id === "card-0300" ? { ...c, status: "dismissed" as const, updatedAt: 99_999 } : c));

    const lengths: number[] = [];
    const unsubscribe = useAssistantCardsStore.subscribe((s) => lengths.push(s.cards?.length ?? 0));
    requests.length = 0;
    resyncAssistantCards();
    await flush();
    unsubscribe();

    // One swap, the list never shorter than what was loaded.
    expect(lengths.filter((n) => n < 150)).toEqual([]);
    expect(ids()).toEqual(["card-0400", ...loaded]);
    expect(useAssistantCardsStore.getState().cards!.find((c) => c.id === "card-0300")!.status).toBe("dismissed");
    // Nothing older than the stream had: no card drawn above the reader, paging goes on from there.
    expect(useAssistantCardsStore.getState().cards!.at(-1)!.id).toBe(oldest.id);
    expect(useAssistantCardsStore.getState().nextBefore).toBe(nextBefore);
    // Read in pages of 100, not 30 at a time.
    expect(requests.every((u) => u.includes("limit=100"))).toBe(true);
    expect(requests).toHaveLength(2);

    // And the next older page still loads from where the list ends.
    await loadEarlierAssistantCards();
    expect(ids()).toHaveLength(181);
    expect(new Set(ids()).size).toBe(181);
  });
});

describe("Load earlier during a resync", () => {
  it("waits for the resync instead of loading a page its swap would drop", async () => {
    server = Array.from({ length: 200 }, (_, i) => card(i));
    useAssistantCardsStore.setState({ cards: null, nextBefore: null, filter: null, loadingEarlier: false });
    ensureAssistantCards();
    resyncAssistantCards();
    await flush();
    await loadEarlierAssistantCards();
    expect(ids()).toHaveLength(60);

    // The resync's first page is held, as on a slow network.
    let release!: () => void;
    const held = new Promise<void>((r) => { release = r; });
    spies.splice(0).forEach((s) => s.mockRestore());
    spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
      requests.push(url);
      if (url.includes("limit=100")) await held;
      return page(url);
    }) as never));
    requests.length = 0;
    resyncAssistantCards();
    await flush();
    await loadEarlierAssistantCards(); // the history chain asking while the resync runs
    release();
    await flush();

    expect(requests.filter((u) => u.includes("limit=30"))).toEqual([]);
    expect(ids()).toHaveLength(60);
    // Once the resync is in, the next page loads as before.
    await loadEarlierAssistantCards();
    expect(ids()).toHaveLength(90);
  });
});

/** A scroller and its content, sized by hand: happy-dom lays nothing out. */
function fakeList(scrollHeight: number, clientHeight: number, scrollTop: number) {
  const writes: number[] = [];
  let top = scrollTop;
  const scroller = {
    scrollHeight, clientHeight,
    get scrollTop() { return top; },
    set scrollTop(v: number) { writes.push(v); top = v; },
  };
  return { scroller, writes };
}
class FakeObserver {
  static last: FakeObserver | null = null;
  constructor(private readonly cb: (entries: Array<{ contentRect: { height: number } }>) => void) { FakeObserver.last = this; }
  observe() {}
  disconnect() {}
  report(height: number) { this.cb([{ contentRect: { height } }]); }
}

describe("following the bottom before paint", () => {
  const start = (list: ReturnType<typeof fakeList>, following: () => boolean) => {
    followBottomBeforePaint(list.scroller as unknown as HTMLElement, {} as Element, following, FakeObserver as unknown as typeof ResizeObserver);
    const ro = FakeObserver.last!;
    ro.report(list.scroller.scrollHeight); // the observer's first report: nothing changed yet
    return ro;
  };

  it("puts a following list at the bottom in the frame older cards land above it", () => {
    const list = fakeList(5_000, 600, 4_400);
    const ro = start(list, () => true);
    expect(list.writes).toEqual([]);
    list.scroller.scrollHeight = 9_000; // a page of older cards placed above the view
    ro.report(9_000);
    expect(list.writes).toEqual([8_400]);
  });

  it("writes nothing while the reader is scrolled up, whatever is added above or below", () => {
    const list = fakeList(5_000, 600, 1_200);
    const ro = start(list, () => false);
    list.scroller.scrollHeight = 9_000;
    ro.report(9_000);
    list.scroller.scrollHeight = 9_400;
    ro.report(9_400);
    expect(list.writes).toEqual([]);
    expect(list.scroller.scrollTop).toBe(1_200);
  });

  it("leaves a shrink to the browser and a parked (zero-height) list alone", () => {
    const list = fakeList(5_000, 600, 4_400);
    const ro = start(list, () => true);
    list.scroller.scrollHeight = 4_000;
    ro.report(4_000);
    list.scroller.clientHeight = 0;
    list.scroller.scrollHeight = 7_000;
    ro.report(7_000);
    expect(list.writes).toEqual([]);
  });
});
