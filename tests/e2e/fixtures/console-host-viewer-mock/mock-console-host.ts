/**
 * A console host service written in TypeScript, for the viewer's tests before the real binary
 * exists. It runs the service's side of `PROTOCOL.md` for real — handshake, static-key signature,
 * sealed frames, passkey checks (`mock-passkey-verify.ts`, pinned to `passkeys.json`), enrolment
 * codes, resume tickets — and plays a scripted desktop: pictures from fixture files, a surface the
 * test can change, view-only until `control{enabled:true}`, and the relay's limits.
 *
 * One `MockConsoleHost` serves any number of connections; `accept()` takes a minimal socket so
 * the same code runs over an in-memory pair (unit tests) and a Bun WebSocket (the e2e server).
 */
import {
  FRAME_LIMITS, FrameKind, VIDEO_FLAG_KEY, VIDEO_FLAG_RESET, VideoCodec,
  type Bytes, type ConsoleCaps, type ConsoleDisplay, type Path, type ServiceMsg, type SurfaceKind,
} from "../../../../src/web/remote-viewer/transport/sealed-channel-format";
import {
  SealedChannel, deriveDirectionKeys, ecdhShared, generateEphemeralKeyPair, labelled, sessionKeysFor,
} from "../../../../src/web/remote-viewer/transport/sealed-channel";
import {
  authChallenge, encodeAudioHeader, encodeVideoHeader, enrollChallenge, enrollProofs, isValidViewerMessage,
  normalizeEnrollCode, proofsEqual, resumeProof, transcriptHash, userHandleFor, confirmChallenge, enrollCodeChallenge, SENSITIVE_SURFACES,
} from "../../../../src/web/remote-viewer/transport/service-protocol";
import { fromBase64Url, toBase64Url } from "../../../../src/web/remote-viewer/transport/webauthn";
import { LABELS } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";
import { verifyAssertion, verifyRegistration, type StoredCredential } from "./mock-passkey-verify";

export interface MockSocket {
  send(data: Bytes): void;
  close(): void;
}

export interface MockPicture {
  codec: "jpeg" | "h264";
  key: boolean;
  data: Bytes;
}

export interface MockConsoleHostOptions {
  /** Direct path names: the MagicDNS name and `https://<name>:8444`. */
  directRpId: string;
  directOrigin: string;
  /** Tunnel door names: the owner's Cloudflare hostname and `https://<hostname>`. */
  tunnelRpId?: string;
  tunnelOrigin?: string;
  /** An administrator gave the tunnel door full rights; by default it acts as the signed-in user. */
  tunnelFull?: boolean;
  /** The relay code a direct session gets for `enroll-code-request` (default: the relay's own). */
  relayCodeForRequest?: string;
  /** The machine has sound to send (`caps.audio`); false answers `audio{on}` with `blocked{unsupported}`. */
  audio?: boolean;
  /** Codes accepted for each path, as the installer would have printed them. */
  enrollCodes: Partial<Record<Path, string>>;
  /** Pictures sent in a loop once a session is open. */
  pictures: MockPicture[];
  width: number;
  height: number;
  fps?: number;
  /** The relay confirms each sensitive action with a fingerprint (true), or refuses it outright
   *  with `needs-direct` (false, the default: only an address of the machine's own may use it). */
  relayConfirm?: boolean;
  /** The pictures can carry the pointer, switched by `cursor{on}` (`caps.cursor`). */
  cursor?: boolean;
  displays?: ConsoleDisplay[];
}

export interface MockEvent { at: number; path: Path; kind: string; detail?: unknown }

const json = (msg: unknown) => new TextEncoder().encode(JSON.stringify(msg));
const plainFrame = (msg: unknown) => { const b = json(msg); const out = new Uint8Array(b.length + 1); out[0] = FrameKind.plain; out.set(b, 1); return out; };

export class MockConsoleHost {
  private staticKey!: CryptoKeyPair;
  private staticRaw!: Bytes;
  readonly credentials: StoredCredential[] = [];
  readonly events: MockEvent[] = [];
  surface: SurfaceKind = "desktop";
  /** Relay only: who is at the console. `present` is the user the relay runs as; otherwise nobody
   *  is, and the value is what that user could bring back (`disconnected`: an RDP connection took
   *  the session and closed; `remote`: one shows it now; `none`: signed out). */
  console: "present" | "disconnected" | "remote" | "none" = "present";
  /** The next reclaim is refused by Windows (`bye{reclaim-failed}`). */
  reclaimFails = false;
  private tickets = new Map<string, { secret: string; path: Path; expiresAt: number }>();
  private live = new Set<Connection>();
  /** Codes a session asked for: used once, each remembering the passkey that asked. */
  private issued = new Map<string, { path: Path; issuedBy: string }>();

  constructor(readonly opts: MockConsoleHostOptions) {}

  async init(): Promise<this> {
    this.staticKey = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]) as CryptoKeyPair;
    this.staticRaw = new Uint8Array(await crypto.subtle.exportKey("raw", this.staticKey.publicKey));
    return this;
  }

  get serviceStatic(): string {
    return toBase64Url(this.staticRaw);
  }

  /** Replace the long-term key, as a reinstall would. */
  async rotateStaticKey(): Promise<void> {
    await this.init();
  }

  log(path: Path, kind: string, detail?: unknown): void {
    this.events.push({ at: Date.now(), path, kind, detail });
  }

  /** A new viewer connection on `doorPath`. Feed it every message, and call `dropped` when the
   *  viewer's socket closes. */
  accept(socket: MockSocket, doorPath: Path): { receive: (data: Bytes) => void; dropped: () => void } {
    const conn = new Connection(this, socket, doorPath);
    return { receive: (data) => conn.receive(data), dropped: () => conn.dropped() };
  }

  /** Change what the console shows; every live session hears about it. */
  setSurface(kind: SurfaceKind): void {
    this.surface = kind;
    for (const c of this.live) c.surfaceChanged();
  }

  register(c: Connection): void {
    // A newly authenticated viewer replaces the session in force.
    for (const other of this.live) if (other !== c) other.bye("replaced");
    this.live.add(c);
  }
  unregister(c: Connection): void { this.live.delete(c); }

  /** End every open session with `reason`, as the service does (e.g. `no-console-user`). */
  byeAll(reason: string): void {
    for (const c of [...this.live]) c.bye(reason);
  }

  /** A fresh single-use code for `path`, as the service makes one for a session that asks. */
  issueCode(path: Path, issuedBy: string): string {
    const alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    const code = [...crypto.getRandomValues(new Uint8Array(12))].map((b) => alphabet[b & 31]).join("");
    this.issued.set(code, { path, issuedBy });
    return code;
  }

  /** Who issued `code` for `path`, consuming it; null when no live issued code matches. */
  takeIssuedCode(path: Path, code: string): string | null {
    const hit = this.issued.get(code);
    if (!hit || hit.path !== path) return null;
    this.issued.delete(code);
    return hit.issuedBy;
  }

  /** Live issued codes for `path`, oldest first (to match a proof against). */
  issuedCodes(path: Path): string[] {
    return [...this.issued].filter(([, v]) => v.path === path).map(([c]) => c);
  }

  issueTicket(path: Path): { ticketId: string; secret: string } {
    const ticketId = toBase64Url(crypto.getRandomValues(new Uint8Array(16)));
    const secret = toBase64Url(crypto.getRandomValues(new Uint8Array(32)));
    this.tickets.set(ticketId, { secret, path, expiresAt: Date.now() + 60_000 });
    return { ticketId, secret };
  }

  takeTicket(ticketId: string): { secret: string; path: Path; expiresAt: number } | null {
    const t = this.tickets.get(ticketId);
    this.tickets.delete(ticketId);
    return t && t.expiresAt > Date.now() ? t : null;
  }

  signStatic(th: Bytes): Promise<ArrayBuffer> {
    return crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, this.staticKey.privateKey, labelled(LABELS.staticSig, th));
  }
}

class Connection {
  private channel: SealedChannel | null = null;
  private th: Bytes | null = null;
  private inSession = false;
  private control = false;
  private enrollCode: string | null = null;
  /** Who issued the code this enrolment used: `admin` for the installer's, else a passkey id. */
  private enrollIssuedBy = "admin";
  private codesIssued = 0;
  /** The relay's scan before a code, as the service keeps it: the latest request only. */
  private codeChallengeN = 0;
  private pendingCode: { n: number; nonce: string; at: number } | null = null;
  private enrollRp: { rpId: string; origin: string } | null = null;
  private seq = 0;
  private timer: ReturnType<typeof setInterval> | null = null;
  private chain: Promise<void> = Promise.resolve();
  private sendChain: Promise<void> = Promise.resolve();
  private closed = false;
  private sessionId = "";
  private sessionCred: string | null = null;
  private confirmN = 0;
  private pendingConfirm: { n: number; nonce: string; surface: SurfaceKind; at: number } | null = null;
  private confirmWindow: { surface: SurfaceKind; until: number } | null = null;
  /** The hello announced a reclaim; the sign-in that follows waits for it. */
  private reclaimAnnounced = false;
  private awaitingReclaim = false;
  private resumedSignIn = false;

  constructor(private readonly host: MockConsoleHost, private readonly socket: MockSocket, private readonly path: Path) {}

  receive(data: Bytes): void {
    this.chain = this.chain.then(() => this.onFrame(data)).catch((e) => {
      this.host.log(this.path, "refused", (e as Error).message);
      this.bye("auth-failed");
    });
  }

  private async onFrame(data: Bytes): Promise<void> {
    if (this.closed) return;
    if (data[0] === FrameKind.plain) {
      if (this.channel) throw new Error("plain frame after keys");
      const msg = JSON.parse(new TextDecoder().decode(data.subarray(1)));
      if (!isValidViewerMessage(msg) || msg.t !== "hello") throw new Error("expected hello");
      if (msg.path !== this.path) throw new Error("path does not match the door");
      if (this.path === "relay" && this.host.console !== "present") {
        // As the real relay: refused before any sign-in, saying what the user could bring back,
        // unless the hello announces a reclaim of something there is to bring back.
        const offer = this.host.console;
        if (!(msg.reclaim === true && (offer === "disconnected" || offer === "remote"))) {
          this.host.log(this.path, "no-console-user", { offer, reclaim: msg.reclaim === true });
          this.socket.send(plainFrame({ t: "bye", reason: "no-console-user", reclaim: offer }));
          this.closed = true;
          try { this.socket.close(); } catch { /* already closed */ }
          return;
        }
      }
      this.reclaimAnnounced = msg.reclaim === true;
      return this.onHello(fromBase64Url(msg.clientEph));
    }
    if (!this.channel) throw new Error("sealed frame before keys");
    const opened = await this.channel.open(data);
    if (opened.kind !== FrameKind.control) throw new Error("viewer sent media");
    const limit = this.inSession ? FRAME_LIMITS.viewerFrameBytes : FRAME_LIMITS.preAuthFrameBytes;
    if (data.length > limit) throw new Error("frame too large");
    const msg = JSON.parse(new TextDecoder().decode(opened.payload));
    if (!isValidViewerMessage(msg)) throw new Error(`refused message ${String((msg as { t?: unknown }).t)}`);
    if (this.awaitingReclaim) return this.onReclaim(msg as { t: string });
    return this.inSession ? this.onSessionMsg(msg as never) : this.onPreSession(msg as never);
  }

  private async onHello(clientEph: Bytes): Promise<void> {
    const eph = await generateEphemeralKeyPair();
    const nonce = crypto.getRandomValues(new Uint8Array(32));
    const challengeFields = { serviceEph: toBase64Url(eph.publicRaw), serviceStatic: this.host.serviceStatic, nonce: toBase64Url(nonce) };
    const th = await transcriptHash(this.path, clientEph, challengeFields);
    const sig = new Uint8Array(await this.host.signStatic(th));
    const rp = this.ownRp;
    this.socket.send(plainFrame({
      t: "challenge", v: 1, ...challengeFields, staticSig: toBase64Url(sig),
      rpId: rp?.rpId ?? null, origin: rp?.origin ?? null,
      active: false, coreVersion: "0.0.0-mock",
    }));
    const keys = await deriveDirectionKeys(await ecdhShared(eph.privateKey, clientEph), th);
    this.channel = new SealedChannel(await sessionKeysFor(keys, "service"), FRAME_LIMITS.viewerFrameBytes);
    this.th = th;
  }

  private async onPreSession(msg: { t: string; [k: string]: unknown }): Promise<void> {
    const th = this.th!;
    switch (msg.t) {
      case "auth": {
        const cred = this.host.credentials.find((c) => c.id === msg.credId);
        const count = await verifyAssertion({
          credential: cred, path: this.path, challenge: await authChallenge(th),
          authenticatorData: msg.authenticatorData as string, clientDataJSON: msg.clientDataJSON as string,
          signature: msg.signature as string,
        });
        cred!.signCount = count;
        this.sessionCred = cred!.id;
        this.host.log(this.path, "auth", cred!.id);
        return this.openSession();
      }
      case "enroll-begin": {
        // The installer's code for this door, or one a session asked for (used once).
        const candidates = [normalizeEnrollCode(this.host.opts.enrollCodes[this.path] ?? ""), ...this.host.issuedCodes(this.path)].filter((c): c is string => !!c);
        let code: string | null = null;
        let proofs: Awaited<ReturnType<typeof enrollProofs>> | null = null;
        for (const c of candidates) {
          const p = await enrollProofs(c, th);
          if (proofsEqual(msg.codeProof as string, p.client)) { code = c; proofs = p; break; }
        }
        if (!code || !proofs) throw new Error("wrong code");
        this.enrollIssuedBy = this.host.takeIssuedCode(this.path, code) ?? "admin";
        // The direct and tunnel doors name their own RP; only the relay page states one.
        const rp = this.ownRp ?? { rpId: msg.rpId as string, origin: msg.origin as string };
        if (!rp.rpId || !rp.origin) throw new Error("relay enrolment needs its own names");
        this.enrollCode = code;
        this.enrollRp = rp;
        return this.sendControl({
          t: "enroll-options", serviceProof: proofs.service, rpId: rp.rpId, rpName: "PPM Console Host",
          userId: await userHandleFor(this.host.serviceStatic), userName: "mock-host",
          userDisplayName: "PPM Console Host on MOCK", algs: [-7, -8], timeoutMs: 120_000,
        });
      }
      case "enroll-finish": {
        if (!this.enrollCode || !this.enrollRp) throw new Error("enroll-finish before enroll-begin");
        const cred = await verifyRegistration({
          path: this.path, ...this.enrollRp, challenge: await enrollChallenge(th),
          credId: msg.credId as string, authenticatorData: msg.authenticatorData as string,
          clientDataJSON: msg.clientDataJSON as string, alg: msg.alg as number, publicKey: msg.publicKey as string,
          enrolledAt: Math.floor(Date.now() / 1000),
        });
        this.host.credentials.push(cred);
        this.sessionCred = cred.id;
        this.host.log(this.path, "enrolled", { id: cred.id, name: msg.name, issuedBy: this.enrollIssuedBy });
        await this.sendControl({ t: "enrolled", credId: cred.id });
        return this.openSession();
      }
      case "resume": {
        const t = this.host.takeTicket(msg.ticketId as string);
        if (!t || t.path !== this.path || !proofsEqual(msg.proof as string, await resumeProof(t.secret, th))) {
          throw new Error("bad resume ticket");
        }
        this.host.log(this.path, "resumed");
        this.resumedSignIn = true;
        return this.openSession();
      }
      default:
        throw new Error(`${msg.t} before the session`);
    }
  }

  /** The relay (unless it confirms each action) and the tunnel door by default act with the
   *  signed-in user's rights: sensitive surfaces, Ctrl+Alt+Del and privacy mode are refused. */
  private get capped(): boolean {
    return this.path === "tunnel" && this.host.opts.tunnelFull !== true;
  }

  /** The RP the service names itself on this door; null on the relay. */
  private get ownRp(): { rpId: string; origin: string } | null {
    const o = this.host.opts;
    if (this.path === "direct") return { rpId: o.directRpId, origin: o.directOrigin };
    if (this.path === "tunnel") return { rpId: o.tunnelRpId ?? "tunnel.example.test", origin: o.tunnelOrigin ?? "https://tunnel.example.test" };
    return null;
  }

  private statsTimer: ReturnType<typeof setInterval> | null = null;

  /** The sign-in after a `hello{reclaim:true}`: the first sealed message must be `reclaim`, and a
   *  resume never counts (the real relay's `take_reclaim`). */
  private async onReclaim(msg: { t: string }): Promise<void> {
    this.awaitingReclaim = false;
    if (msg.t !== "reclaim") return this.bye("protocol");
    if (this.resumedSignIn) { this.host.log(this.path, "reclaim-refused", "resume"); return this.bye("reclaim-failed"); }
    if (this.host.reclaimFails) { this.host.reclaimFails = false; this.host.log(this.path, "reclaim-refused", "windows"); return this.bye("reclaim-failed"); }
    this.host.log(this.path, "reclaimed", { from: this.host.console, passkey: this.sessionCred });
    this.host.console = "present";
    return this.openSession();
  }

  private async openSession(): Promise<void> {
    if (this.reclaimAnnounced) {
      // Hold the session until the viewer's sealed `reclaim` arrives.
      this.reclaimAnnounced = false;
      this.awaitingReclaim = true;
      return;
    }
    this.inSession = true;
    this.host.register(this);
    const caps = {
      codecs: ["h264", "jpeg"], audio: this.host.opts.audio !== false, clipboard: true, privacy: true, sas: true, enrollCode: this.path !== "tunnel",
      confirm: this.path === "relay" && this.host.opts.relayConfirm === true,
      cursor: this.host.opts.cursor === true,
      lock: true,
    } as ConsoleCaps & { confirm: boolean; cursor: boolean; lock: boolean };
    this.sessionId = toBase64Url(crypto.getRandomValues(new Uint8Array(16)));
    const displays = this.host.opts.displays ?? [{ id: "\\\\.\\DISPLAY1", label: "Mock Monitor", primary: true, x: 0, y: 0, width: this.host.opts.width, height: this.host.opts.height }];
    await this.sendControl({
      t: "session", sessionId: this.sessionId, path: this.path, capped: this.capped,
      control: false, displays, display: 0, caps, quality: { tier: "balanced", fps: this.host.opts.fps ?? 15 },
      expiresAt: Date.now() + 8 * 3600_000, coreVersion: "0.0.0-mock", uiVersion: null,
    });
    await this.sendControl({ t: "resume-ticket", ...this.host.issueTicket(this.path), expiresInMs: 60_000 });
    await this.sendControl({ t: "surface", kind: this.host.surface, desktop: this.host.surface === "desktop" ? "Default" : "Winlogon" });
    let i = 0;
    const pics = this.host.opts.pictures;
    const sendNext = () => {
      if (!pics.length) return;
      const pic = pics[i % pics.length]!;
      void this.sendVideo(pic, i === 0);
      i++;
    };
    sendNext();
    this.timer = setInterval(sendNext, 1000 / (this.host.opts.fps ?? 15));
    this.statsTimer = setInterval(() => void this.sendControl({
      t: "stats", fps: this.host.opts.fps ?? 15, kbps: 420, encoder: "mock", width: this.host.opts.width,
      height: this.host.opts.height, queueMs: 3, dropped: 0,
    } as ServiceMsg), 1000);
  }

  surfaceChanged(): void {
    this.confirmWindow = null;
    void this.sendControl({ t: "surface", kind: this.host.surface, desktop: this.host.surface === "desktop" ? "Default" : "Winlogon" });
  }

  /** Whether input may reach the console now, and why not. */
  private inputVerdict(): string | null {
    if (!this.control) return "view-only";
    if (this.path === "relay" && this.host.opts.relayConfirm && SENSITIVE_SURFACES.has(this.host.surface)) {
      const w = this.confirmWindow;
      if (!w || w.surface !== this.host.surface || w.until < Date.now()) return "needs-confirm";
    }
    if (this.capped && SENSITIVE_SURFACES.has(this.host.surface)) return "needs-direct";
    return null;
  }

  private async onSessionMsg(msg: { t: string; [k: string]: unknown }): Promise<void> {
    switch (msg.t) {
      case "input": {
        const e = msg.e as { k: string; down?: boolean };
        const release = e.k === "release-all" || e.down === false;
        const why = this.inputVerdict();
        if (why && !release) {
          this.host.log(this.path, "input-dropped", { why, e });
          return this.sendControl({ t: "blocked", reason: why as never, surface: this.host.surface });
        }
        this.host.log(this.path, "input", e);
        return;
      }
      case "sas": {
        const why = this.capped ? "needs-direct" : this.inputVerdict();
        if (why) {
          this.host.log(this.path, "sas-dropped", why);
          return this.sendControl({ t: "blocked", reason: why as never, surface: this.host.surface });
        }
        this.host.log(this.path, "sas");
        return;
      }
      case "confirm-begin": {
        if (this.path !== "relay" || !this.host.opts.relayConfirm) throw new Error("this path does not confirm actions");
        const nonce = toBase64Url(crypto.getRandomValues(new Uint8Array(32)));
        this.pendingConfirm = { n: ++this.confirmN, nonce, surface: this.host.surface, at: Date.now() };
        const process = this.host.surface === "elevated" ? "taskmgr.exe" : null;
        return this.sendControl({ t: "confirm-challenge", n: this.confirmN, nonce, surface: this.host.surface, windowMs: 10_000, process } as never);
      }
      case "confirm": {
        const p = this.pendingConfirm;
        this.pendingConfirm = null;
        if (!p || p.n !== msg.n || Date.now() - p.at > 60_000) throw new Error("no confirmation pending");
        if (msg.credId !== this.sessionCred) throw new Error("confirmation from another passkey");
        const cred = this.host.credentials.find((c) => c.id === msg.credId);
        cred!.signCount = await verifyAssertion({
          credential: cred, path: this.path,
          challenge: await confirmChallenge(this.th!, this.sessionId, p.surface, p.n, p.nonce),
          authenticatorData: msg.authenticatorData as string, clientDataJSON: msg.clientDataJSON as string,
          signature: msg.signature as string,
        });
        const until = Date.now() + 10_000;
        this.confirmWindow = p.surface === this.host.surface ? { surface: p.surface, until } : null;
        this.host.log(this.path, "confirmed", { n: p.n, surface: p.surface });
        return this.sendControl({ t: "confirmed", n: p.n, surface: p.surface, untilMs: until } as never);
      }
      case "control":
        this.control = msg.enabled === true;
        this.host.log(this.path, "control", this.control);
        return this.sendControl({ t: "control", enabled: this.control });
      case "quality":
        this.host.log(this.path, "quality", msg);
        return this.sendControl({ t: "quality", ...(msg.tier ? { tier: msg.tier } : { percent: msg.percent }), fps: (msg.fps as number) ?? 30 } as ServiceMsg);
      case "audio":
        if (msg.on === true && this.host.opts.audio === false) return this.blocked("unsupported");
        return this.sendControl({ t: "audio", on: msg.on === true });
      case "cursor":
        if (!this.host.opts.cursor) return this.sendControl({ t: "blocked", reason: "unsupported", surface: this.host.surface });
        this.host.log(this.path, "cursor", msg.on);
        return this.sendControl({ t: "cursor", on: msg.on === true } as ServiceMsg);
      case "privacy": {
        if (msg.on === true) {
          const why = this.capped ? "needs-direct" : !this.control ? "view-only" : this.host.surface !== "desktop" ? "not-desktop" : null;
          if (why) { this.host.log(this.path, "privacy-refused", why); return this.blocked(why); }
        }
        this.host.log(this.path, "privacy", msg.on === true);
        return this.sendControl({ t: "privacy", on: msg.on === true });
      }
      case "clipboard": {
        const s = this.host.surface;
        const why = !this.control ? "view-only"
          : s === "elevated" ? (this.capped ? "needs-direct" : null)
          : s !== "desktop" ? "not-desktop" : null;
        if (why) { this.host.log(this.path, "clipboard-refused", why); return this.blocked(why); }
        this.host.log(this.path, "clipboard", (msg.text as string).length);
        return;
      }
      case "clipboard-pull":
        return this.sendControl({ t: "clipboard", text: "copied on the mock host" });
      case "lock":
        this.host.log(this.path, "lock");
        return;
      case "ping":
        return this.sendControl({ t: "pong", n: msg.n as number });
      case "enroll-code-request": {
        // As the service: a session with full rights (direct or relay, never the tunnel door), at
        // most three codes a session.
        if (this.path === "tunnel") return this.sendControl({ t: "blocked", reason: "needs-direct", surface: this.host.surface });
        if (this.codesIssued >= 3) return this.sendControl({ t: "blocked", reason: "rate-limited", surface: this.host.surface });
        // On the relay the request only brings a challenge: the code follows a fresh scan.
        if (this.path === "relay") {
          const nonce = toBase64Url(crypto.getRandomValues(new Uint8Array(32)));
          this.pendingCode = { n: ++this.codeChallengeN, nonce, at: Date.now() };
          this.host.log(this.path, "relay-code-challenge", { n: this.codeChallengeN });
          return this.sendControl({ t: "enroll-code-challenge", n: this.codeChallengeN, nonce, windowMs: 60_000 });
        }
        this.codesIssued++;
        this.host.log(this.path, "relay-code");
        // Each door is its own mock here, so a direct session hands out the relay door's printed code.
        const code = this.host.opts.relayCodeForRequest ?? this.host.opts.enrollCodes.relay ?? "4D8R-1ZXW-9HTN";
        return this.sendControl({ t: "enroll-code", code: code.replace(/-/g, ""), path: "relay", expiresAt: Date.now() + 600_000 });
      }
      case "enroll-code-confirm": {
        // As the service: the latest challenge, in time, from the session's own passkey, verified.
        // Anything else ends the session (thrown: `auth-failed`).
        const p = this.pendingCode;
        this.pendingCode = null;
        if (this.path !== "relay" || !p || p.n !== msg.n || Date.now() - p.at > 60_000) throw new Error("no code scan pending");
        if (msg.credId !== this.sessionCred) throw new Error("code scan from another passkey");
        const cred = this.host.credentials.find((c) => c.id === msg.credId);
        cred!.signCount = await verifyAssertion({
          credential: cred, path: this.path,
          challenge: await enrollCodeChallenge(this.th!, this.sessionId, p.n, p.nonce),
          authenticatorData: msg.authenticatorData as string, clientDataJSON: msg.clientDataJSON as string,
          signature: msg.signature as string,
        });
        if (this.codesIssued >= 3) return this.sendControl({ t: "blocked", reason: "rate-limited", surface: this.host.surface });
        this.codesIssued++;
        this.host.log(this.path, "relay-code");
        const code = this.host.issueCode("relay", this.sessionCred ?? "unknown");
        return this.sendControl({ t: "enroll-code", code, path: "relay", expiresAt: Date.now() + 600_000 });
      }
      case "display": case "ack": case "keyframe":
        return;
      default:
        throw new Error(`unexpected ${msg.t}`);
    }
  }

  private blocked(reason: string): Promise<void> {
    return this.sendControl({ t: "blocked", reason: reason as never, surface: this.host.surface });
  }

  private sendControl(msg: ServiceMsg): Promise<void> {
    return this.sendSealed(FrameKind.control, json(msg));
  }

  private sendVideo(pic: MockPicture, first: boolean): Promise<void> {
    const header = encodeVideoHeader({
      codec: pic.codec === "h264" ? VideoCodec.h264 : VideoCodec.jpeg,
      flags: (pic.key ? VIDEO_FLAG_KEY : 0) | (first ? VIDEO_FLAG_RESET : 0),
      display: 0, seq: this.seq++, tsUs: BigInt(Math.round(performance.now() * 1000)),
      width: this.host.opts.width, height: this.host.opts.height,
    });
    const payload = new Uint8Array(header.length + pic.data.length);
    payload.set(header);
    payload.set(pic.data, header.length);
    return this.sendSealed(FrameKind.video, payload);
  }

  /** Not used by the scripted desktop yet; kept so audio frames can be exercised the same way. */
  sendAudio(packet: Bytes, seq: number): Promise<void> {
    const header = encodeAudioHeader({ codec: 1, channels: 2, seq, tsUs: BigInt(seq * 20_000) });
    const payload = new Uint8Array(header.length + packet.length);
    payload.set(header);
    payload.set(packet, header.length);
    return this.sendSealed(FrameKind.audio, payload);
  }

  private sendSealed(kind: number, payload: Bytes): Promise<void> {
    const channel = this.channel;
    if (!channel || this.closed) return Promise.resolve();
    this.sendChain = this.sendChain.then(async () => {
      if (this.closed) return;
      this.socket.send(await channel.seal(kind, payload));
    }).catch(() => { /* the socket is gone */ });
    return this.sendChain;
  }

  bye(reason: string): void {
    if (this.closed) return;
    const done = () => {
      this.closed = true;
      if (this.timer) clearInterval(this.timer);
      if (this.statsTimer) clearInterval(this.statsTimer);
      this.host.unregister(this);
      try { this.socket.close(); } catch { /* already closed */ }
    };
    if (this.channel && !this.channel.isClosed) {
      void this.sendSealed(FrameKind.control, json({ t: "bye", reason })).then(done);
    } else {
      try { this.socket.send(plainFrame({ t: "bye", reason })); } catch { /* closed */ }
      done();
    }
  }

  /** The socket went away from the viewer's side. */
  dropped(): void {
    this.closed = true;
    if (this.timer) clearInterval(this.timer);
    if (this.statsTimer) clearInterval(this.statsTimer);
    this.host.unregister(this);
  }
}

export type { Connection as MockConnection };
