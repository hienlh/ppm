/**
 * ppm/286: a highlighter or grammar chunk that never arrives (PPM was upgraded under an open tab) is
 * asked for a bounded number of times, shared by every block, and then offers one reload. Also the
 * colours the chat's block changes for contrast: only it gets them, and they all reach 4.5:1.
 */
import { afterAll, describe, expect, it, jest, spyOn } from "bun:test";
import * as shiki from "shiki";
import dimmed from "@shikijs/themes/github-dark-dimmed";
import light from "@shikijs/themes/github-light";
import onedark from "@shikijs/themes/one-dark-pro";
import { installDom, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const staleWeb = await import("../../src/web/lib/stale-web-version");

type Adapter = typeof import("../../src/web/theme/adapters/shiki-adapter");
/** A copy nothing else has loaded yet. */
const fresh = (tag: string): Promise<Adapter> => import(`../../src/web/theme/adapters/shiki-adapter?${tag}` as string);
const GONE = new TypeError("Failed to fetch dynamically imported module");
const settle = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };

describe("chunks that never arrive", () => {
  it("are asked for three times however many blocks ask, then offer one reload", async () => {
    const create = spyOn(shiki, "createHighlighter").mockImplementation((() => Promise.reject(GONE)) as typeof shiki.createHighlighter);
    const offer = spyOn(staleWeb, "offerReload").mockImplementation(() => {});
    const warn = spyOn(console, "warn").mockImplementation(() => {});
    const adapter = await fresh("never");
    jest.useFakeTimers();
    try {
      const asks = () => Promise.allSettled(Array.from({ length: 400 }, (_, i) => adapter.highlightToHtml(`${i}`, "ts")));
      expect((await asks()).every((r) => r.status === "rejected")).toBe(true);
      expect(create).toHaveBeenCalledTimes(1);
      jest.advanceTimersByTime(2_000);
      await settle();
      expect(create).toHaveBeenCalledTimes(2);
      await asks(); // inside the wait: told the last error, no new load
      expect(create).toHaveBeenCalledTimes(2);
      expect(offer).not.toHaveBeenCalled();
      jest.advanceTimersByTime(10_000);
      await settle();
      await asks();
      jest.advanceTimersByTime(600_000);
      expect(create).toHaveBeenCalledTimes(3);
      expect(offer).toHaveBeenCalledTimes(1);
      expect(warn).toHaveBeenCalledTimes(1);
      expect(adapter.highlightSync("1", "ts")).toBeNull(); // the block stays readable plain text
    } finally {
      jest.useRealTimers();
      create.mockRestore();
      offer.mockRestore();
      warn.mockRestore();
    }
  });

  it("a grammar's chunk is not taken for a language that does not exist", async () => {
    const real = shiki.createHighlighter;
    let failures = 1;
    const create = spyOn(shiki, "createHighlighter").mockImplementation((async (options: Parameters<typeof real>[0]) => {
      const hl = await real(options);
      const load = hl.loadLanguage.bind(hl);
      hl.loadLanguage = ((...langs: Parameters<typeof load>) => (failures-- > 0 ? Promise.reject(GONE) : load(...langs))) as typeof load;
      return hl;
    }) as typeof real);
    const warn = spyOn(console, "warn").mockImplementation(() => {});
    const adapter = await fresh("grammar");
    let announced = 0;
    const heard = () => { announced++; };
    window.addEventListener("ppm:shiki-theme-change", heard);
    try {
      await expect(adapter.highlightToTokens("main = 1", "haskell")).rejects.toThrow("Failed to fetch");
      const tokens = await adapter.highlightToTokens("main = 1", "haskell");
      expect(tokens[0]!.length).toBeGreaterThan(1);
      expect(announced).toBe(1);
      await expect(adapter.highlightToHtml("x", "no-such-language")).resolves.toContain('class="shiki');
    } finally {
      window.removeEventListener("ppm:shiki-theme-change", heard);
      create.mockRestore();
      warn.mockRestore();
    }
  });
});

describe("colours changed for contrast", () => {
  it("reach the chat's block only", async () => {
    const adapter = await fresh("readable");
    const code = "// note\nconst a = 1";
    const plain = await adapter.highlightToHtml(code, "ts");
    const readable = await adapter.highlightToHtml(code, "ts", true);
    expect(plain.toLowerCase()).toContain("#768390");
    expect(readable.toLowerCase()).not.toContain("#768390");
    expect(adapter.highlightSync(code, "ts")).toBe(plain);
    expect(adapter.highlightSync(code, "ts", true)).toBe(readable);
    expect((await adapter.highlightToTokens(code, "ts"))[0]![0]!.color?.toLowerCase()).toBe("#768390");
  });

  it("leave no token of a built-in theme under 4.5:1 on the card or its diff tints", async () => {
    const { READABLE_COLORS } = await fresh("contrast");
    type Rgb = number[];
    const rgb = (h: string): Rgb => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
    const mix = (a: Rgb, b: Rgb, t: number): Rgb => a.map((v, i) => v * t + b[i]! * (1 - t));
    const lum = (c: Rgb) => {
      const [r, g, b] = c.map((v) => (v / 255 <= 0.04045 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r! + 0.7152 * g! + 0.0722 * b!;
    };
    const ratio = (a: Rgb, b: Rgb) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);
    // [card, success, error] of every built-in PPM theme drawn with each Shiki theme.
    const themes: Array<[any, [string, string, string][]]> = [
      [light, [["#ffffff", "#059f6b", "#dc2626"], ["#ffffff", "#16a06a", "#dc2626"], ["#ffffff", "#12a866", "#dc2626"]]],
      [dimmed, [["#141c2e", "#34d399", "#f87171"], ["#262932", "#3ecf8e", "#f2555a"]]],
      [onedark, [["#191b21", "#3ddc84", "#f87171"]]],
    ];
    const failing: string[] = [];
    for (const [theme, cards] of themes) {
      const backs = cards.flatMap(([card, ok, err]) => [rgb(card), mix(rgb(ok), rgb(card), 0.12), mix(rgb(err), rgb(card), 0.09)]);
      for (const rule of theme.settings ?? theme.tokenColors) {
        // A rule with a background of its own is drawn on that, not on the card.
        const colour = rule.settings?.background ? undefined : rule.settings?.foreground?.toLowerCase();
        if (!colour || !/^#[0-9a-f]{6}$/.test(colour) || ["#fafbfc", "#f6f8fa", "#2d333b"].includes(colour)) continue;
        const drawn = READABLE_COLORS[theme.name]?.[colour] ?? colour;
        const worst = Math.min(...backs.map((b) => ratio(rgb(drawn), b)));
        if (worst < 4.5) failing.push(`${theme.name} ${colour} -> ${drawn} ${worst.toFixed(2)}`);
      }
    }
    expect([...new Set(failing)]).toEqual([]);
  });
});
