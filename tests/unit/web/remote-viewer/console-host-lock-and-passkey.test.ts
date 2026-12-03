import { describe, expect, test } from "bun:test";
import { byeText } from "../../../../src/web/remote-viewer/console-host/console-host-gate";
import { passkeyShortId } from "../../../../src/web/remote-viewer/console-host/use-console-host-connection";
import { isValidViewerMessage } from "../../../../src/web/remote-viewer/transport/service-protocol";

describe("why the machine ended the session", () => {
  test("nobody at the machine's screen is not a different user", () => {
    const t = byeText("no-console-user");
    expect(t).toBe("Nobody is signed in at the machine's screen (a Remote Desktop/RDP connection may have taken the session). Sign in at the machine or over Tailscale.");
    expect(t).not.toContain("different user");
  });

  test("a different user keeps its own wording", () => {
    expect(byeText("wrong-user")).toBe("This PPM runs as a different user than the one signed in at the machine.");
  });
});

describe("Lock", () => {
  test("is a message the viewer may send, with no fields", () => {
    expect(isValidViewerMessage({ t: "lock" })).toBe(true);
    expect(isValidViewerMessage({ t: "lock", now: true })).toBe(false);
  });
});

describe("which passkey this device used", () => {
  const credId = "Ab3_xY9-QwErTyUiOp";

  test("the first 8 characters of the credential id, as the machine's passkey list shows it", () => {
    expect(passkeyShortId({}, credId)).toBe("Ab3_xY9-");
  });

  test("the service's own field wins when it sends one", () => {
    expect(passkeyShortId({ passkeyId: "Zz12Yy34" }, credId)).toBe("Zz12Yy34");
    expect(passkeyShortId({ passkeyId: "Zz12Yy34LONGER" }, null)).toBe("Zz12Yy34");
  });

  test("nothing known: nothing shown", () => {
    expect(passkeyShortId({}, null)).toBeNull();
    expect(passkeyShortId({ passkeyId: 42 }, null)).toBeNull();
    expect(passkeyShortId({ passkeyId: "" }, null)).toBeNull();
  });
});
