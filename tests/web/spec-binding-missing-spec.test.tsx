/**
 * A chat bound to a spec whose folder is gone ("Spec not found: building-web-based-linux-os", a chat that
 * once started a spec in Spec mode) used to keep a spec pane open on "Could not load the spec". `useSpec` now
 * says `missing` for a 404 (and only a 404), so the chat can drop the pane; `useSessionSpec` re-asks which
 * spec the chat is bound to when another spec appears, so "Start here" re-binds it.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { useSpec, useSessionSpec } = await import("../../src/web/hooks/use-spec");

afterAll(uninstallDom);

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const failure = (status: number, error: string) =>
  new Response(JSON.stringify({ ok: false, error }), { status, headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

describe("useSpec on a spec that does not exist", () => {
  for (const [status, missing] of [[404, true], [500, false]] as const) {
    it("HTTP " + status + " → missing=" + missing + ", and the error text is kept", async () => {
      installGlobal("fetch", () => Promise.resolve(failure(status, "Spec not found: building-web-based-linux-os")));
      function Probe() {
        const s = useSpec("nesku", "building-web-based-linux-os");
        return <p>{"missing=" + s.missing + " error=" + s.error}</p>;
      }
      const view = await mount(<Probe />);
      try {
        await settle();
        expect(view.container.textContent).toBe("missing=" + missing + " error=Spec not found: building-web-based-linux-os");
      } finally { await view.unmount(); }
    });
  }

  it("is not missing once the spec loads", async () => {
    installGlobal("fetch", () => Promise.resolve(envelope({ slug: "a", title: "A" })));
    function Probe() {
      const s = useSpec("nesku", "a");
      return <p>{"missing=" + s.missing + " spec=" + (s.spec ? "yes" : "no")}</p>;
    }
    const view = await mount(<Probe />);
    try {
      await settle();
      expect(view.container.textContent).toBe("missing=false spec=yes");
    } finally { await view.unmount(); }
  });
});

describe("useSessionSpec when the bound spec is gone", () => {
  it("asks again when another spec changes, so the chat can be bound to the new one", async () => {
    let binding = { slug: "building-web-based-linux-os", taskId: null, providerId: "claude" };
    let asked = 0;
    installGlobal("fetch", () => { asked++; return Promise.resolve(envelope(binding)); });
    function Probe() {
      const b = useSessionSpec("nesku", "chat-1");
      return <p>{`slug=${b === undefined ? "?" : b?.slug ?? "none"}`}</p>;
    }
    const view = await mount(<Probe />);
    try {
      await settle();
      expect(view.container.textContent).toBe("slug=building-web-based-linux-os");
      const before = asked;
      binding = { slug: "fresh-spec", taskId: null, providerId: "claude" };
      await act(async () => { window.dispatchEvent(new CustomEvent("spec:changed", { detail: { projectName: "nesku", slug: "fresh-spec" } })); });
      await settle(400);
      expect(asked).toBeGreaterThan(before);
      expect(view.container.textContent).toBe("slug=fresh-spec");
    } finally { await view.unmount(); }
  });
});
