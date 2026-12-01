/**
 * The service's passkey checks, in TypeScript, for the mock console host the viewer e2e runs
 * against before the real binary exists. Same order and same failure messages as the Rust core
 * (`webauthn_verify.rs`), pinned by `native/ppm-console-host/protocol/vectors/passkeys.json`.
 */
import { fromBase64Url, toBase64Url } from "../../../../src/web/remote-viewer/transport/webauthn";
import type { Bytes } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";

export type Path = "direct" | "relay";

export interface StoredCredential {
  id: string;
  path: Path;
  alg: -7 | -8;
  /** ES256: uncompressed P-256 point; EdDSA: 32-byte Ed25519 key. base64url. */
  publicKey: string;
  rpId: string;
  origin: string;
  signCount: number;
  enrolledAt: number;
}

export class PasskeyVerifyError extends Error {}

const fail = (msg: string): never => { throw new PasskeyVerifyError(msg); };

async function sha256(b: Bytes): Promise<Bytes> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", b));
}

const eq = (a: Bytes, b: Bytes) => a.length === b.length && a.every((x, i) => x === b[i]);

interface ClientData { type: string; challenge: string; origin: string }

function readClientData(b64: string): ClientData {
  try { return JSON.parse(new TextDecoder().decode(fromBase64Url(b64))) as ClientData; } catch { return fail("clientDataJSON is not JSON"); }
}

function checkClientData(cd: ClientData, type: string, challenge: Bytes, origin: string): void {
  if (cd.type !== type) fail(`clientDataJSON type is ${cd.type}, expected ${type}`);
  if (cd.challenge !== toBase64Url(challenge)) fail("challenge does not match this connection");
  if (cd.origin !== origin) fail(`origin ${cd.origin} is not the enrolled origin`);
}

const FLAG_UP = 0x01;
const FLAG_UV = 0x04;
const FLAG_AT = 0x40;

async function checkAuthData(ad: Bytes, rpId: string): Promise<{ flags: number; signCount: number }> {
  if (ad.length < 37) fail("authenticatorData too short");
  if (!eq(ad.subarray(0, 32), await sha256(new TextEncoder().encode(rpId)))) fail("rpIdHash does not match");
  const flags = ad[32]!;
  if (!(flags & FLAG_UP)) fail("user presence flag missing");
  if (!(flags & FLAG_UV)) fail("user verification flag missing");
  return { flags, signCount: new DataView(ad.buffer, ad.byteOffset).getUint32(33) };
}

/** DER `SEQUENCE { INTEGER r, INTEGER s }` to the raw 64-byte `r || s` WebCrypto verifies. */
function derToRaw(der: Bytes): Bytes {
  if (der[0] !== 0x30) fail("signature is not DER");
  let off = 2;
  const int = () => {
    if (der[off] !== 0x02) fail("signature is not DER");
    const len = der[off + 1]!;
    let v = der.subarray(off + 2, off + 2 + len);
    off += 2 + len;
    while (v.length > 32 && v[0] === 0) v = v.subarray(1);
    if (v.length > 32) fail("signature is not DER");
    const out = new Uint8Array(32);
    out.set(v, 32 - v.length);
    return out;
  };
  const r = int();
  const s = int();
  const raw = new Uint8Array(64);
  raw.set(r, 0);
  raw.set(s, 32);
  return raw;
}

async function verifySignature(cred: StoredCredential, sig: Bytes, signed: Bytes): Promise<boolean> {
  try {
    if (cred.alg === -7) {
      const key = await crypto.subtle.importKey("raw", fromBase64Url(cred.publicKey), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
      return await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, derToRaw(sig), signed);
    }
    const key = await crypto.subtle.importKey("raw", fromBase64Url(cred.publicKey), { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, sig, signed);
  } catch (e) {
    if (e instanceof PasskeyVerifyError) throw e;
    return false;
  }
}

/** Checks an `auth` and returns the new signature counter to store. */
export async function verifyAssertion(opts: {
  credential: StoredCredential | undefined;
  path: Path;
  challenge: Bytes;
  authenticatorData: string;
  clientDataJSON: string;
  signature: string;
}): Promise<number> {
  const cred = opts.credential ?? fail("unknown credential");
  if (cred.path !== opts.path) fail("this passkey was enrolled for the other path");
  checkClientData(readClientData(opts.clientDataJSON), "webauthn.get", opts.challenge, cred.origin);
  const ad = fromBase64Url(opts.authenticatorData);
  const { signCount } = await checkAuthData(ad, cred.rpId);
  if ((signCount !== 0 || cred.signCount !== 0) && signCount <= cred.signCount) fail("signature counter went backwards");
  const cdj = fromBase64Url(opts.clientDataJSON);
  const signed = new Uint8Array(ad.length + 32);
  signed.set(ad);
  signed.set(await sha256(cdj), ad.length);
  if (!(await verifySignature(cred, fromBase64Url(opts.signature), signed))) fail("signature does not verify");
  return signCount;
}

/** Checks an `enroll-finish` and returns the credential to store. */
export async function verifyRegistration(opts: {
  path: Path;
  rpId: string;
  origin: string;
  challenge: Bytes;
  credId: string;
  authenticatorData: string;
  clientDataJSON: string;
  alg: number;
  publicKey: string;
  enrolledAt: number;
}): Promise<StoredCredential> {
  if (opts.alg !== -7 && opts.alg !== -8) fail(`algorithm ${opts.alg} is not accepted`);
  checkClientData(readClientData(opts.clientDataJSON), "webauthn.create", opts.challenge, opts.origin);
  const ad = fromBase64Url(opts.authenticatorData);
  const { flags } = await checkAuthData(ad, opts.rpId);
  if (!(flags & FLAG_AT) || ad.length < 55) fail("attested credential data missing");
  const idLen = (ad[53]! << 8) | ad[54]!;
  const idInData = ad.subarray(55, 55 + idLen);
  if (!eq(idInData, fromBase64Url(opts.credId))) fail("credential id differs from the one in authenticatorData");
  const alg = opts.alg as -7 | -8;
  let publicKey: string;
  try {
    const spki = fromBase64Url(opts.publicKey);
    const key = alg === -7
      ? await crypto.subtle.importKey("spki", spki, { name: "ECDSA", namedCurve: "P-256" }, true, ["verify"])
      : await crypto.subtle.importKey("spki", spki, { name: "Ed25519" }, true, ["verify"]);
    publicKey = toBase64Url(new Uint8Array(await crypto.subtle.exportKey("raw", key)));
  } catch {
    return fail("public key is not valid SPKI");
  }
  return {
    alg, enrolledAt: opts.enrolledAt, id: opts.credId, origin: opts.origin, path: opts.path,
    publicKey, rpId: opts.rpId, signCount: 0,
  };
}
