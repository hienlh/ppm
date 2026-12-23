/**
 * ppm/290: a redeploy that keeps the version still renames the files under /assets. The page then
 * learns it from the app page the server serves now, and offers one reload.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import * as sonner from "sonner";
import { installDom, installGlobal, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
installGlobal("DOMParser", (window as unknown as { DOMParser: typeof DOMParser }).DOMParser);
const { checkServerBuild, checkServerOnReady, entryScript, resetStaleWebCheckForTests } = await import("../../src/web/lib/stale-web-version");

const OLD = "/assets/index-AAAA.js";
const NEW = "/assets/index-BBBB.js";
const appPage = (entry: string) => `<!doctype html><html><head><script type="module" crossorigin src="${entry}"></script></head><body></body></html>`;
const LOGIN = `<!doctype html><html><head><script src="/login.js"></script></head><body>Sign in</body></html>`;
const html = (body: string, status = 200, type = "text/html; charset=utf-8") => new Response(body, { status, headers: { "content-type": type } });

let served: () => Promise<Response>;
let fetched: string[];
let toasts: string[];
let fetchSpy: { mockRestore(): void };
let toastSpy: { mockRestore(): void };
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((r) => setTimeout(r, 0)); };

beforeEach(() => {
  resetStaleWebCheckForTests();
  fetched = [];
  toasts = [];
  served = async () => html(appPage(NEW));
  fetchSpy = spyOn(globalThis, "fetch").mockImplementation(((url: string) => { fetched.push(url); return served(); }) as unknown as typeof fetch);
  toastSpy = spyOn(sonner, "toast").mockImplementation(((title: string) => { toasts.push(title); return 1; }) as unknown as typeof sonner.toast);
});
afterEach(() => {
  fetchSpy.mockRestore();
  toastSpy.mockRestore();
  document.head.innerHTML = "";
});

describe("checkServerBuild", () => {
  it("offers one reload when the served page starts from another file", async () => {
    expect(await checkServerBuild(OLD)).toBe(true);
    expect(await checkServerBuild(OLD)).toBe(false);
    expect(toasts).toEqual(["PPM was updated"]);
    expect(fetched[0]).toStartWith("/index.html?build-check=");
    served = async () => html(appPage("/assets/index-CCCC.js"));
    expect(await checkServerBuild(OLD)).toBe(true);
  });

  it("says nothing for the same build, another page, an error or a page with no entry", async () => {
    for (const answer of [() => html(appPage(OLD)), () => html(LOGIN), () => html(appPage(NEW), 502), () => html(appPage(NEW), 200, "application/json")]) {
      served = async () => answer();
      expect(await checkServerBuild(OLD)).toBe(false);
    }
    expect(toasts).toEqual([]);
  });

  it("asks again after a request that failed", async () => {
    served = async () => { throw new TypeError("Failed to fetch"); };
    expect(await checkServerBuild(OLD)).toBe(false);
    served = async () => html(appPage(NEW));
    expect(await checkServerBuild(OLD)).toBe(true);
  });

  it("asks nothing from a page that was not built (vite dev)", async () => {
    expect(await checkServerBuild(null)).toBe(false);
    expect(fetched).toEqual([]);
  });
});

describe("on global_ready", () => {
  const running = () => { document.head.innerHTML = `<script type="module" src="${OLD}"></script>`; };

  it("reads the running page's entry and runs one request at a time", async () => {
    running();
    expect(entryScript(document)).toBe(OLD);
    checkServerOnReady("1.0.0", "1.0.0");
    checkServerOnReady("1.0.0", "1.0.0");
    await settle();
    expect(fetched).toHaveLength(1);
    expect(toasts).toEqual(["PPM was updated"]);
  });

  it("keeps the version toast alone when the versions differ", async () => {
    running();
    checkServerOnReady("1.0.1", "1.0.0");
    checkServerOnReady("1.0.1", "1.0.0");
    await settle();
    expect(fetched).toEqual([]);
    expect(toasts).toEqual(["PPM was updated to 1.0.1"]);
  });

  it("still checks the build with a server that sends no version", async () => {
    running();
    checkServerOnReady(undefined, "1.0.0");
    await settle();
    expect(toasts).toEqual(["PPM was updated"]);
  });
});
