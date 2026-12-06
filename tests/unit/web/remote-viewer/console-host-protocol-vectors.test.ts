/**
 * The viewer against the service's own test vectors (`native/ppm-console-host/protocol/vectors`).
 * Every byte the viewer computes — hello frame, transcript hash, session keys, sealed frames,
 * passkey challenges, enrolment and resume proofs, media headers — must equal the Rust core's.
 */
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  SealedChannel, deriveDirectionKeys, ecdhShared, sessionKeysFor,
} from "../../../../src/web/remote-viewer/transport/sealed-channel";
import {
  authChallenge, decodeAudioHeader, decodePlainFrame, decodeVideoHeader, encodeAudioHeader, encodeHelloFrame,
  encodeVideoHeader, enrollChallenge, enrollCodeKey, enrollProofs, formatEnrollCode, isServiceMessage,
  isValidViewerMessage, normalizeEnrollCode, resumeProof, transcriptHash, verifyStaticSignature,
  confirmChallenge, enrollCodeChallenge, userHandleFor,
} from "../../../../src/web/remote-viewer/transport/service-protocol";
import { CONFIRM_SURFACE_BYTE } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";
import { fromBase64Url, toBase64Url } from "../../../../src/web/remote-viewer/transport/webauthn";

const VECTORS = join(import.meta.dir, "../../../../native/ppm-console-host/protocol/vectors");
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const load = (name: string): any => JSON.parse(readFileSync(join(VECTORS, name), "utf-8"));
const hex = (h: string) => new Uint8Array(h.match(/../g)!.map((b) => parseInt(b, 16)));
const toHex = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, "0")).join("");

/** A P-256 private key from its scalar and public point, the only form WebCrypto imports. */
async function importEcdhPrivate(scalarHex: string, publicB64u: string): Promise<CryptoKey> {
  const pub = fromBase64Url(publicB64u);
  return crypto.subtle.importKey("jwk", {
    kty: "EC", crv: "P-256",
    d: toBase64Url(hex(scalarHex)), x: toBase64Url(pub.subarray(1, 33)), y: toBase64Url(pub.subarray(33, 65)),
  }, { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
}

describe("handshake vectors", () => {
  for (const c of load("handshake.json").cases) {
    test(`${c.path}: hello, transcript, keys, static signature, passkey challenges`, async () => {
      const clientEph = fromBase64Url(c.clientEph);
      expect(toHex(encodeHelloFrame(c.path, clientEph))).toBe(c.helloFrame);

      const shared = await ecdhShared(await importEcdhPrivate(c.clientEphPrivate, c.clientEph), fromBase64Url(c.serviceEph));
      expect(toHex(shared)).toBe(c.ecdhShared);

      const th = await transcriptHash(c.path, clientEph, c);
      expect(toHex(th)).toBe(c.transcriptHash);

      const keys = await deriveDirectionKeys(shared, th);
      expect(toHex(keys.c2s)).toBe(c.keyClientToService);
      expect(toHex(keys.s2c)).toBe(c.keyServiceToClient);

      expect(await verifyStaticSignature(c.serviceStatic, c.staticSig, th)).toBe(true);
      const flipped = th.slice();
      flipped[0]! ^= 0x01;
      expect(await verifyStaticSignature(c.serviceStatic, c.staticSig, flipped)).toBe(false);

      expect(toBase64Url(await authChallenge(th))).toBe(c.authChallenge);
      expect(toBase64Url(await enrollChallenge(th))).toBe(c.enrollChallenge);
    });
  }
});

describe("the tunnel door", () => {
  // The service's vectors carry the direct and relay doors. The tunnel door differs only in its
  // path byte (0x03) and the hello's `path`; both are computed here from the spec's own layout,
  // independently of the viewer's code, and checked against what the viewer sends and hashes.
  const c = load("handshake.json").cases.find((x: { path: string }) => x.path === "direct");
  const label = new TextEncoder().encode("ppm-console-host/1 transcript");

  test("hello carries path tunnel, byte for byte like the direct hello", () => {
    const tunnelHello = c.helloFrame.replace(toHex(new TextEncoder().encode('"direct"')), toHex(new TextEncoder().encode('"tunnel"')));
    expect(toHex(encodeHelloFrame("tunnel", fromBase64Url(c.clientEph)))).toBe(tunnelHello);
  });

  test("the transcript binds PATH_BYTE.tunnel, so no other door's signature verifies on it", async () => {
    const parts = [label, new Uint8Array([0x00, 0x03]), fromBase64Url(c.clientEph), fromBase64Url(c.serviceEph), fromBase64Url(c.serviceStatic), fromBase64Url(c.nonce)];
    const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
    let o = 0;
    for (const p of parts) { all.set(p, o); o += p.length; }
    const expected = new Uint8Array(await crypto.subtle.digest("SHA-256", all));
    const th = await transcriptHash("tunnel", fromBase64Url(c.clientEph), c);
    expect(toHex(th)).toBe(toHex(expected));
    expect(toHex(th)).not.toBe(c.transcriptHash);
    expect(await verifyStaticSignature(c.serviceStatic, c.staticSig, th)).toBe(false);
  });

  test("the same layout reproduces the service's own direct transcript", async () => {
    const parts = [label, new Uint8Array([0x00, 0x01]), fromBase64Url(c.clientEph), fromBase64Url(c.serviceEph), fromBase64Url(c.serviceStatic), fromBase64Url(c.nonce)];
    const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
    let o = 0;
    for (const p of parts) { all.set(p, o); o += p.length; }
    expect(toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", all)))).toBe(c.transcriptHash);
  });
});

describe("sealed frame vectors", () => {
  const v = load("frames.json");
  const raw = { c2s: hex(v.keyClientToService), s2c: hex(v.keyServiceToClient) };

  test("every valid frame opens in order, and the viewer's own seals are byte-exact", async () => {
    const viewer = new SealedChannel(await sessionKeysFor(raw, "viewer"));
    const service = new SealedChannel(await sessionKeysFor(raw, "service"));
    for (const f of v.valid) {
      const frame = hex(f.frame);
      if (f.direction === "s2c") {
        const opened = await viewer.open(frame);
        expect(opened.kind).toBe(f.kind);
        expect(toHex(opened.payload)).toBe(f.plaintext);
        // The service skipped nothing; replay its seal to prove the layout matches.
        expect(toHex(await service.seal(f.kind, hex(f.plaintext)))).toBe(f.frame);
      } else {
        expect(toHex(await viewer.seal(f.kind, hex(f.plaintext)))).toBe(f.frame);
        expect(toHex((await service.open(frame)).payload)).toBe(f.plaintext);
      }
    }
  });

  for (const f of v.invalid) {
    test(`refused: ${f.why}`, async () => {
      const role = f.direction === "s2c" ? "viewer" : "service";
      const ch = new SealedChannel(await sessionKeysFor(raw, role));
      // Bring the receiver to the counter the vector expects with the valid frames before it.
      const before = v.valid.filter((x: { direction: string }) => x.direction === f.direction).slice(0, f.expectedCounter);
      for (const x of before) await ch.open(hex(x.frame));
      await expect(ch.open(hex(f.frame))).rejects.toThrow();
      expect(ch.isClosed).toBe(true);
    });
  }
});

describe("enrolment code and resume vectors", () => {
  const v = load("codes.json");
  const th = hex(v.transcriptHash);

  test("typed codes normalise as the service does", () => {
    for (const n of v.normalize) expect(normalizeEnrollCode(n.typed)).toBe(n.normalized);
    expect(formatEnrollCode(v.code)).toBe(v.display);
  });

  test("code key and both proofs", async () => {
    expect(toHex(await enrollCodeKey(v.code, th))).toBe(v.codeKey);
    const proofs = await enrollProofs(v.code, th);
    expect(proofs.client).toBe(v.clientProof);
    expect(proofs.service).toBe(v.serviceProof);
  });

  test("resume proof", async () => {
    expect(await resumeProof(v.resumeSecret, th)).toBe(v.resumeProof);
  });
});

describe("per-action confirmation vectors", () => {
  const v = load("confirm.json");
  test("surface bytes match the service's", () => {
    expect(CONFIRM_SURFACE_BYTE).toEqual(v.surfaceBytes);
  });
  for (const c of v.cases) {
    test(`confirmation ${c.n} on ${c.surface}`, async () => {
      const ch = await confirmChallenge(hex(v.transcriptHash), v.sessionId, c.surface, c.n, v.nonce);
      expect(toBase64Url(ch)).toBe(c.challenge);
    });
  }
  for (const c of v.enrollCodeCases) {
    test(`the relay's scan before enrollment code ${c.n}`, async () => {
      const ch = await enrollCodeChallenge(hex(v.transcriptHash), v.sessionId, c.n, v.nonce);
      expect(toBase64Url(ch)).toBe(c.challenge);
    });
  }
});

describe("user handle vectors", () => {
  for (const c of load("handshake.json").cases) {
    test(`${c.path}: the passkey's user handle is the hash of the service key`, async () => {
      expect(await userHandleFor(c.serviceStatic)).toBe(c.userHandle);
    });
  }
});

describe("media header vectors", () => {
  const v = load("media.json");
  test("video", () => {
    const h = decodeVideoHeader(hex(v.video.header))!;
    expect(h).toMatchObject({ codec: v.video.codecByte, display: v.video.display, seq: v.video.seq, width: v.video.width, height: v.video.height });
    expect(h.tsUs).toBe(BigInt(v.video.tsUs));
    expect((h.flags & 1) === 1).toBe(v.video.key);
    expect((h.flags & 2) === 2).toBe(v.video.reset);
    expect(toHex(encodeVideoHeader(h))).toBe(v.video.header);
  });
  test("audio", () => {
    const h = decodeAudioHeader(hex(v.audio.header))!;
    expect(h).toMatchObject({ codec: v.audio.codecByte, channels: v.audio.channels, seq: v.audio.seq });
    expect(h.tsUs).toBe(BigInt(v.audio.tsUs));
    expect(toHex(encodeAudioHeader(h))).toBe(v.audio.header);
  });
});

describe("message vectors", () => {
  const v = load("messages.json");
  test("every message the service accepts passes the viewer's check", () => {
    for (const json of v.viewerValid) expect([json, isValidViewerMessage(JSON.parse(json))]).toEqual([json, true]);
  });
  for (const bad of v.viewerInvalid) {
    test(`the viewer never sends: ${bad.why}`, () => {
      expect(isValidViewerMessage(JSON.parse(bad.json))).toBe(false);
    });
  }
  test("every service message shape is understood", () => {
    for (const msg of v.serviceExamples) expect([msg.t, isServiceMessage(msg)]).toEqual([msg.t, true]);
  });
  test("a plain challenge frame decodes", () => {
    const challenge = v.serviceExamples[0];
    const frame = new Uint8Array([1, ...new TextEncoder().encode(JSON.stringify(challenge))]);
    expect(decodePlainFrame(frame)).toEqual(challenge);
  });
});
