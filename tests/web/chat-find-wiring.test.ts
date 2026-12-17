/**
 * ppm/204: the find bar opens older history through the transcript's own `loadMore`, never through the raw
 * page loader. `loadMore` is what anchors the reader's row (`prependAnchorRef`) and shows the skeleton and
 * the load error, so a page that lands with no match — or the "Load earlier messages" link — must not
 * move the reading position. Mounting `MessageList` needs the whole chat, so this pins the wiring itself.
 */
import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../../src/web/components/chat/message-list.tsx", import.meta.url), "utf8");

describe("message-list → ChatFindBar wiring (ppm/204)", () => {
  const bar = source.slice(source.indexOf("<ChatFindBar"), source.indexOf("/>", source.indexOf("<ChatFindBar")));

  it("hands the bar loadMore, and hasMore (folded segments count), not the raw loader", () => {
    expect(bar).toContain("hasOlder={hasMore}");
    expect(bar).toContain("onLoadOlder={hasMore ? loadMore : undefined}");
    expect(bar).not.toContain("onLoadOlderHistory");
    expect(bar).not.toContain("canLoadOlderPage");
  });

  it("tells the bar what is loading and why a load failed", () => {
    expect(bar).toContain("loading={autoLoadingCompact}");
    expect(bar).toContain("loadError={compactLoadError}");
  });

  it("loadMore holds the reader's row before it loads", () => {
    const body = source.slice(source.indexOf("const loadMore = useCallback"), source.indexOf("// Lazy-load older history when a sentinel"));
    expect(body.indexOf("prependAnchorRef.current = ")).toBeGreaterThan(0);
    expect(body.indexOf("prependAnchorRef.current = ")).toBeLessThan(body.indexOf("await load()"));
  });
});
