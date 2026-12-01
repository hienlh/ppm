/**
 * Passkey calls for the console host: sign the handshake transcript (`get`) and register a
 * device (`create`). User verification is always required — a fingerprint or face, never just
 * presence — and the authenticator's own UV flag is checked here too, so a response that skipped
 * it is never sent (the service rejects it anyway; failing early gives a clear message).
 *
 * Bytes cross the JSON handshake as base64url.
 */
import type { Bytes } from "./sealed-channel-format";

export class PasskeyError extends Error {
  constructor(message: string, readonly reason: "cancelled" | "unsupported" | "no-uv" | "failed") {
    super(message);
    this.name = "PasskeyError";
  }
}

export function toBase64Url(bytes: Bytes): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function fromBase64Url(text: string): Bytes {
  const b64 = text.replace(/-/g, "+").replace(/_/g, "/");
  const bin = atob(b64 + "=".repeat((4 - (b64.length % 4)) % 4));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** Bit 2 of the authenticator data's flags byte (offset 32, after the RP ID hash). */
export function authenticatorDataHasUv(authenticatorData: Bytes): boolean {
  return authenticatorData.length > 32 && (authenticatorData[32]! & 0x04) !== 0;
}

export function passkeysAvailable(): boolean {
  return typeof window !== "undefined" && window.isSecureContext === true && typeof PublicKeyCredential !== "undefined";
}

export interface PasskeyAssertion {
  credId: string;
  authenticatorData: string;
  clientDataJSON: string;
  signature: string;
  /** The `user.id` the passkey was created with. It holds the service key this device enrolled
   *  with, so a page with no pin of its own can still check the machine. Never sent. */
  userHandle?: string;
}

function rethrow(e: unknown): never {
  if (e instanceof PasskeyError) throw e;
  const name = (e as { name?: string })?.name;
  if (name === "NotAllowedError" || name === "AbortError") throw new PasskeyError("The fingerprint scan was cancelled.", "cancelled");
  throw new PasskeyError((e as Error)?.message || "The passkey could not be used.", "failed");
}

/** Signs `challenge` with a passkey registered for `rpId`. `allowCredentials` limits it to the
 *  credentials this device enrolled for the path in use, so a direct-path passkey is not offered
 *  on the relay (the service would refuse it anyway). */
export async function signChallenge(opts: {
  challenge: Bytes;
  rpId: string;
  allowCredentials?: readonly string[];
  signal?: AbortSignal;
}): Promise<PasskeyAssertion> {
  if (!passkeysAvailable()) throw new PasskeyError("This page cannot use passkeys (it needs HTTPS).", "unsupported");
  let cred: PublicKeyCredential | null;
  try {
    cred = await navigator.credentials.get({
      publicKey: {
        challenge: opts.challenge,
        rpId: opts.rpId,
        userVerification: "required",
        timeout: 60_000,
        allowCredentials: opts.allowCredentials?.map((id) => ({ type: "public-key" as const, id: fromBase64Url(id) })),
      },
      signal: opts.signal,
    }) as PublicKeyCredential | null;
  } catch (e) {
    rethrow(e);
  }
  if (!cred) throw new PasskeyError("No passkey was chosen.", "cancelled");
  const res = cred.response as AuthenticatorAssertionResponse;
  const authenticatorData = new Uint8Array(res.authenticatorData);
  if (!authenticatorDataHasUv(authenticatorData)) {
    throw new PasskeyError("The passkey did not verify your fingerprint or face.", "no-uv");
  }
  return {
    credId: toBase64Url(new Uint8Array(cred.rawId)),
    authenticatorData: toBase64Url(authenticatorData),
    clientDataJSON: toBase64Url(new Uint8Array(res.clientDataJSON)),
    signature: toBase64Url(new Uint8Array(res.signature)),
    ...(res.userHandle ? { userHandle: toBase64Url(new Uint8Array(res.userHandle)) } : {}),
  };
}

/** What `credentials.create` needs, from the service's `enroll-options`. The challenge is the
 *  enrolment challenge the viewer derived from the transcript; it is never sent. */
export interface EnrollOptions {
  challenge: Bytes;
  rpId: string;
  rpName: string;
  userId: string;
  userName: string;
  userDisplayName: string;
  algs: number[];
  timeoutMs: number;
}

/** The fields of `enroll-finish`, base64url. */
export interface PasskeyRegistration {
  credId: string;
  authenticatorData: string;
  clientDataJSON: string;
  alg: -7 | -8;
  /** SPKI. */
  publicKey: string;
}

export async function createPasskey(opts: EnrollOptions & { signal?: AbortSignal }): Promise<PasskeyRegistration> {
  if (!passkeysAvailable()) throw new PasskeyError("This page cannot use passkeys (it needs HTTPS).", "unsupported");
  let cred: PublicKeyCredential | null;
  try {
    cred = await navigator.credentials.create({
      publicKey: {
        rp: { id: opts.rpId, name: opts.rpName },
        user: { id: fromBase64Url(opts.userId), name: opts.userName, displayName: opts.userDisplayName },
        challenge: opts.challenge,
        pubKeyCredParams: opts.algs.map((alg) => ({ type: "public-key" as const, alg })),
        authenticatorSelection: { userVerification: "required", residentKey: "required", requireResidentKey: true },
        attestation: "none",
        timeout: opts.timeoutMs,
      },
      signal: opts.signal,
    }) as PublicKeyCredential | null;
  } catch (e) {
    rethrow(e);
  }
  if (!cred) throw new PasskeyError("No passkey was created.", "cancelled");
  const res = cred.response as AuthenticatorAttestationResponse;
  const authenticatorData = new Uint8Array(res.getAuthenticatorData());
  if (!authenticatorDataHasUv(authenticatorData)) {
    throw new PasskeyError("The passkey did not verify your fingerprint or face.", "no-uv");
  }
  const alg = res.getPublicKeyAlgorithm();
  const publicKey = res.getPublicKey();
  if ((alg !== -7 && alg !== -8) || !publicKey) {
    throw new PasskeyError("This authenticator offers no key type the machine accepts.", "failed");
  }
  return {
    credId: toBase64Url(new Uint8Array(cred.rawId)),
    authenticatorData: toBase64Url(authenticatorData),
    clientDataJSON: toBase64Url(new Uint8Array(res.clientDataJSON)),
    alg,
    publicKey: toBase64Url(new Uint8Array(publicKey)),
  };
}
