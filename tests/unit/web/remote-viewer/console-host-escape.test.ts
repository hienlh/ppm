import { describe, expect, test } from "bun:test";
import {
  TAILSCALE_DOWNLOAD_URL, directPageUrl, escapeActions, escapeReasonFor, escapeText,
} from "../../../../src/web/remote-viewer/console-host/console-host-escape";

describe("why a capped session was refused", () => {
  test("administrator surfaces, the lock and sign-in screens, and Ctrl+Alt+Del's own screen", () => {
    for (const s of ["elevated", "uac", "secure"] as const) expect(escapeReasonFor(s)).toBe("admin");
    for (const s of ["lock", "login"] as const) expect(escapeReasonFor(s)).toBe("locked");
    expect(escapeReasonFor("cad")).toBe("sas");
    expect(escapeReasonFor("desktop")).toBe("full-rights");
  });

  test("the action just refused wins over the surface it was refused on", () => {
    expect(escapeReasonFor("lock", "sas")).toBe("sas");
    expect(escapeReasonFor("desktop", "privacy")).toBe("privacy");
  });
});

describe("the ways out it offers", () => {
  test("with the machine's own address: Open over Tailscale first, then Get Tailscale", () => {
    const a = escapeActions({ directOrigin: "https://hien-pc.tail0000.ts.net:8444" });
    expect(a.map((x) => [x.label, x.href, x.primary])).toEqual([
      ["Open over Tailscale", "https://hien-pc.tail0000.ts.net:8444/", true],
      ["Get Tailscale", TAILSCALE_DOWNLOAD_URL, false],
    ]);
  });

  test("without it, only Get Tailscale, and nothing for a way that does not exist yet", () => {
    for (const routes of [undefined, {}, { directOrigin: null }, { directOrigin: "javascript:alert(1)" }, { directOrigin: "not a url" }]) {
      expect(escapeActions(routes).map((x) => x.id)).toEqual(["get-tailscale"]);
    }
  });

  test("the address is reduced to its origin, so a path or query in status cannot steer the link", () => {
    expect(directPageUrl("https://pc.tail0000.ts.net:8444/embed?x=1#y")).toBe("https://pc.tail0000.ts.net:8444/");
  });
});

describe("what it says", () => {
  test("an administrator window adds that closing it also works", () => {
    expect(escapeText("admin", "relay").extra).toBe("Or close the admin window");
    for (const k of ["locked", "sas", "privacy", "full-rights"] as const) expect(escapeText(k, "relay").extra).toBeNull();
  });

  test("names the door it came through", () => {
    expect(escapeText("locked", "relay").body).toStartWith("Through PPM ");
    expect(escapeText("locked", "tunnel").body).toStartWith("Through this address ");
  });
});
