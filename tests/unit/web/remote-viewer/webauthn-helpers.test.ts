import { describe, expect, test } from "bun:test";
import {
  authenticatorDataHasUv, fromBase64Url, passkeysAvailable, signChallenge, toBase64Url,
} from "../../../../src/web/remote-viewer/transport/webauthn";

describe("passkey helpers", () => {
  test("base64url round-trips every byte value without padding", () => {
    const bytes = new Uint8Array(256).map((_, i) => i);
    const text = toBase64Url(bytes);
    expect(text).not.toMatch(/[+/=]/);
    expect([...fromBase64Url(text)]).toEqual([...bytes]);
  });

  test("the UV flag is bit 2 of the flags byte after the 32-byte RP ID hash", () => {
    const data = new Uint8Array(37);
    data[32] = 0x01; // user present only
    expect(authenticatorDataHasUv(data)).toBe(false);
    data[32] = 0x05; // present + verified
    expect(authenticatorDataHasUv(data)).toBe(true);
    expect(authenticatorDataHasUv(new Uint8Array(10))).toBe(false);
  });

  test("outside a secure browser page, signing refuses instead of calling the platform", async () => {
    expect(passkeysAvailable()).toBe(false);
    await expect(signChallenge({ challenge: new Uint8Array(32), rpId: "host.example" })).rejects.toMatchObject({ reason: "unsupported" });
  });
});
