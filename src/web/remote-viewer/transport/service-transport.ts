/**
 * One connection to the console host service, for both paths: the direct path (`wss://` to the
 * service on `:8444`) and the relay through PPM (`/ws/console-host-relay`). The code is the same;
 * only the URL and the `path` named in `hello` differ, and the service refuses a `path` that does
 * not match the door it arrived at.
 *
 * Sequence (`PROTOCOL.md` §2): plain `hello` → plain `challenge` → check the service's long-term
 * key against the one pinned at enrolment and its signature over the transcript → derive the
 * session keys → then one of, all sealed: `resume` (a ticket under 60 s old), `auth` (a passkey
 * scan the user starts with a real tap), or enrolment with a one-time code. After `session`,
 * control, video and audio frames flow until either side closes.
 *
 * Nothing here touches React or the DOM beyond `WebSocket`, so it runs under `bun:test` against a
 * mock service.
 */
import {
  FRAME_LIMITS, FrameKind,
  type Bytes, type AudioHeader, type ChallengeMsg, type Path, type ReclaimOffer, type ServiceMsg, type SessionMsg, type VideoHeader,
  type ViewerPreSessionMsg, type ViewerSessionMsg,
} from "./sealed-channel-format";
import {
  SealedChannel, deriveDirectionKeys, ecdhShared, generateEphemeralKeyPair, sessionKeysFor,
} from "./sealed-channel";
import {
  authChallenge, decodeAudioHeader, decodePlainFrame, decodeVideoHeader, encodeHelloFrame, enrollChallenge,
  enrollProofs, isValidViewerMessage, normalizeEnrollCode, parseServiceJson, proofsEqual, resumeProof,
  transcriptHash, userHandleFor, verifyStaticSignature, confirmChallenge, enrollCodeChallenge,
  type ConfirmChallengeMsg, type ConfirmedMsg, type ConfirmViewerMsg, type EnrollCodeChallengeMsg,
} from "./service-protocol";
import type { ServicePinStore } from "./service-key-pins";
import { createPasskey, fromBase64Url, signChallenge, type EnrollOptions, type PasskeyAssertion, type PasskeyRegistration } from "./webauthn";

export type TransportState =
  /** Socket opening, `hello` sent, waiting for `challenge`. */
  | "connecting"
  /** Keys agreed and the service proved its pinned key: a fingerprint scan opens the session. */
  | "ready-to-scan"
  /** No pin in this page's storage for this machine and path: enrol with a code, or scan with a
   *  passkey enrolled elsewhere (the passkey's user handle then vouches for the machine's key). */
  | "needs-enroll"
  /** The service's key is not the one pinned: a reinstall, or someone in the middle. */
  | "key-changed"
  | "authenticating"
  | "session"
  | "closed";

/** The subset of `WebSocket` used here, so tests can hand in a mock. */
export interface SocketLike {
  binaryType: string;
  readyState: number;
  send(data: Bytes): void;
  close(): void;
  onopen: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
  onclose: ((ev: unknown) => void) | null;
  onerror: ((ev: unknown) => void) | null;
}

export interface ServiceTransportOptions {
  url: string;
  path: Path;
  /** The page's own origin: where its passkeys belong, and the scope its pin is kept under. */
  pageOrigin: string;
  pins: ServicePinStore;
  socketFactory?: (url: string) => SocketLike;
  signer?: (opts: { challenge: Bytes; rpId: string; allowCredentials?: readonly string[] }) => Promise<PasskeyAssertion>;
  creator?: (opts: EnrollOptions) => Promise<PasskeyRegistration>;
  now?: () => number;
}

export interface ServiceTransportEvents {
  onState?: (state: TransportState, detail?: string) => void;
  onSession?: (session: SessionMsg) => void;
  onMessage?: (msg: ServiceMsg) => void;
  onVideo?: (header: VideoHeader, data: Bytes) => void;
  onAudio?: (header: AudioHeader, data: Bytes) => void;
  /** The latest ping round trip, in ms. */
  onRtt?: (ms: number) => void;
  /** The connection ended; `reason` is the service's `bye` reason when it sent one. */
  onClose?: (reason: string) => void;
}

interface ResumeTicket { ticketId: string; secret: string; expiresAt: number }

/** A `bye`'s `reclaim`, when it is one this page knows. */
function knownOffer(v: unknown): ReclaimOffer | null {
  return v === "disconnected" || v === "remote" || v === "none" ? v : null;
}

/** A challenge older than this is not worth a scan: the service drops its nonce at 60 s. */
const CHALLENGE_FRESH_MS = 50_000;
/** How long a scan waits for a fresh challenge before asking for another tap: the browser keeps a
 *  tap's permission for WebAuthn only a few seconds. */
const FRESH_CHALLENGE_WAIT_MS = 4_000;

/**
 * States in which the viewer only waits for the person (to type a code, or to tap scan). The
 * service gives up on an unanswered challenge after 60 s and closes, which is its business and
 * not an error to show: the gate stays as it is, and the next action opens a fresh handshake.
 */
const WAITING_ON_PERSON: ReadonlySet<TransportState> = new Set(["needs-enroll", "ready-to-scan"]);
/** What such an idle drop arrives as: the pipe closed, or the service's own `bye{timeout}`. */
const IDLE_DROP_REASONS: ReadonlySet<string> = new Set(["closed", "timeout"]);
const PING_MS = 5_000;

export class ServiceTransport {
  private socket: SocketLike | null = null;
  /** Bumped by every connect() and close(); a connect() that awaited past either stops there. */
  private connectAttempt = 0;
  private channel: SealedChannel | null = null;
  private th: Bytes | null = null;
  private challenge: ChallengeMsg | null = null;
  private challengeAt = 0;
  private state: TransportState = "closed";
  private ticket: ResumeTicket | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private pingN = 0;
  private readonly pingSentAt = new Map<number, number>();
  private pendingEnroll: { code: string; resolve: () => void; reject: (e: Error) => void; name?: string } | null = null;
  /** Serialises sealed sends, so counters go out in the order frames are written. */
  private sendChain: Promise<void> = Promise.resolve();
  /** Serialises opens, so frames are opened in arrival order even though decrypting is async. */
  private receiveChain: Promise<void> = Promise.resolve();
  private readonly now: () => number;
  /** The passkey that opened this session, and the session itself: a confirmation must come from
   *  the same passkey and is bound to the session id. */
  private sessionCredId: string | null = null;
  /** The passkey this connection signed in or enrolled with (base64url credential id), if any. */
  get sessionCredential(): string | null { return this.sessionCredId; }
  private sessionRpId: string | null = null;
  private sessionId: string | null = null;
  private pendingConfirm: { resolve: (m: ConfirmChallengeMsg) => void; reject: (e: Error) => void } | null = null;
  private pendingConfirmed: { n: number; resolve: (m: ConfirmedMsg) => void; reject: (e: Error) => void } | null = null;
  /** This sign-in is to bring the user's session back to the machine's screen (`reclaim()`): the
   *  hello says so, no resume ticket is used, and `reclaim` follows the scan or the enrolment. */
  private reclaiming = false;
  /** What the last `bye{no-console-user}` said the user could bring back, if anything. */
  private byeReclaim: ReclaimOffer | null = null;
  /** A scan waiting for the challenge of the connection it just opened. */
  private challengeWaiter: { resolve: () => void; reject: (e: Error) => void } | null = null;

  constructor(private readonly opts: ServiceTransportOptions, private readonly events: ServiceTransportEvents = {}) {
    this.now = opts.now ?? Date.now;
  }

  get currentState(): TransportState {
    return this.state;
  }

  /** The scope a pin is kept under: the machine on the direct path, the PPM site on the relay. */
  private get pinScope(): string {
    return this.opts.pageOrigin;
  }

  private setState(state: TransportState, detail?: string): void {
    this.state = state;
    this.events.onState?.(state, detail);
  }

  async connect(): Promise<void> {
    const attempt = ++this.connectAttempt;
    this.teardown();
    this.setState("connecting");
    const eph = await generateEphemeralKeyPair();
    // Closed (or connected again) while the key was being made: opening a socket now would leave
    // one nobody owns, holding a session on the service (a viewer unmounted mid-connect does this).
    if (attempt !== this.connectAttempt) return;
    const socket = (this.opts.socketFactory ?? ((u) => new WebSocket(u) as unknown as SocketLike))(this.opts.url);
    socket.binaryType = "arraybuffer";
    this.socket = socket;
    const reclaim = this.reclaiming;
    socket.onopen = () => socket.send(encodeHelloFrame(this.opts.path, eph.publicRaw, reclaim));
    socket.onmessage = (ev) => {
      if (socket !== this.socket) return;
      const data = ev.data instanceof ArrayBuffer ? new Uint8Array(ev.data) : ev.data instanceof Uint8Array ? new Uint8Array(ev.data) : null;
      if (!data || data.length === 0) return this.fail("protocol");
      this.receiveChain = this.receiveChain.then(() => this.onFrame(data, eph)).catch(() => this.fail("protocol"));
    };
    // Opening a frame is async, so a `bye` that arrived just before the close may still be in the
    // queue: let it land first, or its reason is lost and every refusal reads as "closed".
    const ended = () => { void this.receiveChain.then(() => { if (socket === this.socket) this.finish("closed"); }); };
    socket.onclose = ended;
    socket.onerror = ended;
  }

  private async onFrame(data: Bytes, eph: { privateKey: CryptoKey; publicRaw: Bytes }): Promise<void> {
    if (data[0] === FrameKind.plain) {
      const msg = decodePlainFrame(data);
      if (!msg) return this.fail("protocol");
      if (msg.t === "bye") { this.byeReclaim = knownOffer(msg.reclaim); return this.finish(msg.reason); }
      if (msg.t !== "challenge" || this.channel) return this.fail("protocol");
      return this.onChallenge(msg, eph);
    }
    if (!this.channel) return this.fail("protocol");
    const opened = await this.channel.open(data);
    if (opened.kind === FrameKind.control) {
      const msg = parseServiceJson(opened.payload);
      if (!msg) return this.fail("protocol");
      return this.onControl(msg);
    }
    if (this.state !== "session") return this.fail("protocol");
    if (opened.kind === FrameKind.video) {
      const header = decodeVideoHeader(opened.payload);
      if (header) {
        this.events.onVideo?.(header, opened.payload.subarray(24));
        void this.send({ t: "ack", seq: header.seq });
      }
    } else if (opened.kind === FrameKind.audio) {
      const header = decodeAudioHeader(opened.payload);
      if (header) this.events.onAudio?.(header, opened.payload.subarray(16));
    }
  }

  private async onChallenge(c: ChallengeMsg, eph: { privateKey: CryptoKey; publicRaw: Bytes }): Promise<void> {
    const th = await transcriptHash(this.opts.path, eph.publicRaw, c);
    if (!(await verifyStaticSignature(c.serviceStatic, c.staticSig, th))) return this.fail("protocol");
    const keys = await deriveDirectionKeys(await ecdhShared(eph.privateKey, fromBase64Url(c.serviceEph)), th);
    this.channel = new SealedChannel(await sessionKeysFor(keys, "viewer"));
    this.th = th;
    this.challenge = c;
    this.challengeAt = this.now();

    const pin = this.opts.pins.get(this.opts.path, this.pinScope);
    if (this.pendingEnroll) return this.beginEnroll();
    if (pin && pin.serviceStatic !== c.serviceStatic) return this.setState("key-changed");
    // Bringing a session back needs a fresh scan: a resume ticket never does it.
    if (!this.reclaiming && this.ticket && this.ticket.expiresAt > this.now()) {
      const t = this.ticket;
      this.ticket = null; // single use
      this.setState("authenticating");
      return this.sendPre({ t: "resume", ticketId: t.ticketId, proof: await resumeProof(t.secret, th) });
    }
    this.setState(pin ? "ready-to-scan" : "needs-enroll");
    const waiter = this.challengeWaiter;
    this.challengeWaiter = null;
    waiter?.resolve();
  }

  /** Opens a fresh connection and waits for its challenge, within `FRESH_CHALLENGE_WAIT_MS`. */
  private async freshChallenge(): Promise<void> {
    const arrived = new Promise<void>((resolve, reject) => { this.challengeWaiter = { resolve, reject }; });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const late = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error("The connection was idle too long. Tap again to scan.")), FRESH_CHALLENGE_WAIT_MS);
    });
    try {
      await this.connect();
      await Promise.race([arrived, late]);
    } finally {
      clearTimeout(timer);
      this.challengeWaiter = null;
    }
  }

  /**
   * The fingerprint scan. Call it from a real tap: browsers give WebAuthn a user gesture only then.
   *
   * Without a pin in this page's storage (a frame inside PPM: browsers partition storage by the
   * page around it), the passkey itself vouches for the machine: its user handle is the hash of the
   * key the device enrolled with, and `auth` goes out only when that hash is the key in this
   * `challenge` — whose signature over this connection's transcript was already checked, so only
   * the holder of that key's private half got this far, and the session keys are bound to it.
   */
  async scan(): Promise<void> {
    if (this.state !== "ready-to-scan" && this.state !== "needs-enroll") throw new Error("not ready to scan");
    if (!this.th || !this.challenge || this.now() - this.challengeAt > CHALLENGE_FRESH_MS) {
      // No challenge in hand (the service let an idle one go) or one too old for it: open a fresh
      // connection and scan on its challenge, still within this tap.
      await this.freshChallenge();
      if ((this.state !== "ready-to-scan" && this.state !== "needs-enroll") || !this.th || !this.challenge) {
        throw new Error("The machine is not ready for a scan. Tap again.");
      }
    }
    const pin = this.opts.pins.get(this.opts.path, this.pinScope);
    const challenge = this.challenge;
    const before = this.state;
    // The service names its own RP on the direct and tunnel doors; the relay page is PPM's own.
    const rpId = pin?.rpId ?? (this.opts.path !== "relay" ? challenge.rpId : null) ?? new URL(this.opts.pageOrigin).hostname;
    this.setState("authenticating");
    const signer = this.opts.signer ?? signChallenge;
    let a: PasskeyAssertion;
    try {
      a = await signer({ challenge: await authChallenge(this.th), rpId });
    } catch (e) {
      this.setState(before, (e as Error).message);
      throw e;
    }
    if (!pin) {
      if (a.userHandle !== (await userHandleFor(challenge.serviceStatic))) {
        const why = "This passkey was not enrolled with this machine's key. Enrol this device with a code.";
        this.setState("needs-enroll", why);
        throw new Error(why);
      }
      this.opts.pins.set(this.opts.path, this.pinScope, {
        serviceStatic: challenge.serviceStatic, rpId,
        origin: this.opts.path !== "relay" ? challenge.origin ?? this.opts.pageOrigin : this.opts.pageOrigin,
        enrolledAt: this.now(),
      });
    }
    const { userHandle: _kept, ...auth } = a;
    this.sessionCredId = a.credId;
    this.sessionRpId = rpId;
    await this.sendPre({ t: "auth", ...auth });
    await this.sendReclaim();
  }

  /**
   * Whether the service offers this connection the sign-in with no passkey (`challenge.tailscaleDevice`,
   * PROTOCOL.md section 2.5): the Tailscale address only, from one of the owner's own devices, with both the
   * administrator's ceiling and the owner's preference on. It is the service's to say, never this page's.
   */
  get deviceSignInOffered(): boolean {
    return this.opts.path === "direct" && this.challenge?.tailscaleDevice === true
      && (this.state === "ready-to-scan" || this.state === "needs-enroll");
  }

  /**
   * Signs in as this Tailscale device: no WebAuthn call and no scan. The service's key was proved over this
   * connection's transcript (`onChallenge`) and, when this page holds a pin, matches it; with no pin, the TLS
   * certificate of the service's own address is what vouches for it, which is all this sign-in relies on.
   */
  async signInAsDevice(): Promise<void> {
    if (this.opts.path !== "direct") throw new Error("Only the Tailscale address can sign in as a device.");
    if (this.state !== "ready-to-scan" && this.state !== "needs-enroll") throw new Error("not ready to sign in");
    if (!this.th || !this.challenge || this.now() - this.challengeAt > CHALLENGE_FRESH_MS) {
      await this.freshChallenge();
      if ((this.state !== "ready-to-scan" && this.state !== "needs-enroll") || !this.th || !this.challenge) {
        throw new Error("The machine is not ready. Try again.");
      }
    }
    if (this.challenge.tailscaleDevice !== true) {
      const why = "This machine does not let this device in without a passkey. Scan your fingerprint instead.";
      this.setState(this.state, why);
      throw new Error(why);
    }
    this.setState("authenticating");
    await this.sendPre({ t: "auth-tailscale" });
  }

  /**
   * Brings this user's Windows session back to the machine's screen (relay only), after the person
   * confirmed it. Call from a real tap: it opens a fresh connection whose hello announces the
   * reclaim and, when this page holds a pin, scans within the same tap. Without one, the gate shows
   * enrolment and the reclaim follows that instead.
   */
  async reclaim(): Promise<void> {
    if (this.opts.path !== "relay") throw new Error("Only Remote Desktop through PPM brings a session back.");
    this.reclaiming = true;
    this.ticket = null;
    try {
      await this.freshChallenge();
    } catch (e) {
      this.reclaiming = false;
      throw e;
    }
    if (this.state === "ready-to-scan") await this.scan();
  }

  /** Whether the sign-in under way is to bring the session back. */
  get isReclaiming(): boolean { return this.reclaiming; }

  /** What the last `bye{no-console-user}` offered: `disconnected`, `remote`, `none`, or null. */
  get reclaimOffer(): ReclaimOffer | null { return this.byeReclaim; }

  /** Right behind `auth` or `enroll-finish`, sealed: only this page can ask for the reclaim. */
  private async sendReclaim(): Promise<void> {
    if (this.reclaiming) await this.sendSealed({ t: "reclaim" });
  }

  /**
   * Enrols this device with a one-time code, then opens the session (no second scan). Pins the
   * service's key only after the service proved it knows the same code over this transcript.
   */
  enroll(typedCode: string, deviceName?: string): Promise<void> {
    const code = normalizeEnrollCode(typedCode);
    if (!code) return Promise.reject(new Error("That is not a valid code. It has 12 letters and digits, like 7K3M-9QXR-2ABP."));
    return new Promise((resolve, reject) => {
      this.pendingEnroll = { code, resolve, reject, name: deviceName };
      // A key change needs a fresh connection; otherwise the challenge in hand will do.
      if ((this.state === "needs-enroll" || this.state === "ready-to-scan") && this.channel && !this.channel.isClosed) void this.beginEnroll();
      else void this.connect();
    });
  }

  private async beginEnroll(): Promise<void> {
    const p = this.pendingEnroll!;
    const th = this.th!;
    this.setState("authenticating");
    const proofs = await enrollProofs(p.code, th);
    const relayNames = this.opts.path === "relay" ? { rpId: new URL(this.opts.pageOrigin).hostname, origin: this.opts.pageOrigin } : {};
    await this.sendPre({ t: "enroll-begin", codeProof: proofs.client, ...relayNames });
  }

  private async onEnrollOptions(msg: Extract<ServiceMsg, { t: "enroll-options" }>): Promise<void> {
    const p = this.pendingEnroll;
    if (!p || !this.th || !this.challenge) return this.fail("protocol");
    const proofs = await enrollProofs(p.code, this.th);
    if (!proofsEqual(msg.serviceProof, proofs.service)) {
      this.pendingEnroll = null;
      p.reject(new Error("The machine did not prove it knows this code. Nothing was saved."));
      return this.fail("auth-failed");
    }
    // The passkey's user handle must be the hash of this key, or a page without a pin could not
    // check the machine later. Refused rather than enrolled half-usable.
    if (msg.userId !== (await userHandleFor(this.challenge.serviceStatic))) {
      this.pendingEnroll = null;
      p.reject(new Error("The machine offered a passkey identity that does not match its key. Nothing was saved."));
      return this.fail("protocol");
    }
    const creator = this.opts.creator ?? createPasskey;
    let reg: PasskeyRegistration;
    try {
      reg = await creator({
        challenge: await enrollChallenge(this.th), rpId: msg.rpId, rpName: msg.rpName, userId: msg.userId,
        userName: msg.userName, userDisplayName: msg.userDisplayName, algs: msg.algs, timeoutMs: msg.timeoutMs,
      });
    } catch (e) {
      this.pendingEnroll = null;
      p.reject(e as Error);
      return this.fail("closed");
    }
    this.opts.pins.set(this.opts.path, this.pinScope, {
      serviceStatic: this.challenge.serviceStatic, rpId: msg.rpId,
      origin: this.opts.path !== "relay" ? this.challenge.origin ?? this.opts.pageOrigin : this.opts.pageOrigin,
      enrolledAt: this.now(),
    });
    // The passkey just created opens this session: confirmations must come from it.
    this.sessionCredId = reg.credId;
    this.sessionRpId = msg.rpId;
    await this.sendPre({ t: "enroll-finish", ...reg, ...(p.name ? { name: p.name.slice(0, 64) } : {}) });
    await this.sendReclaim();
  }

  private async onControl(msg: ServiceMsg): Promise<void> {
    switch (msg.t) {
      case "bye":
        this.byeReclaim = knownOffer(msg.reclaim);
        return this.finish(msg.reason);
      case "enroll-options":
        return this.onEnrollOptions(msg);
      case "enrolled":
        return;
      case "session": {
        this.reclaiming = false;
        this.byeReclaim = null;
        this.sessionId = msg.sessionId;
        this.setState("session");
        if (this.pendingEnroll) { this.pendingEnroll.resolve(); this.pendingEnroll = null; }
        this.pingTimer = setInterval(() => {
          const n = ++this.pingN;
          this.pingSentAt.set(n, performance.now());
          void this.send({ t: "ping", n });
        }, PING_MS);
        this.events.onSession?.(msg);
        return;
      }
      case "resume-ticket":
        this.ticket = { ticketId: msg.ticketId, secret: msg.secret, expiresAt: this.now() + Math.min(msg.expiresInMs, 60_000) };
        return;
      case "pong": {
        // Round trip through every hop (and PPM on the relay): the latency the viewer can measure.
        const sent = this.pingSentAt.get(msg.n);
        this.pingSentAt.clear();
        if (sent !== undefined) this.events.onRtt?.(Math.round(performance.now() - sent));
        return;
      }
      default: {
        if (this.state !== "session") return this.fail("protocol");
        const m = msg as ServiceMsg | ConfirmChallengeMsg | ConfirmedMsg;
        if (m.t === "confirm-challenge") {
          const p = this.pendingConfirm;
          this.pendingConfirm = null;
          return p ? p.resolve(m) : undefined;
        }
        if (m.t === "confirmed") {
          const p = this.pendingConfirmed;
          if (p && p.n === m.n) { this.pendingConfirmed = null; p.resolve(m); }
          return;
        }
        this.events.onMessage?.(m);
      }
    }
  }

  /**
   * One fingerprint confirmation for the sensitive surface the service sees now (relay only). The
   * service names the surface; the viewer signs a challenge bound to this connection, this
   * session, that surface and the confirmation's nonce, with the passkey that opened the session.
   * Call from a real tap. Resolves when the service has opened the confirmation window.
   */
  async confirm(): Promise<ConfirmedMsg> {
    return this.finishConfirm(await this.beginConfirm());
  }

  /** Asks the service what it would confirm now: its surface and, on the desktop, the admin
   *  program the refused click aimed at — shown to the user *before* the fingerprint. */
  beginConfirm(): Promise<ConfirmChallengeMsg> {
    if (this.state !== "session" || !this.th || !this.sessionId) return Promise.reject(new Error("No session to confirm in."));
    if (this.pendingConfirm || this.pendingConfirmed) return Promise.reject(new Error("A confirmation is already in progress."));
    return new Promise<ConfirmChallengeMsg>((resolve, reject) => {
      this.pendingConfirm = { resolve, reject };
      void this.sendConfirm({ t: "confirm-begin" });
    });
  }

  /** Signs a challenge from `beginConfirm` with the passkey that opened the session. Call from a
   *  real tap: browsers give WebAuthn a user gesture only then. */
  async finishConfirm(challengeMsg: ConfirmChallengeMsg): Promise<ConfirmedMsg> {
    if (this.state !== "session" || !this.th || !this.sessionId) throw new Error("No session to confirm in.");
    if (this.pendingConfirmed) throw new Error("A confirmation is already in progress.");
    const signer = this.opts.signer ?? signChallenge;
    const rpId = this.sessionRpId ?? this.opts.pins.get(this.opts.path, this.pinScope)?.rpId ?? new URL(this.opts.pageOrigin).hostname;
    const a = await signer({
      challenge: await confirmChallenge(this.th, this.sessionId, challengeMsg.surface, challengeMsg.n, challengeMsg.nonce),
      rpId,
      ...(this.sessionCredId ? { allowCredentials: [this.sessionCredId] } : {}),
    });
    return new Promise<ConfirmedMsg>((resolve, reject) => {
      this.pendingConfirmed = { n: challengeMsg.n, resolve, reject };
      void this.sendConfirm({
        t: "confirm", n: challengeMsg.n, credId: a.credId, authenticatorData: a.authenticatorData,
        clientDataJSON: a.clientDataJSON, signature: a.signature,
      });
    });
  }

  /**
   * The relay's scan before an enrollment code: signs the service's `enroll-code-challenge` with the
   * passkey that opened the session and sends it. The code itself arrives as `enroll-code`. Call
   * from a real tap; a cancelled or failed scan rejects here and nothing is sent, so no code comes.
   * Nothing is sent either when `stillWanted` says the person gave up meanwhile, or when the
   * connection changed during the scan (its challenge belonged to the old one).
   */
  async scanForRelayCode(challengeMsg: EnrollCodeChallengeMsg, stillWanted: () => boolean = () => true): Promise<void> {
    if (this.state !== "session" || !this.th || !this.sessionId) throw new Error("No session to ask in.");
    const th = this.th;
    const signer = this.opts.signer ?? signChallenge;
    const rpId = this.sessionRpId ?? this.opts.pins.get(this.opts.path, this.pinScope)?.rpId ?? new URL(this.opts.pageOrigin).hostname;
    const a = await signer({
      challenge: await enrollCodeChallenge(th, this.sessionId, challengeMsg.n, challengeMsg.nonce),
      rpId,
      ...(this.sessionCredId ? { allowCredentials: [this.sessionCredId] } : {}),
    });
    if (this.th !== th) throw new Error("The connection was renewed during the scan.");
    if (!stillWanted()) return;
    await this.send({
      t: "enroll-code-confirm", n: challengeMsg.n, credId: a.credId, authenticatorData: a.authenticatorData,
      clientDataJSON: a.clientDataJSON, signature: a.signature,
    });
  }

  private sendConfirm(msg: ConfirmViewerMsg): Promise<void> {
    if (this.state !== "session") return Promise.resolve();
    return this.sendSealed(msg as unknown as ViewerSessionMsg);
  }

  private sendPre(msg: ViewerPreSessionMsg): Promise<void> {
    return this.sendSealed(msg);
  }

  /** Sends a session message; anything the service would refuse is dropped here instead. */
  send(msg: ViewerSessionMsg): Promise<void> {
    if (this.state !== "session") return Promise.resolve();
    return this.sendSealed(msg);
  }

  private sendSealed(msg: ViewerPreSessionMsg | ViewerSessionMsg): Promise<void> {
    if (!isValidViewerMessage(msg)) return Promise.resolve();
    const channel = this.channel;
    const socket = this.socket;
    if (!channel || !socket) return Promise.resolve();
    const payload = new TextEncoder().encode(JSON.stringify(msg));
    if (payload.length > FRAME_LIMITS.viewerFrameBytes) return Promise.resolve();
    this.sendChain = this.sendChain
      .then(async () => {
        const frame = await channel.seal(FrameKind.control, payload);
        if (socket === this.socket && socket.readyState === 1) socket.send(frame);
      })
      .catch(() => this.fail("protocol"));
    return this.sendChain;
  }

  /** The service said this viewer is out of date (`bye{version}`). Nothing reconnects by itself
   *  after that: every attempt would count toward the service locking this path. */
  get outdated(): boolean {
    return this.lastByeReason === "version";
  }

  /** Whether a resume ticket is still good, so a dropped connection can come back without a scan. */
  get canResume(): boolean {
    return !!this.ticket && this.ticket.expiresAt > this.now();
  }

  private fail(reason: string): void {
    this.finish(reason);
  }

  private lastByeReason: string | null = null;

  /** `explicit`: the viewer itself is closing (unmount, Try again), which is never an idle drop. */
  private finish(reason: string, explicit = false): void {
    if (this.state === "closed" && !this.socket) return;
    const waiter = this.challengeWaiter;
    this.challengeWaiter = null;
    waiter?.reject(new Error(`The machine closed the connection (${reason}).`));
    // The service let an unanswered challenge go while the person was still reading or typing:
    // drop the connection quietly and keep the gate as it is (see WAITING_ON_PERSON).
    if (!explicit && WAITING_ON_PERSON.has(this.state) && IDLE_DROP_REASONS.has(reason) && !this.pendingEnroll) {
      this.teardown();
      // A confirmed reclaim is for the scan that followed it, not for one much later: the next
      // scan on a fresh connection is an ordinary sign-in.
      if (this.reclaiming) { this.reclaiming = false; this.setState(this.state); }
      return;
    }
    this.lastByeReason = reason;
    // A reclaim is one attempt: whatever ended it, the next connection is an ordinary one.
    this.reclaiming = false;
    if (reason !== "no-console-user") this.byeReclaim = null;
    this.teardown();
    const closed = new Error(`The machine closed the connection (${reason}).`);
    this.pendingConfirm?.reject(closed);
    this.pendingConfirmed?.reject(closed);
    this.pendingConfirm = null;
    this.pendingConfirmed = null;
    if (this.pendingEnroll) {
      this.pendingEnroll.reject(new Error(`The machine closed the connection (${reason}).`));
      this.pendingEnroll = null;
    }
    this.setState("closed", reason);
    this.events.onClose?.(reason);
  }

  private teardown(): void {
    if (this.pingTimer) clearInterval(this.pingTimer);
    this.pingTimer = null;
    const socket = this.socket;
    this.socket = null;
    if (socket) { try { socket.close(); } catch { /* already closing */ } }
    this.channel?.close();
    this.channel = null;
    this.th = null;
    this.challenge = null;
    this.sendChain = Promise.resolve();
    this.receiveChain = Promise.resolve();
  }

  /** Close for good: no resume ticket survives an explicit close. */
  close(): void {
    this.connectAttempt++;
    this.ticket = null;
    this.finish("closed", true);
  }
}
