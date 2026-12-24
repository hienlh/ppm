import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ConsoleHostGate, offersScanWithoutPin } from "../../src/web/remote-viewer/console-host/console-host-gate";
import { PASSKEY_FAILURE_TEXT, enrolmentSteps } from "../../src/web/remote-viewer/console-host/passkey-failure";
import { isValidViewerMessage } from "../../src/web/remote-viewer/transport/service-protocol";

for (const [reason, message] of Object.entries(PASSKEY_FAILURE_TEXT)) {
  test(`${reason} explains the failure and offers enrolment`, () => {
    const html = renderToStaticMarkup(<ConsoleHostGate state="closed" detail={reason} path="direct" onScan={async () => {}} onEnroll={async () => {}} onReconnect={() => {}} />);
    expect(html).toContain(message.replaceAll("'", "&#x27;"));
    expect(html).toContain('data-testid="console-host-use-code"');
  });
}
test("synced passkeys can be offered without browser storage on every door", () => {
  for (const path of ["direct", "relay", "tunnel"] as const) expect(offersScanWithoutPin(path)).toBe(true);
});
test("code requests name a door and reject unsupported fields", () => {
  for (const path of ["direct", "relay"]) expect(isValidViewerMessage({ t: "enroll-code-request", path })).toBe(true);
  expect(isValidViewerMessage({ t: "enroll-code-request" })).toBe(true);
  expect(isValidViewerMessage({ t: "enroll-code-request", path: "tunnel" })).toBe(false);
  expect(isValidViewerMessage({ t: "enroll-code-request", admin: true })).toBe(false);
  expect(enrolmentSteps("direct")).toContain("same Tailscale address");
  expect(enrolmentSteps("relay")).toContain("through PPM");
});
