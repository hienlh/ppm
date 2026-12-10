/**
 * The end-to-end sealed channel between the viewer and the console host service.
 *
 * Both paths use it: the direct path (TLS to `:8444` underneath) and the relay through PPM,
 * where PPM, Cloudflare and anything on the LAN must see only ciphertext. Keys come from an
 * ECDH between two ephemeral keys, salted with the handshake transcript hash, so a party in the
 * middle that swaps a key ends up with keys nobody else has.
 *
 * A sealed frame is `kind (1) || counter (u64 BE) || AES-256-GCM(plaintext) || tag (16)`, with the
 * nonce `00000000 || counter` and the kind byte as AAD. Each direction has its own key and its
 * own counter, starting at 0 and rising by exactly one: a repeated, skipped or older counter is
 * a replay, a drop or a reorder, and the channel closes rather than reading on.
 *
 * Only WebCrypto is used, so this runs in any secure context and under `bun:test`.
 */
import { FRAME_LIMITS, FrameKind, LABELS, SEALED_FRAME, type Bytes } from "./sealed-channel-format";

export class SealedChannelError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "SealedChannelError";
  }
}

export interface EphemeralKeyPair {
  privateKey: CryptoKey;
  /** Uncompressed SEC1 point (65 bytes), the form sent on the wire. */
  publicRaw: Bytes;
}

export async function generateEphemeralKeyPair(): Promise<EphemeralKeyPair> {
  const pair = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]) as CryptoKeyPair;
  const publicRaw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  return { privateKey: pair.privateKey, publicRaw };
}

export async function sha256(bytes: Bytes): Promise<Bytes> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
}

export function concatBytes(...parts: readonly Bytes[]): Bytes {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let off = 0;
  for (const p of parts) { out.set(p, off); off += p.length; }
  return out;
}

/** `label || 0x00 || data`, the shape every labelled hash and MAC in the protocol takes. */
export function labelled(label: string, data: Bytes): Bytes {
  return concatBytes(new TextEncoder().encode(label), new Uint8Array([0]), data);
}

export async function ecdhShared(ours: CryptoKey, theirsRaw: Bytes): Promise<Bytes> {
  const theirs = await crypto.subtle.importKey("raw", theirsRaw, { name: "ECDH", namedCurve: "P-256" }, false, []);
  return new Uint8Array(await crypto.subtle.deriveBits({ name: "ECDH", public: theirs }, ours, 256));
}

export async function hkdf32(ikm: Bytes, salt: Bytes, info: string): Promise<Bytes> {
  const key = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
  return new Uint8Array(await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt, info: new TextEncoder().encode(info) }, key, 256,
  ));
}

/** The two direction keys as raw bytes: `c2s` seals what the viewer sends, `s2c` what the service sends. */
export async function deriveDirectionKeys(shared: Bytes, transcriptHash: Bytes): Promise<{ c2s: Bytes; s2c: Bytes }> {
  return {
    c2s: await hkdf32(shared, transcriptHash, LABELS.c2s),
    s2c: await hkdf32(shared, transcriptHash, LABELS.s2c),
  };
}

export interface SessionKeys {
  send: CryptoKey;
  receive: CryptoKey;
}

const importAes = (raw: Bytes) => crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);

/** Which raw key this side sends with follows from its role, so both ends agree without asking. */
export async function sessionKeysFor(keys: { c2s: Bytes; s2c: Bytes }, role: "viewer" | "service"): Promise<SessionKeys> {
  const c2s = await importAes(keys.c2s);
  const s2c = await importAes(keys.s2c);
  return role === "viewer" ? { send: c2s, receive: s2c } : { send: s2c, receive: c2s };
}

function nonceFor(counter: bigint): Bytes {
  const nonce = new Uint8Array(12);
  new DataView(nonce.buffer).setBigUint64(4, counter);
  return nonce;
}

const SEALED_KINDS = new Set<number>([FrameKind.control, FrameKind.video, FrameKind.audio]);

export interface OpenedFrame {
  kind: number;
  counter: bigint;
  payload: Bytes;
}

/**
 * One live channel. Frames must be opened in the order the socket delivered them — which a
 * WebSocket and the relay's pipe both preserve — and sealed in the order they are sent.
 */
export class SealedChannel {
  private sendCounter = 0n;
  private expectedReceive = 0n;
  private closed = false;

  constructor(
    private readonly keys: SessionKeys,
    /** The largest frame accepted from the peer. The viewer receives service frames (4 MiB). */
    private readonly maxReceiveBytes: number = FRAME_LIMITS.serviceFrameBytes,
  ) {}

  get isClosed(): boolean {
    return this.closed;
  }

  close(): void {
    this.closed = true;
  }

  async seal(kind: number, payload: Bytes): Promise<Bytes> {
    if (this.closed) throw new SealedChannelError("channel closed");
    if (!SEALED_KINDS.has(kind)) throw new SealedChannelError("not a sealed frame kind");
    if (this.sendCounter > SEALED_FRAME.maxCounter) throw new SealedChannelError("counter exhausted");
    // Taken before the await so two seals in flight never share a counter.
    const counter = this.sendCounter++;
    const ct = new Uint8Array(await crypto.subtle.encrypt(
      { name: "AES-GCM", iv: nonceFor(counter), additionalData: new Uint8Array([kind]), tagLength: 128 },
      this.keys.send,
      payload,
    ));
    const frame = new Uint8Array(SEALED_FRAME.headerBytes + ct.length);
    frame[0] = kind;
    new DataView(frame.buffer).setBigUint64(1, counter);
    frame.set(ct, SEALED_FRAME.headerBytes);
    return frame;
  }

  /** Opens one frame, or closes the channel and throws: a frame that does not authenticate is an
   *  attack or a broken peer, and neither is fixed by reading on. */
  async open(frame: Bytes): Promise<OpenedFrame> {
    if (this.closed) throw new SealedChannelError("channel closed");
    try {
      if (frame.length < SEALED_FRAME.headerBytes + SEALED_FRAME.tagBytes) throw new SealedChannelError("frame too short");
      if (frame.length > this.maxReceiveBytes) throw new SealedChannelError("frame too large");
      const kind = frame[0]!;
      if (!SEALED_KINDS.has(kind)) throw new SealedChannelError("unknown frame kind");
      const counter = new DataView(frame.buffer, frame.byteOffset, frame.byteLength).getBigUint64(1);
      if (counter !== this.expectedReceive) {
        throw new SealedChannelError(counter < this.expectedReceive ? "counter repeated or went back" : "counter skipped");
      }
      let plain: ArrayBuffer;
      try {
        plain = await crypto.subtle.decrypt(
          { name: "AES-GCM", iv: nonceFor(counter), additionalData: new Uint8Array([kind]), tagLength: 128 },
          this.keys.receive,
          frame.subarray(SEALED_FRAME.headerBytes),
        );
      } catch {
        throw new SealedChannelError("frame did not authenticate");
      }
      this.expectedReceive = counter + 1n;
      return { kind, counter, payload: new Uint8Array(plain) };
    } catch (e) {
      this.closed = true;
      throw e;
    }
  }
}
