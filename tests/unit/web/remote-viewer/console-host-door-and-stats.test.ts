import { describe, expect, test } from "bun:test";
import { readConsoleDoor } from "../../../../src/web/console-host-page/console-door";
import {
  CONSOLE_HOST_MESSAGE_TYPE, FILE_DROP_MESSAGE_TYPE, FILE_PULL_MESSAGE_TYPE,
} from "../../../../src/web/console-host-page/embed-messages";
import {
  CONSOLE_HOST_FILE_DROP_MESSAGE, CONSOLE_HOST_FILE_PULL_MESSAGE, CONSOLE_HOST_FRAME_MESSAGE,
} from "../../../../src/shared/console-host";
import { consoleStatsExtra } from "../../../../src/web/remote-viewer/console-host/console-host-stats";
import { blockedText } from "../../../../src/web/remote-viewer/console-host/console-host-session-bar";

/** A document holding only the given `<meta>` tags. */
function docWith(metas: Record<string, string>) {
  return {
    querySelector: (sel: string) => {
      const name = /name="([^"]+)"/.exec(sel)?.[1];
      return name && name in metas ? { getAttribute: (a: string) => (a === "content" ? metas[name]! : null) } : null;
    },
  } as unknown as Pick<Document, "querySelector">;
}

describe("which door the page was served on", () => {
  test("the tunnel door is read from the service's meta tag", () => {
    expect(readConsoleDoor(docWith({ "ppm-console-door": "tunnel" }))).toBe("tunnel");
  });

  test("no meta tag, or anything else in it, is the direct door", () => {
    expect(readConsoleDoor(docWith({}))).toBe("direct");
    expect(readConsoleDoor(docWith({ "ppm-console-door": "relay" }))).toBe("direct");
    expect(readConsoleDoor(docWith({ "ppm-console-door": "" }))).toBe("direct");
  });
});

describe("messages with PPM's container", () => {
  test("the page uses PPM's own message names", () => {
    expect(CONSOLE_HOST_MESSAGE_TYPE).toBe(CONSOLE_HOST_FRAME_MESSAGE);
    expect(FILE_DROP_MESSAGE_TYPE).toBe(CONSOLE_HOST_FILE_DROP_MESSAGE);
    expect(FILE_PULL_MESSAGE_TYPE).toBe(CONSOLE_HOST_FILE_PULL_MESSAGE);
  });
});

describe("the machine's own figures in the stats box", () => {
  test("nothing before the first stats or round trip", () => {
    expect(consoleStatsExtra(null, null)).toBeNull();
  });

  test("fps, rate, encoder, queue and round trip, with the numbers as data attributes", () => {
    const extra = consoleStatsExtra({ encoder: "nvenc", fps: 29.6, kbps: 1830.4, queueMs: 4, dropped: 0, width: 1920, height: 1080 }, 23)!;
    expect(extra.line).toBe("machine 30 fps · 1830 kbps · nvenc · queue 4 ms · round trip 23 ms");
    expect(extra.data).toEqual({ "service-fps": 29.6, "service-kbps": 1830.4, "service-encoder": "nvenc", "queue-ms": 4, dropped: 0, "rtt-ms": 23 });
  });

  test("dropped frames are named only when there are some", () => {
    expect(consoleStatsExtra({ encoder: "x", fps: 10, kbps: 1, queueMs: 90, dropped: 7, width: 1, height: 1 }, null)!.line).toContain("dropped 7");
  });
});

describe("refusal notices", () => {
  const b = (reason: string, surface: string) => ({ reason, surface, at: 0 }) as never;

  test("a capped tunnel session points at Tailscale, the relay also at the machine's own address", () => {
    expect(blockedText(b("needs-direct", "uac"), "tunnel")).toBe("Through this address you can only watch this screen. To click it, open Remote Desktop over Tailscale.");
    expect(blockedText(b("needs-direct", "uac"), "relay")).toContain("over Tailscale or the machine's own address");
  });

  test("on the desktop, needs-direct is about full rights (privacy mode, an admin window)", () => {
    expect(blockedText(b("needs-direct", "desktop"), "tunnel")).toContain("needs the machine's full rights");
  });

  test("sound the machine cannot send, and the normal desktop only", () => {
    expect(blockedText(b("unsupported", "desktop"))).toBe("The machine does not offer that right now.");
    expect(blockedText(b("not-desktop", "lock"))).toBe("That only works on the normal desktop.");
  });
});
