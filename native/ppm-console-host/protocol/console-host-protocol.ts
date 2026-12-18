/**
 * PPM Console Host protocol, version 1: types only, no runtime code.
 *
 * The normative text is `PROTOCOL.md` next to this file; the byte-exact cases are in `vectors/*.json`.
 * Owned by the Rust core: change the three together, never this file alone.
 */

export const CONSOLE_HOST_PROTOCOL_VERSION = 1 as const;

/** First byte of every WebSocket message (and of every relay pipe record's payload). */
export const FrameKind = {
  plain: 0x01,
  control: 0x10,
  video: 0x11,
  audio: 0x12,
} as const;
export type FrameKind = (typeof FrameKind)[keyof typeof FrameKind];

export const FRAME_LIMITS = {
  plainJsonBytes: 4096,
  preAuthFrameBytes: 16 * 1024,
  viewerFrameBytes: 1024 * 1024 + 4096,
  serviceFrameBytes: 4 * 1024 * 1024,
  commandBytes: 64 * 1024,
  clipboardBytes: 1024 * 1024,
  relayRecordBytes: 4 * 1024 * 1024,
} as const;

/** ASCII labels of the key schedule (each is followed by a 0x00 byte where PROTOCOL.md says so). */
export const LABELS = {
  transcript: "ppm-console-host/1 transcript",
  staticSig: "ppm-console-host/1 static-sig",
  auth: "ppm-console-host/1 auth",
  enroll: "ppm-console-host/1 enroll",
  c2s: "ppm-console-host/1 c2s",
  s2c: "ppm-console-host/1 s2c",
  enrollCode: "ppm-console-host/1 enroll-code",
  enrollClient: "ppm-console-host/1 enroll-client",
  enrollService: "ppm-console-host/1 enroll-service",
  resume: "ppm-console-host/1 resume",
  confirm: "ppm-console-host/1 confirm",
  enrollCodeConfirm: "ppm-console-host/1 enroll-code-confirm",
  userHandle: "ppm-console-host/1 user-handle",
} as const;

/** The byte a relay confirmation challenge carries for each surface (PROTOCOL.md section 3.1). */
export const CONFIRM_SURFACE_BYTE = { desktop: 0, login: 1, lock: 2, uac: 3, cad: 4, elevated: 5, secure: 6, unknown: 7 } as const;
/** Surfaces where the relay must confirm each action. */
export const SENSITIVE_SURFACES = ["login", "lock", "uac", "secure", "elevated"] as const;

export const PATH_BYTE = { direct: 0x01, relay: 0x02, tunnel: 0x03 } as const;

/** base64url without padding. */
export type B64u = string;
/** The door the page was served on: `tunnel` is the service's own page on the owner's Cloudflare hostname (user rights unless an admin gave it full rights). */
export type Path = "direct" | "relay" | "tunnel";

// ---- Viewer → service ----------------------------------------------------------------------

export type InputEvent =
  | { k: "pointer"; x: number; y: number; button?: "left" | "right" | "middle"; down?: boolean }
  | { k: "wheel"; dy: number; dx?: number }
  | { k: "key"; code: string; down: boolean }
  | { k: "text"; text: string }
  | { k: "release-all" };

/** Sent in a plain frame; the only viewer message ever in the clear. `reclaim` (relay only, after a
 *  `bye{no-console-user}` offered it): the first sealed message after the sign-in will be `reclaim`. */
export interface HelloMsg { t: "hello"; v: 1; path: Path; clientEph: B64u; reclaim?: true }

export type ViewerPreSessionMsg =
  | { t: "auth"; credId: B64u; authenticatorData: B64u; clientDataJSON: B64u; signature: B64u }
  /** Direct only, and only when `challenge.tailscaleDevice` is true: sign in as the owner's own Tailscale device,
   *  no passkey (PROTOCOL.md section 2.5). Anywhere else: `bye{protocol}`, counted as a failed sign-in. */
  | { t: "auth-tailscale" }
  | { t: "enroll-begin"; codeProof: B64u; rpId?: string; origin?: string }
  | { t: "enroll-finish"; credId: B64u; authenticatorData: B64u; clientDataJSON: B64u; alg: -7 | -8; publicKey: B64u; name?: string }
  | { t: "resume"; ticketId: B64u; proof: B64u };

export type QualityTier = "best" | "balanced" | "low";

export type ViewerSessionMsg =
  | { t: "input"; e: InputEvent }
  | { t: "sas" }
  /** Lock the console, as Win+L (which Windows ignores when simulated). Control on, full rights, from the normal desktop; once per 5 s. */
  | { t: "lock" }
  | { t: "control"; enabled: boolean }
  | { t: "quality"; tier: QualityTier; percent?: never; fps?: number }
  | { t: "quality"; percent: number; tier?: never; fps?: number }
  | { t: "display"; id: string }
  | { t: "audio"; on: boolean }
  | { t: "clipboard"; text: string }
  | { t: "clipboard-pull" }
  | { t: "privacy"; on: boolean }
  /** Draw the host's mouse pointer into the pictures. On at the start of every session; only an explicit `on: false` hides it. */
  | { t: "cursor"; on: boolean }
  | { t: "ack"; seq: number }
  | { t: "keyframe" }
  | { t: "ping"; n: number }
  | { t: "enroll-code-request"; path?: Path }
  | { t: "enroll-code-confirm"; n: number; credId: B64u; authenticatorData: B64u; clientDataJSON: B64u; signature: B64u }
  | { t: "confirm-begin" }
  | { t: "confirm"; n: number; credId: B64u; authenticatorData: B64u; clientDataJSON: B64u; signature: B64u }
  /** Relay only, the first sealed message after a `hello{reclaim:true}` sign-in (scan or enrolment,
   *  never a resume): bring this user's session back to the console. */
  | { t: "reclaim" };

export type ViewerMsg = HelloMsg | ViewerPreSessionMsg | ViewerSessionMsg;

// ---- Service → viewer ----------------------------------------------------------------------

export type ByeReason =
  | "closed" | "replaced" | "expired" | "off" | "service-stopping" | "protocol" | "auth-failed"
  | "locked-out" | "busy" | "version" | "timeout" | "relay-disabled" | "wrong-user"
  /** The relay: nobody is signed in at the console (sign-in screen, disconnected console, or Remote Desktop holding the user's session). */
  | "auth-unknown-credential" | "auth-wrong-path" | "auth-origin" | "auth-rp-id" | "auth-counter"
  | "auth-signature" | "auth-user-verification" | "auth-challenge" | "auth-backup-flags" | "auth-invalid-response" | "auth-invalid-code"
  | "no-console-user"
  /** The relay could not bring the user's session back to the console (Windows refused, it did not
   *  show within 10 s, or it was asked more than once a minute / five times an hour). */
  | "reclaim-failed";

/** With `bye{no-console-user}` on the relay: what the client's own Windows user could bring back to
 *  the console. `disconnected`: its one session has no screen (an RDP connection took it and closed);
 *  `remote`: an RDP connection shows it now; `none`: signed out, or not exactly one session. */
export type ReclaimOffer = "disconnected" | "remote" | "none";

export type SurfaceKind = "desktop" | "login" | "lock" | "uac" | "cad" | "elevated" | "secure" | "unknown";
/** `needs-direct`: a capped session (the relay, or the tunnel door with the signed-in user's rights) on a sensitive surface or an admin window (act on it over the direct path). `needs-confirm`: only when `caps.confirm` is true. */
export type BlockedReason = "needs-confirm" | "needs-direct" | "view-only" | "rate-limited" | "not-desktop" | "unsupported";

export interface ConsoleDisplay {
  /** Windows device name (`\\.\DISPLAY1`), the same id PPM's own viewer uses. */
  id: string;
  label: string;
  primary: boolean;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ConsoleCaps {
  codecs: Array<"h264" | "jpeg">;
  audio: boolean;
  clipboard: boolean;
  /** `privacy{on}` is offered. A capped session (`session.capped`) is answered `blocked{needs-direct}` all the same; it is off at the start of every session. */
  privacy: boolean;
  sas: boolean;
  /** The pictures can carry the host's mouse pointer, switched by `cursor{on}`. `false` means a `cursor` message is answered `blocked{unsupported}`. */
  cursor: boolean;
  enrollCode: boolean;
  /** Whether this service offers per-action passkey confirmations. `false` on every current service: a capped session (the relay, the tunnel door by default) never acts on sensitive surfaces (`blocked{needs-direct}`). */
  confirm: boolean;
  /** `lock` is offered. A capped session (`session.capped`) is answered `blocked{needs-direct}` all the same. */
  lock: boolean;
}

/** How a session was opened: a passkey (every door), or the owner's own Tailscale device with no passkey (direct only, PROTOCOL.md section 2.5). */
export type SessionAuth = "passkey" | "tailscale-device";

/** The admin-unlock mode: `passkey` (default) or `tailscale-device` (PROTOCOL.md section 2.5). */
export type AdminUnlockMode = "passkey" | "tailscale-device";

/** `ceiling`: what an administrator allowed (`config.json`, elevated installer only). `preference`: what the user chose
 *  (control pipe). `effective`: `tailscale-device` only when both say so. */
export interface AdminUnlockState { ceiling: AdminUnlockMode; preference: AdminUnlockMode; effective: AdminUnlockMode }

export interface QualityState { tier?: QualityTier; percent?: number; fps: number }

/** Sent in a plain frame. `rpId`/`origin` are null on the relay. */
export interface ChallengeMsg {
  t: "challenge";
  v: 1;
  serviceEph: B64u;
  serviceStatic: B64u;
  staticSig: B64u;
  nonce: B64u;
  rpId: string | null;
  origin: string | null;
  active: boolean;
  coreVersion: string;
  /** Direct only, present only when true: this connection may answer with `auth-tailscale` (the owner's own untagged
   *  Tailscale device, and both the administrator's ceiling and the preference are `tailscale-device`). */
  tailscaleDevice?: true;
}

export interface ByeMsg { t: "bye"; reason: ByeReason; reclaim?: ReclaimOffer }

export interface SessionMsg {
  t: "session";
  sessionId: B64u;
  path: Path;
  /** The first 8 characters of the id of the passkey that opened this session, as the service's log and its admin passkey list show it. Not a secret; for telling the user which passkey this device uses. `null` for a session opened by `auth-tailscale`. */
  passkeyId: string | null;
  /** How the session was opened. Absent from services older than ppm/382, meaning `passkey`. */
  auth?: SessionAuth;
  /** The Tailscale device name of a `tailscale-device` session; `null` otherwise. Absent from older services. */
  device?: string | null;
  /** True when this session acts with the signed-in user's rights only: the relay (since ppm/382), and the tunnel door unless an administrator gave it full rights. False on the direct path, which reaches every surface (PROTOCOL.md section 3). Older services sent false on the relay. */
  capped: boolean;
  control: boolean;
  displays: ConsoleDisplay[];
  /** Index into `displays`. */
  display: number;
  caps: ConsoleCaps;
  quality: QualityState;
  /** Unix ms of the eight-hour cap. */
  expiresAt: number;
  coreVersion: string;
  uiVersion: string | null;
}

export type ServiceMsg =
  | ChallengeMsg
  | ByeMsg
  | { t: "enroll-options"; serviceProof: B64u; rpId: string; rpName: string; userId: B64u; userName: string; userDisplayName: string; algs: number[]; timeoutMs: number }
  | { t: "enrolled"; credId: B64u }
  | SessionMsg
  | { t: "displays"; displays: ConsoleDisplay[]; display: number }
  | { t: "surface"; kind: SurfaceKind; desktop: string | null }
  | { t: "blocked"; reason: BlockedReason; surface: SurfaceKind }
  | { t: "control"; enabled: boolean }
  | ({ t: "quality" } & QualityState)
  | { t: "audio"; on: boolean }
  | { t: "privacy"; on: boolean }
  | { t: "cursor"; on: boolean }
  | { t: "clipboard"; text: string }
  | { t: "stats"; fps: number; kbps: number; encoder: string; width: number; height: number; queueMs: number; dropped: number }
  | { t: "resume-ticket"; ticketId: B64u; secret: B64u; expiresInMs: number }
  | { t: "enroll-code"; code: string; path: Path; expiresAt: number }
  | { t: "pong"; n: number }
  | { t: "enroll-code-challenge"; n: number; nonce: B64u; windowMs: number }
  | { t: "confirm-challenge"; n: number; nonce: B64u; surface: SurfaceKind; windowMs: number; process: string | null }
  | { t: "confirmed"; n: number; surface: SurfaceKind; untilMs: number };

// ---- Binary media headers (big-endian) -----------------------------------------------------

export const VIDEO_HEADER_BYTES = 24;
export const AUDIO_HEADER_BYTES = 16;
export const VideoCodec = { jpeg: 1, h264: 2 } as const;
export const VIDEO_FLAG_KEY = 0x01;
export const VIDEO_FLAG_RESET = 0x02;
export const AUDIO_CODEC_OPUS = 1;

/** Offsets: codec 0, flags 1, display 2 (u16), seq 4 (u32), tsUs 8 (u64), width 16 (u16), height 18 (u16), reserved 20 (u32 = 0). */
export interface VideoHeader {
  codec: (typeof VideoCodec)[keyof typeof VideoCodec];
  flags: number;
  display: number;
  seq: number;
  tsUs: bigint;
  width: number;
  height: number;
}

/** Offsets: codec 0, channels 1, reserved 2 (u16 = 0), seq 4 (u32), tsUs 8 (u64). */
export interface AudioHeader { codec: typeof AUDIO_CODEC_OPUS; channels: number; seq: number; tsUs: bigint }

// ---- Control pipe (PPM ↔ service) ----------------------------------------------------------

/** Under `ProtectedPrefix\Administrators` so only SYSTEM or an administrator can create the name. */
export const CONTROL_PIPE = "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\ppm-console-host-control";
export const RELAY_PIPE = "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\ppm-console-host-relay";

export type ControlRequest =
  | { cmd: "hello" }
  | { cmd: "status" }
  | { cmd: "off" }
  /** Set the preference; the service clamps it to the administrator's ceiling and never changes the ceiling. */
  | { cmd: "admin-unlock"; mode: AdminUnlockMode };

export type ControlResponse =
  | { ok: false; error: string }
  | { ok: true; coreVersion: string; uiVersion: string | null; protocolVersion: number; minProtocol: number; relay: boolean }
  | {
      ok: true;
      mode: "test" | "real";
      expiresAt: number | null;
      runEndsAt: number | null;
      direct: { listening: boolean; url: string | null };
      /** `rights: "user"` from services with ppm/382 (the relay is capped); absent from older ones, whose relay had full rights. */
      relay: { enabled: boolean; pipe: string; rights?: "user" };
      /** `auth` is absent from services older than ppm/382. */
      session: { path: Path; since: number; auth?: SessionAuth } | null;
      /** The tunnel door when an administrator set one up: `user` rights unless given `full`. */
      tunnel: { hostname: string; rights: "user" | "full" } | null;
      lockout: { direct: boolean; relay: boolean; tunnel: boolean };
      passkeys?: { direct: number; relay: number; tunnel: number };
      /** Absent from services older than ppm/382: treat as passkey only. */
      adminUnlock?: AdminUnlockState;
    }
  /** Answer to `admin-unlock`. `endedSession`: a session opened without a passkey ended because `effective` became `passkey`. */
  | { ok: true; adminUnlock: AdminUnlockState; endedSession: boolean }
  | { ok: true };
