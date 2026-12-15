/**
 * A passkey authenticator in software (ES256), for unit tests of the viewer's transport where no
 * browser exists. It builds the same `authenticatorData` and `clientDataJSON` a platform
 * authenticator does, with user verification on (or off, to test refusals). The browser e2e uses
 * Chromium's own virtual authenticator instead.
 */
import { toBase64Url } from "../../src/web/remote-viewer/transport/webauthn";
import type { Bytes } from "../../src/web/remote-viewer/transport/sealed-channel-format";
import type { EnrollOptions, PasskeyAssertion, PasskeyRegistration } from "../../src/web/remote-viewer/transport/webauthn";

async function sha256(b: Bytes): Promise<Bytes> { return new Uint8Array(await crypto.subtle.digest("SHA-256", b)); }

/** Raw `r || s` to DER, the form authenticators return. */
function rawToDer(raw: Bytes): Bytes {
  const int = (v: Bytes) => {
    let i = 0;
    while (i < v.length - 1 && v[i] === 0) i++;
    let b = v.subarray(i);
    if (b[0]! & 0x80) { const p = new Uint8Array(b.length + 1); p.set(b, 1); b = p; }
    return [0x02, b.length, ...b];
  };
  const body = [...int(raw.subarray(0, 32)), ...int(raw.subarray(32))];
  return new Uint8Array([0x30, body.length, ...body]);
}

export class SoftwareAuthenticator {
  private key!: CryptoKeyPair;
  private credId = crypto.getRandomValues(new Uint8Array(16));
  counter = 0; flags = 0x18; crossOrigin = false; topOrigin: string | undefined; zeroCount = true;
  rpId = "";
  verifyUser = true;
  /** The `user.id` given at creation, returned with every assertion as a platform passkey does. */
  userHandle = "";

  constructor(public origin: string) {}

  async init(): Promise<this> {
    this.key = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]) as CryptoKeyPair;
    return this;
  }

  private async authData(attested: boolean): Promise<Bytes> {
    const flags = this.flags | 0x01 | (this.verifyUser ? 0x04 : 0) | (attested ? 0x40 : 0);
    const head = new Uint8Array(37);
    head.set(await sha256(new TextEncoder().encode(this.rpId)));
    head[32] = flags;
    new DataView(head.buffer).setUint32(33, this.zeroCount ? 0 : ++this.counter);
    if (!attested) return head;
    // aaguid (16 zero bytes), credId length, credId; the COSE key is omitted because the service
    // reads the key from the separate `publicKey` field.
    const tail = new Uint8Array(16 + 2 + this.credId.length);
    tail[16] = this.credId.length >> 8;
    tail[17] = this.credId.length & 0xff;
    tail.set(this.credId, 18);
    const out = new Uint8Array(head.length + tail.length);
    out.set(head);
    out.set(tail, head.length);
    return out;
  }

  private clientData(type: string, challenge: Bytes): Bytes {
    return new TextEncoder().encode(JSON.stringify({ type, challenge: toBase64Url(challenge), origin: this.origin, crossOrigin: this.crossOrigin, ...(this.topOrigin ? { topOrigin: this.topOrigin } : {}) }));
  }

  create = async (opts: EnrollOptions): Promise<PasskeyRegistration> => {
    this.rpId = opts.rpId;
    this.userHandle = opts.userId;
    const ad = await this.authData(true);
    return {
      credId: toBase64Url(this.credId),
      authenticatorData: toBase64Url(ad),
      clientDataJSON: toBase64Url(this.clientData("webauthn.create", opts.challenge)),
      alg: -7,
      publicKey: toBase64Url(new Uint8Array(await crypto.subtle.exportKey("spki", this.key.publicKey))),
    };
  };

  sign = async (opts: { challenge: Bytes; rpId: string }): Promise<PasskeyAssertion> => {
    this.rpId = opts.rpId;
    const ad = await this.authData(false);
    const cdj = this.clientData("webauthn.get", opts.challenge);
    const signed = new Uint8Array(ad.length + 32);
    signed.set(ad);
    signed.set(await sha256(cdj), ad.length);
    const raw = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, this.key.privateKey, signed));
    return {
      credId: toBase64Url(this.credId),
      authenticatorData: toBase64Url(ad),
      clientDataJSON: toBase64Url(cdj),
      signature: toBase64Url(rawToDer(raw)),
      ...(this.userHandle ? { userHandle: this.userHandle } : {}),
    };
  };
}