/**
 * The console host protocol as the viewer computes it: plain frames, the handshake transcript
 * hash, the static-key signature check, the passkey challenges, the enrolment code and resume
 * proofs, the media headers, and a mirror of the service's message rules.
 *
 * The normative definition is `native/ppm-console-host/protocol/PROTOCOL.md`; every function
 * here is checked against its `vectors/*.json` (`tests/unit/web/remote-viewer/`).
 */
import {
  AUDIO_HEADER_BYTES, CONSOLE_HOST_PROTOCOL_VERSION, FRAME_LIMITS, FrameKind, LABELS, PATH_BYTE,
  CONFIRM_SURFACE_BYTE, SENSITIVE_SURFACES as SENSITIVE_SURFACE_LIST,
  VIDEO_FLAG_KEY, VIDEO_FLAG_RESET, VIDEO_HEADER_BYTES, VideoCodec,
  type AudioHeader, type ChallengeMsg, type HelloMsg, type Path, type ServiceMsg, type SurfaceKind, type VideoHeader,
  type ViewerMsg, type Bytes,
} from "./sealed-channel-format";
import { concatBytes, hkdf32, labelled, sha256 } from "./sealed-channel";
import { fromBase64Url, toBase64Url } from "./webauthn";

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

// ---- plain frames ------------------------------------------------------------------------------

/** `0x01 || JSON`. Keys in a fixed order so the same hello is the same bytes everywhere. */
export function encodeHelloFrame(path: Path, clientEph: Bytes, reclaim = false): Bytes {
  const hello: HelloMsg = { t: "hello", v: CONSOLE_HOST_PROTOCOL_VERSION, path, clientEph: toBase64Url(clientEph) };
  // `reclaim` only on the relay and only when asked: every other hello stays byte for byte the same.
  const extra = reclaim && path === "relay" ? `"reclaim":true,` : "";
  const json = `{"clientEph":${JSON.stringify(hello.clientEph)},"path":${JSON.stringify(hello.path)},${extra}"t":"hello","v":${hello.v}}`;
  return concatBytes(new Uint8Array([FrameKind.plain]), encoder.encode(json));
}

/** A plain frame from the service (`challenge`, or a `bye` before keys exist), or null. */
export function decodePlainFrame(frame: Bytes): ServiceMsg | null {
  if (frame[0] !== FrameKind.plain || frame.length - 1 > FRAME_LIMITS.plainJsonBytes) return null;
  return parseServiceJson(frame.subarray(1));
}

export function parseServiceJson(bytes: Bytes): ServiceMsg | null {
  try {
    const msg = JSON.parse(decoder.decode(bytes)) as ServiceMsg;
    return isServiceMessage(msg) ? msg : null;
  } catch {
    return null;
  }
}

// ---- handshake -----------------------------------------------------------------------------------

export async function transcriptHash(
  path: Path, clientEph: Bytes, challenge: Pick<ChallengeMsg, "serviceEph" | "serviceStatic" | "nonce">,
): Promise<Bytes> {
  return sha256(labelled(LABELS.transcript, concatBytes(
    new Uint8Array([PATH_BYTE[path]]),
    clientEph,
    fromBase64Url(challenge.serviceEph),
    fromBase64Url(challenge.serviceStatic),
    fromBase64Url(challenge.nonce),
  )));
}

/** The service's long-term key signs the transcript; ECDSA P-256/SHA-256, raw `r || s`. */
export async function verifyStaticSignature(serviceStatic: string, staticSig: string, th: Bytes): Promise<boolean> {
  try {
    const key = await crypto.subtle.importKey(
      "raw", fromBase64Url(serviceStatic), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"],
    );
    return await crypto.subtle.verify(
      { name: "ECDSA", hash: "SHA-256" }, key, fromBase64Url(staticSig), labelled(LABELS.staticSig, th),
    );
  } catch {
    return false;
  }
}

export const authChallenge = (th: Bytes) => sha256(labelled(LABELS.auth, th));

const USER_HANDLE_LABEL = LABELS.userHandle;
const CONFIRM_LABEL = LABELS.confirm;
const ENROLL_CODE_CONFIRM_LABEL = LABELS.enrollCodeConfirm;

/** Surfaces where, on the relay, every action needs its own fingerprint confirmation. */
export const SENSITIVE_SURFACES: ReadonlySet<SurfaceKind> = new Set(SENSITIVE_SURFACE_LIST);

/** The per-action confirmation messages (relay only), as the service defines them. */
export type ConfirmChallengeMsg = Extract<ServiceMsg, { t: "confirm-challenge" }>;
export type ConfirmedMsg = Extract<ServiceMsg, { t: "confirmed" }>;
export type ConfirmViewerMsg = Extract<ViewerMsg, { t: "confirm-begin" | "confirm" }>;
/** The relay's scan before a relay enrollment code. */
export type EnrollCodeChallengeMsg = Extract<ServiceMsg, { t: "enroll-code-challenge" }>;

/**
 * The WebAuthn challenge a relay session signs to be given one enrollment code: bound to this
 * connection (`th`), this session, the request's number and its single-use nonce, so neither the
 * sign-in nor an earlier request's scan answers it.
 */
export async function enrollCodeChallenge(th: Bytes, sessionId: string, n: number, nonce: string): Promise<Bytes> {
  const counter = new Uint8Array(4);
  new DataView(counter.buffer).setUint32(0, n);
  return sha256(labelled(ENROLL_CODE_CONFIRM_LABEL, concatBytes(th, fromBase64Url(sessionId), counter, fromBase64Url(nonce))));
}

/**
 * The WebAuthn challenge for one confirmation, bound to this connection (`th`), this session,
 * the surface the service saw, the confirmation's number and its single-use nonce.
 */
export async function confirmChallenge(th: Bytes, sessionId: string, surface: SurfaceKind, n: number, nonce: string): Promise<Bytes> {
  const tail = new Uint8Array(5);
  tail[0] = CONFIRM_SURFACE_BYTE[surface];
  new DataView(tail.buffer).setUint32(1, n);
  return sha256(labelled(CONFIRM_LABEL, concatBytes(th, fromBase64Url(sessionId), tail, fromBase64Url(nonce))));
}

/**
 * The passkey's `user.id`: a hash of the service's long-term key. Browsers keep passkeys apart
 * from page storage, so this is the one record of the enrolled key that a frame inside PPM and
 * the service's own tab both see, whichever of the two the device enrolled in.
 */
export async function userHandleFor(serviceStatic: string): Promise<string> {
  return toBase64Url(await sha256(labelled(USER_HANDLE_LABEL, fromBase64Url(serviceStatic))));
}
export const enrollChallenge = (th: Bytes) => sha256(labelled(LABELS.enroll, th));

async function hmac(key: Bytes, data: Bytes): Promise<Bytes> {
  const k = await crypto.subtle.importKey("raw", key, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", k, data));
}

// ---- enrolment code ------------------------------------------------------------------------------

export { formatEnrollCode, normalizeEnrollCode } from "./enroll-code-format";

export async function enrollCodeKey(code: string, th: Bytes): Promise<Bytes> {
  return hkdf32(encoder.encode(code), th, LABELS.enrollCode);
}

/** Each side proves it holds the code over this connection's transcript; a party in the middle
 *  without the code can produce neither. */
export async function enrollProofs(code: string, th: Bytes): Promise<{ client: string; service: string }> {
  const key = await enrollCodeKey(code, th);
  return {
    client: toBase64Url(await hmac(key, labelled(LABELS.enrollClient, th))),
    service: toBase64Url(await hmac(key, labelled(LABELS.enrollService, th))),
  };
}

/** Constant-time over the decoded bytes. */
export function proofsEqual(a: string, b: string): boolean {
  let x: Bytes, y: Bytes;
  try { x = fromBase64Url(a); y = fromBase64Url(b); } catch { return false; }
  if (x.length !== y.length) return false;
  let diff = 0;
  for (let i = 0; i < x.length; i++) diff |= x[i]! ^ y[i]!;
  return diff === 0;
}

export async function resumeProof(secret: string, th: Bytes): Promise<string> {
  return toBase64Url(await hmac(fromBase64Url(secret), labelled(LABELS.resume, th)));
}

// ---- media headers -------------------------------------------------------------------------------

export function decodeVideoHeader(p: Bytes): VideoHeader | null {
  if (p.length < VIDEO_HEADER_BYTES) return null;
  const v = new DataView(p.buffer, p.byteOffset, p.byteLength);
  const codec = p[0]!;
  if (codec !== VideoCodec.jpeg && codec !== VideoCodec.h264) return null;
  return {
    codec: codec as VideoHeader["codec"],
    flags: p[1]!,
    display: v.getUint16(2),
    seq: v.getUint32(4),
    tsUs: v.getBigUint64(8),
    width: v.getUint16(16),
    height: v.getUint16(18),
  };
}

export function encodeVideoHeader(h: VideoHeader): Bytes {
  const out = new Uint8Array(VIDEO_HEADER_BYTES);
  const v = new DataView(out.buffer);
  out[0] = h.codec;
  out[1] = h.flags;
  v.setUint16(2, h.display);
  v.setUint32(4, h.seq);
  v.setBigUint64(8, h.tsUs);
  v.setUint16(16, h.width);
  v.setUint16(18, h.height);
  return out;
}

export const isKeyFrame = (h: VideoHeader) => (h.flags & VIDEO_FLAG_KEY) !== 0;
export const isDecoderReset = (h: VideoHeader) => (h.flags & VIDEO_FLAG_RESET) !== 0;

export function decodeAudioHeader(p: Bytes): AudioHeader | null {
  if (p.length < AUDIO_HEADER_BYTES || p[0] !== 1) return null;
  const v = new DataView(p.buffer, p.byteOffset, p.byteLength);
  return { codec: 1, channels: p[1]!, seq: v.getUint32(4), tsUs: v.getBigUint64(8) };
}

export function encodeAudioHeader(h: AudioHeader): Bytes {
  const out = new Uint8Array(AUDIO_HEADER_BYTES);
  const v = new DataView(out.buffer);
  out[0] = h.codec;
  out[1] = h.channels;
  v.setUint32(4, h.seq);
  v.setBigUint64(8, h.tsUs);
  return out;
}

// ---- message rules (a mirror of the service's, so the viewer never sends what it refuses) ------

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const B64U = /^[A-Za-z0-9_-]+$/;
const b64u = (v: unknown) => typeof v === "string" && v.length > 0 && B64U.test(v);
const str = (v: unknown, max = 4096) => typeof v === "string" && v.length > 0 && v.length <= max;
const bool = (v: unknown) => typeof v === "boolean";
const num = (v: unknown) => typeof v === "number" && Number.isFinite(v);
const int = (v: unknown) => Number.isInteger(v) && (v as number) >= 0;
const frac = (v: unknown) => num(v) && (v as number) >= 0 && (v as number) <= 1;

function onlyKeys(o: Obj, required: readonly string[], optional: readonly string[] = []): boolean {
  const keys = Object.keys(o);
  return required.every((k) => k in o) && keys.every((k) => k === "t" || required.includes(k) || optional.includes(k));
}

const TEXT_CONTROL = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/;

function validInput(e: unknown): boolean {
  if (!isObj(e)) return false;
  const ok = (req: readonly string[], opt: readonly string[] = []) =>
    Object.keys(e).every((k) => k === "k" || req.includes(k) || opt.includes(k)) && req.every((k) => k in e);
  switch (e.k) {
    case "pointer": {
      if (!ok(["x", "y"], ["button", "down"]) || !frac(e.x) || !frac(e.y)) return false;
      if (("button" in e) !== ("down" in e)) return false;
      return !("button" in e) || (["left", "right", "middle"].includes(e.button as string) && bool(e.down));
    }
    case "wheel":
      return ok(["dy"], ["dx"]) && num(e.dy) && Math.abs(e.dy as number) <= 12_000
        && (!("dx" in e) || (num(e.dx) && Math.abs(e.dx as number) <= 12_000));
    case "key":
      return ok(["code", "down"]) && typeof e.code === "string" && /^[A-Za-z0-9]{1,32}$/.test(e.code) && bool(e.down);
    case "text": {
      if (!ok(["text"]) || typeof e.text !== "string") return false;
      const chars = [...e.text].length;
      return chars >= 1 && chars <= 256 && !TEXT_CONTROL.test(e.text);
    }
    case "release-all":
      return ok([]);
    default:
      return false;
  }
}

/** True when the service would accept `msg` from a viewer. */
export function isValidViewerMessage(msg: unknown): msg is ViewerMsg {
  if (!isObj(msg)) return false;
  const o = msg;
  switch (o.t) {
    case "hello":
      return onlyKeys(o, ["v", "path", "clientEph"], ["reclaim"]) && o.v === 1 && (o.path === "direct" || o.path === "relay" || o.path === "tunnel") && b64u(o.clientEph)
        && (!("reclaim" in o) || (o.reclaim === true && o.path === "relay"));
    case "auth":
      return onlyKeys(o, ["credId", "authenticatorData", "clientDataJSON", "signature"])
        && b64u(o.credId) && b64u(o.authenticatorData) && b64u(o.clientDataJSON) && b64u(o.signature);
    case "auth-tailscale":
      return onlyKeys(o, []);
    case "enroll-begin":
      return onlyKeys(o, ["codeProof"], ["rpId", "origin"]) && b64u(o.codeProof)
        && (!("rpId" in o) || str(o.rpId, 253)) && (!("origin" in o) || str(o.origin, 300));
    case "enroll-finish":
      return onlyKeys(o, ["credId", "authenticatorData", "clientDataJSON", "alg", "publicKey"], ["name"])
        && b64u(o.credId) && b64u(o.authenticatorData) && b64u(o.clientDataJSON) && b64u(o.publicKey)
        && (o.alg === -7 || o.alg === -8) && (!("name" in o) || str(o.name, 64));
    case "resume":
      return onlyKeys(o, ["ticketId", "proof"]) && b64u(o.ticketId) && b64u(o.proof);
    case "input":
      return onlyKeys(o, ["e"]) && validInput(o.e);
    case "confirm": case "enroll-code-confirm":
      return onlyKeys(o, ["n", "credId", "authenticatorData", "clientDataJSON", "signature"]) && int(o.n) && (o.n as number) >= 1
        && b64u(o.credId) && b64u(o.authenticatorData) && b64u(o.clientDataJSON) && b64u(o.signature);
    case "enroll-code-request":
      return onlyKeys(o, [], ["path"]) && (o.path === undefined || o.path === "direct" || o.path === "relay");
    case "sas": case "lock": case "clipboard-pull": case "keyframe": case "confirm-begin": case "reclaim":
      return onlyKeys(o, []);
    case "control":
      return onlyKeys(o, ["enabled"]) && bool(o.enabled);
    case "quality": {
      if (!onlyKeys(o, [], ["tier", "percent", "fps"]) || ("tier" in o) === ("percent" in o)) return false;
      if ("fps" in o && !(int(o.fps) && (o.fps as number) >= 5 && (o.fps as number) <= 120)) return false;
      return "tier" in o
        ? ["best", "balanced", "low"].includes(o.tier as string)
        : int(o.percent) && (o.percent as number) >= 10 && (o.percent as number) <= 2000;
    }
    case "display":
      return onlyKeys(o, ["id"]) && str(o.id, 256);
    case "audio": case "privacy": case "cursor":
      return onlyKeys(o, ["on"]) && bool(o.on);
    case "clipboard":
      return onlyKeys(o, ["text"]) && typeof o.text === "string" && encoder.encode(o.text).length <= FRAME_LIMITS.clipboardBytes;
    case "ack":
      return onlyKeys(o, ["seq"]) && int(o.seq);
    case "ping":
      return onlyKeys(o, ["n"]) && int(o.n);
    default:
      return false;
  }
}

const SERVICE_TAGS = new Set([
  "challenge", "bye", "enroll-options", "enrolled", "session", "displays", "surface", "blocked", "control",
  "quality", "audio", "privacy", "clipboard", "stats", "resume-ticket", "enroll-code", "pong",
  "confirm-challenge", "confirmed", "cursor", "enroll-code-challenge",
]);

/** A shape check on what the service sent: tag known, and the fields the viewer reads typed. */
export function isServiceMessage(msg: unknown): msg is ServiceMsg | ConfirmChallengeMsg | ConfirmedMsg {
  if (!isObj(msg) || !SERVICE_TAGS.has(msg.t as string)) return false;
  const o = msg;
  switch (o.t) {
    case "challenge":
      return o.v === 1 && b64u(o.serviceEph) && b64u(o.serviceStatic) && b64u(o.staticSig) && b64u(o.nonce)
        && (o.rpId === null || typeof o.rpId === "string") && (o.origin === null || typeof o.origin === "string") && bool(o.active)
        && (o.tailscaleDevice === undefined || bool(o.tailscaleDevice));
    case "bye": return typeof o.reason === "string";
    case "enroll-options":
      return b64u(o.serviceProof) && typeof o.rpId === "string" && b64u(o.userId) && typeof o.userName === "string"
        && Array.isArray(o.algs) && num(o.timeoutMs);
    case "enrolled": return b64u(o.credId);
    case "session":
      return (o.path === "direct" || o.path === "relay" || o.path === "tunnel") && bool(o.capped) && bool(o.control)
        && Array.isArray(o.displays) && int(o.display) && isObj(o.caps) && isObj(o.quality) && num(o.expiresAt);
    case "displays": return Array.isArray(o.displays) && int(o.display);
    case "surface": return typeof o.kind === "string";
    case "blocked": return typeof o.reason === "string";
    case "control": return bool(o.enabled);
    case "quality": return num(o.fps);
    case "audio": case "privacy": case "cursor": return bool(o.on);
    case "clipboard": return typeof o.text === "string";
    case "stats": return num(o.fps) && num(o.kbps);
    case "resume-ticket": return b64u(o.ticketId) && b64u(o.secret) && num(o.expiresInMs);
    case "enroll-code": return typeof o.code === "string";
    case "pong": return int(o.n);
    case "enroll-code-challenge": return int(o.n) && b64u(o.nonce) && num(o.windowMs);
    case "confirm-challenge":
      return int(o.n) && b64u(o.nonce) && typeof o.surface === "string" && num(o.windowMs)
        && (o.process === undefined || o.process === null || typeof o.process === "string");
    case "confirmed": return int(o.n) && typeof o.surface === "string" && num(o.untilMs);
    default: return false;
  }
}
