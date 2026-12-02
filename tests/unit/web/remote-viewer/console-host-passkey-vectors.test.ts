/**
 * `passkeys.json` against two things: the viewer's own challenge derivation (what it hands to
 * WebAuthn), and the mock console host's passkey checks (what the e2e runs against until the
 * real binary exists), so the mock refuses exactly what the service refuses.
 */
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { authChallenge, enrollChallenge } from "../../../../src/web/remote-viewer/transport/service-protocol";
import { toBase64Url, fromBase64Url } from "../../../../src/web/remote-viewer/transport/webauthn";
import {
  verifyAssertion, verifyRegistration, type StoredCredential,
} from "../../../e2e/fixtures/console-host-viewer-mock/mock-passkey-verify";

const ROOT = join(import.meta.dir, "../../../../native/ppm-console-host/protocol/vectors");
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const v: any = JSON.parse(readFileSync(join(ROOT, "passkeys.json"), "utf-8"));
const relay = JSON.parse(readFileSync(join(ROOT, "handshake.json"), "utf-8")).cases.find((c: { path: string }) => c.path === "relay");
const th = new Uint8Array(relay.transcriptHash.match(/../g).map((b: string) => parseInt(b, 16)));

describe("passkey challenges", () => {
  test("the viewer derives the challenges the service expects", async () => {
    expect(toBase64Url(await authChallenge(th))).toBe(v.authChallenge);
    expect(toBase64Url(await enrollChallenge(th))).toBe(v.enrollChallenge);
  });
});

describe("assertions (mock service)", () => {
  for (const a of v.assertions) {
    test(a.case, async () => {
      const credential = v.credentials.find((c: StoredCredential) => c.id === a.credentialId) as StoredCredential | undefined;
      const run = verifyAssertion({
        credential: credential && { ...credential },
        path: a.verifyPath,
        challenge: fromBase64Url(v.authChallenge),
        authenticatorData: a.authenticatorData,
        clientDataJSON: a.clientDataJSON,
        signature: a.signature,
      });
      if ("ok" in a.expect) expect(await run).toBe(a.expect.ok);
      else await expect(run).rejects.toThrow(a.expect.error);
    });
  }
});

describe("registrations (mock service)", () => {
  for (const r of v.registrations) {
    test(r.case, async () => {
      const run = verifyRegistration({
        path: "relay",
        rpId: v.rpId,
        origin: v.origin,
        challenge: fromBase64Url(v.enrollChallenge),
        credId: r.credId,
        authenticatorData: r.authenticatorData,
        clientDataJSON: r.clientDataJSON,
        alg: r.alg,
        publicKey: r.publicKey,
        enrolledAt: 1764547200,
      });
      if ("ok" in r.expect) expect(await run).toEqual(r.expect.ok);
      else await expect(run).rejects.toThrow(r.expect.error);
    });
  }
});
