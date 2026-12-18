/**
 * A console host session as the shared viewer screens see it: `ServiceTransport` underneath, the
 * `RemoteViewerConnection` contract on top, plus what only this service has — the gate before the
 * session (enrol, scan), the surface the console is on, view-only vs control, Ctrl+Alt+Del, and
 * why an input was refused.
 *
 * Video arrives as JPEG (drawn with `createImageBitmap`) or H.264 (WebCodecs, configured from the
 * SPS in the first key frame). A header flagged *reset* means the desktop or display changed:
 * the decoder is reset and waits for that key frame, while the canvas keeps the last picture so
 * the switch never shows black.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { QualityChoice, QualityPresetId } from "../../../shared/remote-desktop-quality";
import type { RemoteViewerConnState, RemoteViewerConnection, RemoteViewerDisplayChoice } from "../remote-viewer-contract";
import { useH264CanvasDecoder } from "../use-h264-canvas-decoder";
import { useOpusAudioPlayer } from "../use-opus-audio-player";
import { CLIPBOARD_READ_DELAY_MS, writeClientClipboard } from "../remote-desktop-clipboard-client";
import { ServiceTransport, type ServiceTransportOptions, type TransportState } from "../transport/service-transport";
import { VideoCodec, type Bytes, type ServiceMsg, type ReclaimOffer, type SessionMsg, type SurfaceKind, type VideoHeader } from "../transport/sealed-channel-format";
import { isDecoderReset, isKeyFrame, type ConfirmChallengeMsg, type EnrollCodeChallengeMsg } from "../transport/service-protocol";
import { codecFromAccessUnit } from "./h264-codec-from-access-unit";
import { toConsoleMessages } from "./console-input-mapper";
import { nextDisplayId, toViewerDisplays } from "./console-host-displays";
import type { RelayCodeState } from "./console-host-relay-code";
import { dropHeldEnrolCode } from "./console-host-enrol-link";

/** How long to wait for the service's `enroll-code` before saying it did not answer. */
const RELAY_CODE_TIMEOUT_MS = 8_000;

/** The service's `stats`, about once a second. */
export interface ConsoleServiceStats {
  encoder: string;
  fps: number;
  kbps: number;
  /** How long a picture waited in the service's send queue. */
  queueMs: number;
  dropped: number;
  width: number;
  height: number;
}

/** Characters of a passkey id the machine's passkey list and log show. */
const PASSKEY_SHORT_ID = 8;

/**
 * This device's passkey as the machine names it: the service's own field when it sends one,
 * else the first characters of the credential id this connection used, which is how the
 * service shortens it. Null after a resume with no passkey in this page.
 */
export function passkeyShortId(session: object, credId: string | null): string | null {
  const sent = (session as { passkeyId?: unknown }).passkeyId;
  const id = typeof sent === "string" && sent ? sent : credId;
  return id ? id.slice(0, PASSKEY_SHORT_ID) : null;
}

export interface ConsoleBlocked { reason: string; surface: SurfaceKind; at: number }

/** The last kind of action sent, so a confirmation can say what it approves. */
export type ConsoleActionKind = "click" | "type" | "sas";

export interface ConsoleConfirmState {
  /** The service refused an action on `surface` until it is confirmed (or one is about to be). */
  needed: { surface: SurfaceKind; kind: ConsoleActionKind } | null;
  /** The surface a confirmation is open for, and until when. */
  open: { surface: SurfaceKind; untilMs: number } | null;
  /** What the service will confirm, fetched as soon as the prompt opens so it can be shown before
   *  the fingerprint: the surface it sees and, on the desktop, the admin program aimed at. */
  challenge: { surface: SurfaceKind; process: string | null; at: number } | null;
}

export interface ConsoleHostState {
  transportState: TransportState;
  /** Why the last step failed or the connection ended, for the gate to show. */
  detail: string | null;
  /** With `no-console-user` on the relay: what this user could bring back to the machine's screen
   *  (null when the service did not say: an older console host). */
  reclaimOffer: ReclaimOffer | null;
  /** The sign-in under way is to bring the session back (after the person confirmed it). */
  reclaiming: boolean;
  /** Bring this user's session back to the machine's screen: a fresh connection and, with a pin,
   *  the scan, all within the tap that confirmed it. */
  reclaim: () => Promise<void>;
  session: SessionMsg | null;
  surface: SurfaceKind;
  controlEnabled: boolean;
  setControlEnabled: (on: boolean) => void;
  lastBlocked: ConsoleBlocked | null;
  scan: () => Promise<void>;
  /** The service lets this device in with no passkey (Tailscale address, own device, both switches on). */
  deviceSignInOffered: boolean;
  /** Sign in as this Tailscale device: no scan. */
  signInAsDevice: () => Promise<void>;
  enroll: (code: string, deviceName?: string) => Promise<void>;
  sas: () => void;
  reconnect: () => void;
  display: RemoteViewerDisplayChoice;
  /** The codec of the pictures arriving, and whether the first one was a key frame. */
  video: { codec: "h264" | "jpeg"; firstKey: boolean } | null;
  /** The service's own `stats`: its encoder, frame rate and bitrate. */
  stats: ConsoleServiceStats | null;
  /** The latest ping round trip, ms. */
  rttMs: number | null;
  /** The 8-character id of this device's passkey, as the machine's passkey list shows it. */
  passkeyId: string | null;
  /** Lock the machine (like Win+L), when the service offers it. */
  lock: () => void;
  /** An enrolment code for the requested door, issued by this authenticated session. */
  relayCode: RelayCodeState;
  requestRelayCode: () => void;
  /** On the relay: the scan the service asked for before it gives the code. Call from a real tap. */
  scanForRelayCode: () => void;
  dismissRelayCode: () => void;
  /** Per-action fingerprint confirmation (relay): the service asks for it with `caps.confirm`. */
  confirm: ConsoleConfirmState;
  requestConfirm: (kind: ConsoleActionKind) => void;
  dismissConfirm: () => void;
  approveConfirm: () => Promise<void>;
}

export interface UseConsoleHostConnectionOptions extends Omit<ServiceTransportOptions, "socketFactory"> {
  /** Quality to ask for once the session opens. */
  qualityChoice: QualityChoice;
  customPercent: number;
  customFps: number;
  clipboardSync: boolean;
}

export function useConsoleHostConnection(
  canvasRef: React.RefObject<HTMLCanvasElement | null>,
  opts: UseConsoleHostConnectionOptions,
): { connection: RemoteViewerConnection; console: ConsoleHostState } {
  const [transportState, setTransportState] = useState<TransportState>("closed");
  const [detail, setDetail] = useState<string | null>(null);
  const [deviceSignInOffered, setDeviceSignInOffered] = useState(false);
  const [reclaimInfo, setReclaimInfo] = useState<{ offer: ReclaimOffer | null; active: boolean }>({ offer: null, active: false });
  const [session, setSession] = useState<SessionMsg | null>(null);
  const [surface, setSurface] = useState<SurfaceKind>("unknown");
  const [controlEnabled, setControlState] = useState(false);
  const [lastBlocked, setLastBlocked] = useState<ConsoleBlocked | null>(null);
  const [quality, setQualityState] = useState<{ preset: QualityPresetId; held: number }>({ preset: "balanced", held: 1 });
  const [audioOn, setAudioOnState] = useState(false);
  const [privacyOn, setPrivacyOnState] = useState(false);
  const [privacyError, setPrivacyError] = useState<string | null>(null);
  // The switch the user last flipped, so a refusal can be pinned on it.
  const awaitingRef = useRef<"audio" | "privacy" | null>(null);
  /** The pointer drawn into the pictures, as the service reports it. Every session starts with it on. */
  const [cursorOn, setCursorOn] = useState(true);
  const [pendingHostClipboard, setPendingHostClipboard] = useState<string | null>(null);
  const [displayIndex, setDisplayIndex] = useState(0);
  const [videoInfo, setVideoInfo] = useState<{ codec: "h264" | "jpeg"; firstKey: boolean } | null>(null);
  const videoCodecRef = useRef<string | null>(null);
  const [serviceStats, setServiceStats] = useState<ConsoleServiceStats | null>(null);
  const [rttMs, setRttMs] = useState<number | null>(null);
  const [passkeyId, setPasskeyId] = useState<string | null>(null);
  const [relayCode, setRelayCode] = useState<RelayCodeState>({ status: "idle" });
  const relayCodeTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** A code request is waiting for its answer: a `blocked` then is that answer, not an input refusal. */
  const relayCodeAsking = useRef(false);
  /** The relay's `enroll-code-challenge` waiting for the person's scan. */
  const relayCodeChallenge = useRef<EnrollCodeChallengeMsg | null>(null);
  /** A request is running (asking, scanning or waiting for the code): asking again would replace
   *  the challenge under the person's own scan, so the menu item does nothing meanwhile. */
  const relayCodeBusy = useRef(false);
  /** Bumped by Close and by a new connection: a scan finishing after either sends nothing. */
  const relayCodeRound = useRef(0);
  const [confirmState, setConfirmState] = useState<ConsoleConfirmState>({ needed: null, open: null, challenge: null });
  const challengeRef = useRef<ConfirmChallengeMsg | null>(null);
  const lastActionKind = useRef<ConsoleActionKind>("click");
  const surfaceRef = useRef<SurfaceKind>("unknown");
  const [jpegSize, setJpegSize] = useState({ width: 0, height: 0 });
  const totalBytes = useRef(0);
  const jpegFrames = useRef(0);
  const lastCodec = useRef<number | null>(null);
  const h264Codec = useRef<string | null>(null);
  const transportRef = useRef<ServiceTransport | null>(null);
  const optsRef = useRef(opts);
  optsRef.current = opts;
  const clipboardTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const decoder = useH264CanvasDecoder(canvasRef);
  const audio = useOpusAudioPlayer();
  const decoderRef = useRef(decoder);
  decoderRef.current = decoder;
  const audioRef = useRef(audio);
  audioRef.current = audio;

  const drawJpeg = useCallback(async (data: Bytes) => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const bitmap = await createImageBitmap(new Blob([data], { type: "image/jpeg" }));
    if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
      canvas.width = bitmap.width;
      canvas.height = bitmap.height;
      setJpegSize({ width: bitmap.width, height: bitmap.height });
    }
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    bitmap.close();
    jpegFrames.current++;
  }, [canvasRef]);

  const onVideo = useCallback((h: VideoHeader, data: Bytes) => {
    totalBytes.current += data.length;
    const codec = h.codec === VideoCodec.h264 ? "h264" : "jpeg";
    // Once per codec: the first picture of a stream must be a key frame or nothing decodes.
    if (videoCodecRef.current !== codec) {
      videoCodecRef.current = codec;
      setVideoInfo({ codec, firstKey: isKeyFrame(h) });
    }
    if (h.codec === VideoCodec.jpeg) {
      lastCodec.current = VideoCodec.jpeg;
      void drawJpeg(data).catch(() => { /* one bad picture; the next replaces it */ });
      return;
    }
    const d = decoderRef.current;
    if (isDecoderReset(h) || lastCodec.current !== VideoCodec.h264) {
      // A new desktop or display: start clean, keep the last picture on the canvas meanwhile.
      lastCodec.current = VideoCodec.h264;
      h264Codec.current = null;
    }
    if (isKeyFrame(h)) {
      const codec = codecFromAccessUnit(data);
      if (codec && codec !== h264Codec.current) {
        h264Codec.current = codec;
        void d.configure(codec).then(() => decoderRef.current.decodeAccessUnit(data, true));
        return;
      }
    }
    if (h264Codec.current) d.decodeAccessUnit(data, isKeyFrame(h));
  }, [drawJpeg]);

  const onMessage = useCallback((msg: ServiceMsg) => {
    switch (msg.t) {
      case "surface":
        setSurface(msg.kind);
        surfaceRef.current = msg.kind;
        // A confirmation is for the surface it was given on; a new surface needs its own.
        challengeRef.current = null;
        setConfirmState((c) => ({ needed: null, challenge: null, open: c.open && c.open.surface === msg.kind ? c.open : null }));
        return;
      case "blocked":
        if ((msg.reason as string) === "needs-confirm") {
          setConfirmState((c) => ({ ...c, needed: { surface: msg.surface, kind: lastActionKind.current } }));
          return;
        }
        if (awaitingRef.current === "audio" && msg.reason === "unsupported") {
          // The machine has no sound to send: the switch goes back off.
          awaitingRef.current = null;
          setAudioOnState(false);
          audioRef.current.reset();
        } else if (awaitingRef.current === "privacy") {
          awaitingRef.current = null;
          setPrivacyError(msg.reason === "needs-direct"
            ? "Privacy mode needs the machine's full rights, which this address does not have."
            : "The machine did not turn on privacy mode.");
        }
        // A code request the machine refused (one session gets three codes at most): shown in the
        // code panel, not as an input refusal.
        if (relayCodeAsking.current && (msg.reason === "rate-limited" || msg.reason === "needs-direct" || msg.reason === "unsupported")) {
          relayCodeAsking.current = false;
          relayCodeBusy.current = false;
          if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
          setRelayCode({ status: "error", message: msg.reason === "rate-limited"
            ? "This session has already given out three codes. Run enroll-code relay at the machine for more."
            : msg.reason === "needs-direct" ? "This connection may not give out codes." : "The machine did not give a code. Try again." });
          return;
        }
        setLastBlocked({ reason: msg.reason, surface: msg.surface, at: Date.now() });
        return;
      case "control": setControlState(msg.enabled); return;
      case "quality": if (msg.tier) setQualityState({ preset: msg.tier, held: 1 }); return;
      case "audio":
        if (awaitingRef.current === "audio") awaitingRef.current = null;
        setAudioOnState(msg.on);
        if (msg.on) void audioRef.current.configure(2, 48_000); else audioRef.current.reset();
        return;
      case "privacy":
        if (awaitingRef.current === "privacy") awaitingRef.current = null;
        setPrivacyError(null);
        setPrivacyOnState(msg.on);
        return;
      case "cursor": setCursorOn(msg.on); return;
      case "stats":
        setServiceStats({ encoder: msg.encoder, fps: msg.fps, kbps: msg.kbps, queueMs: msg.queueMs, dropped: msg.dropped, width: msg.width, height: msg.height });
        return;
      case "displays": setSession((s) => (s ? { ...s, displays: msg.displays, display: msg.display } : s)); setDisplayIndex(msg.display); return;
      case "enroll-code":
        relayCodeAsking.current = false;
        relayCodeBusy.current = false;
        relayCodeChallenge.current = null;
        if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
        // Only the code this session asked for: one arriving unasked is not shown.
        setRelayCode((c) => ((c.status === "asking" || c.status === "scanning") && (msg.path === "relay" || msg.path === "direct")
          ? { status: "ready", code: msg.code, path: msg.path, expiresAt: msg.expiresAt } : c));
        return;
      case "enroll-code-challenge": {
        // The relay gives a code only after a fresh scan: show the button that starts it (WebAuthn
        // needs the person's own tap) and give up when the challenge runs out.
        if (!relayCodeAsking.current) return;
        // While the person decides, a `blocked` is about something else (input, clipboard), not this.
        relayCodeAsking.current = false;
        if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
        relayCodeChallenge.current = msg;
        setRelayCode({ status: "scan" });
        // The button goes 15 seconds before the machine's window closes, so a scan started at the
        // last moment still arrives in time.
        relayCodeTimer.current = setTimeout(() => {
          relayCodeBusy.current = false;
          relayCodeChallenge.current = null;
          setRelayCode((c) => (c.status === "scan" ? { status: "error", message: "The scan was not done in time. No code was given; ask again." } : c));
        }, Math.max(5_000, msg.windowMs - 15_000));
        return;
      }
      case "clipboard": {
        if (!optsRef.current.clipboardSync) return;
        const text = msg.text;
        void writeClientClipboard(text).then((wrote) => { if (!wrote) setPendingHostClipboard(text); });
        return;
      }
      default:
    }
  }, []);

  const [generation, setGeneration] = useState(0);
  useEffect(() => {
    const o = optsRef.current;
    const t = new ServiceTransport(
      { url: o.url, path: o.path, pageOrigin: o.pageOrigin, pins: o.pins, signer: o.signer, creator: o.creator, now: o.now },
      {
        onState: (s, d) => {
          setTransportState(s);
          setDetail(d ?? null);
          setReclaimInfo({ offer: t.reclaimOffer, active: t.isReclaiming });
          setDeviceSignInOffered(t.deviceSignInOffered);
        },
        onSession: (s) => {
          dropHeldEnrolCode();
          // A new or resumed connection: a challenge from the old one cannot be answered here.
          if (relayCodeBusy.current) {
            relayCodeRound.current++;
            relayCodeBusy.current = false;
            relayCodeAsking.current = false;
            relayCodeChallenge.current = null;
            if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
            setRelayCode({ status: "error", message: "The connection was renewed. No code was given; ask again." });
          }
          setSession(s);
          setPasskeyId(passkeyShortId(s, t.sessionCredential));
          setCursorOn(true);
          // Audio and privacy are off at the start of every session, a resume included.
          setAudioOnState(false);
          audioRef.current.reset();
          setPrivacyOnState(false);
          setPrivacyError(null);
          awaitingRef.current = null;
          setControlState(s.control);
          setDisplayIndex(s.display);
          if (s.quality.tier) setQualityState({ preset: s.quality.tier, held: 1 });
          const q = optsRef.current;
          const wanted = q.qualityChoice === "custom"
            ? { t: "quality" as const, percent: Math.round(q.customPercent), fps: q.customFps }
            : { t: "quality" as const, tier: q.qualityChoice };
          void t.send(wanted);
        },
        onMessage,
        onVideo,
        onAudio: (_h, data) => audioRef.current.decodePacket(data),
        onRtt: (ms) => setRttMs(ms),
        onClose: () => { audioRef.current.reset(); },
      },
    );
    transportRef.current = t;
    totalBytes.current = 0;
    void t.connect();
    // A tab coming back from the background may find its socket gone: reconnect once, which
    // resumes with the ticket when it is still fresh and asks for a scan otherwise.
    // Never after `bye{version}`: this page is out of date, and every retry would count toward the
    // service locking the path.
    const onVisible = () => { if (!document.hidden && t.currentState === "closed" && !t.outdated) void t.connect(); };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      try { t.close(); } catch { /* tearing down regardless */ }
      try { decoderRef.current.reset(); } catch { /* tearing down regardless */ }
      try { audioRef.current.reset(); } catch { /* tearing down regardless */ }
      transportRef.current = null;
    };
  }, [generation, opts.url, opts.path, onMessage, onVideo]);

  useEffect(() => () => {
    if (clipboardTimer.current) clearTimeout(clipboardTimer.current);
    if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
  }, []);

  // As soon as a confirmation is needed, ask the service what it would confirm, so the prompt can
  // name the admin program before the user touches the fingerprint reader.
  const needed = confirmState.needed;
  useEffect(() => {
    const t = transportRef.current;
    if (!needed || !t || challengeRef.current) return;
    let live = true;
    t.beginConfirm().then((c) => {
      if (!live) return;
      challengeRef.current = c;
      setConfirmState((s) => (s.needed ? { ...s, challenge: { surface: c.surface, process: c.process ?? null, at: Date.now() } } : s));
    }).catch(() => { /* the Approve tap asks again */ });
    return () => { live = false; };
  }, [needed]);

  const send = useCallback((msg: Parameters<ServiceTransport["send"]>[0]) => { void transportRef.current?.send(msg); }, []);
  const sendMessage = useCallback((msg: Record<string, unknown>) => {
    if (msg.type === "pointer" && msg.down === true) lastActionKind.current = "click";
    else if ((msg.type === "key" && msg.down === true) || msg.type === "text") lastActionKind.current = "type";
    for (const m of toConsoleMessages(msg)) send(m);
  }, [send]);

  const connState: RemoteViewerConnState = transportState === "session" ? "streaming"
    : transportState === "closed" ? "closed" : "connecting";
  const getTotalBytes = useCallback(() => totalBytes.current, []);
  const getFrameCount = useCallback(() => decoderRef.current.getFrameCount() + jpegFrames.current, []);

  const display: RemoteViewerDisplayChoice = useMemo(() => {
    const displays = toViewerDisplays(session?.displays ?? []);
    return {
      displays,
      current: displays[displayIndex],
      // The service answers with `displays{display}`, and the next key frame carries the reset flag.
      select: (id: string) => send({ t: "display", id }),
      next: () => { const id = nextDisplayId(displays, displayIndex); if (id) send({ t: "display", id }); },
    };
  }, [session, displayIndex, send]);

  const connection: RemoteViewerConnection = {
    connState,
    errorMessage: detail,
    decoderStatus: lastCodec.current === VideoCodec.jpeg ? "ready" : decoder.status,
    decoderErrorMessage: decoder.errorMessage,
    sendMessage,
    reconnect: () => setGeneration((g) => g + 1),
    getTotalBytes,
    getFrameCount,
    frameSize: lastCodec.current === VideoCodec.jpeg ? jpegSize : decoder.frameSize,
    quality,
    setQuality: (choice: QualityChoice) => {
      if (choice === "custom") send({ t: "quality", percent: Math.round(optsRef.current.customPercent), fps: optsRef.current.customFps });
      else send({ t: "quality", tier: choice });
    },
    setCustomQuality: (percent: number, fps: number) => send({ t: "quality", percent: Math.round(percent), fps }),
    showCursor: cursorOn,
    // Not optimistic: the service answers with the state it applies.
    setShowCursor: (on: boolean) => send({ t: "cursor", on }),
    codec: null,
    setCodec: () => {},
    audioOn,
    setAudioOn: (on: boolean) => {
      setAudioOnState(on);
      awaitingRef.current = "audio";
      // Created inside the click so the browser lets it play.
      if (on) void audio.configure(2, 48_000); else audio.reset();
      send({ t: "audio", on });
    },
    getAudioTracks: audio.getTracks,
    privacyOn,
    privacyError,
    // Not optimistic: the service answers privacy{on} with the state it applies.
    setPrivacyOn: (on: boolean) => { awaitingRef.current = "privacy"; setPrivacyError(null); send({ t: "privacy", on }); },
    hostModeId: null,
    hostOriginalModeId: null,
    resolutionError: null,
    setHostMode: () => {},
    // Refusals are shown by the console host's own notice, which knows the surface and the path.
    inputBlocked: null,
    showDesktopError: null,
    // The service captures every screen itself; it explains refusals with its own panel.
    secureScreen: false,
    pendingHostClipboard,
    clearHostClipboard: () => setPendingHostClipboard(null),
    sendClipboard: (text: string, paste: boolean, shift = false) => {
      send({ t: "clipboard", text });
      // The service puts the text on the host clipboard; the paste itself is the keystroke the
      // user pressed, sent the way any other key is.
      if (paste) {
        const combo = shift ? ["ControlLeft", "ShiftLeft", "KeyV"] : ["ControlLeft", "KeyV"];
        for (const code of combo) sendMessage({ type: "key", code, down: true });
        for (const code of [...combo].reverse()) sendMessage({ type: "key", code, down: false });
      }
    },
    requestHostClipboard: () => {
      if (clipboardTimer.current) clearTimeout(clipboardTimer.current);
      clipboardTimer.current = setTimeout(() => send({ t: "clipboard-pull" }), CLIPBOARD_READ_DELAY_MS);
    },
  };

  const consoleState: ConsoleHostState = {
    transportState,
    detail,
    session,
    surface,
    controlEnabled,
    setControlEnabled: (on: boolean) => send({ t: "control", enabled: on }),
    lastBlocked,
    scan: () => transportRef.current?.scan() ?? Promise.reject(new Error("not connected")),
    deviceSignInOffered,
    signInAsDevice: () => transportRef.current?.signInAsDevice() ?? Promise.reject(new Error("not connected")),
    reclaimOffer: reclaimInfo.offer,
    reclaiming: reclaimInfo.active,
    reclaim: () => transportRef.current?.reclaim() ?? Promise.reject(new Error("not connected")),
    enroll: (code, name) => transportRef.current?.enroll(code, name) ?? Promise.reject(new Error("not connected")),
    sas: () => { lastActionKind.current = "sas"; send({ t: "sas" }); },
    confirm: confirmState,
    requestConfirm: (kind) => setConfirmState((c) => ({ ...c, needed: { surface: surfaceRef.current, kind } })),
    dismissConfirm: () => { challengeRef.current = null; setConfirmState((c) => ({ ...c, needed: null, challenge: null })); },
    approveConfirm: async () => {
      const t = transportRef.current;
      if (!t) throw new Error("Not connected.");
      let challenge = challengeRef.current;
      // The service keeps a nonce 60 s; past that, ask again (the prompt then shows the fresh one).
      if (!challenge || Date.now() - (confirmState.challenge?.at ?? 0) > 50_000) {
        challengeRef.current = null;
        challenge = await t.beginConfirm();
        challengeRef.current = challenge;
        setConfirmState((c) => ({ ...c, challenge: { surface: challenge!.surface, process: challenge!.process ?? null, at: Date.now() } }));
      }
      challengeRef.current = null;
      const ok = await t.finishConfirm(challenge);
      // The window is the service's: until its deadline or the next surface change.
      const untilMs = Date.now() + Math.max(0, ok.untilMs - Date.now());
      setConfirmState({ needed: null, challenge: null, open: { surface: ok.surface, untilMs } });
    },
    reconnect: () => setGeneration((g) => g + 1),
    display,
    video: videoInfo,
    stats: serviceStats,
    rttMs,
    passkeyId,
    lock: () => send({ t: "lock" } as never),
    relayCode,
    requestRelayCode: () => {
      if (relayCodeBusy.current) return;
      if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
      relayCodeBusy.current = true;
      setRelayCode({ status: "asking" });
      relayCodeAsking.current = true;
      send({ t: "enroll-code-request", path: opts.path });
      relayCodeTimer.current = setTimeout(() => {
        relayCodeAsking.current = false;
        relayCodeBusy.current = false;
        setRelayCode((c) => (c.status === "asking"
          ? { status: "error", message: "The machine did not answer. Try again." } : c));
      }, RELAY_CODE_TIMEOUT_MS);
    },
    scanForRelayCode: () => {
      const t = transportRef.current;
      const challenge = relayCodeChallenge.current;
      if (!t || !challenge) return;
      const round = relayCodeRound.current;
      const current = () => relayCodeRound.current === round;
      relayCodeChallenge.current = null;
      if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
      setRelayCode({ status: "scanning" });
      t.scanForRelayCode(challenge, current).then(() => {
        if (!current()) return;
        // Sent: the answer is the code, or a refusal that belongs in this panel.
        relayCodeAsking.current = true;
        if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
        relayCodeTimer.current = setTimeout(() => {
          relayCodeAsking.current = false;
          relayCodeBusy.current = false;
          setRelayCode((c) => (c.status === "scanning" ? { status: "error", message: "The machine did not answer. Try again." } : c));
        }, RELAY_CODE_TIMEOUT_MS);
      }, () => {
        if (!current()) return;
        // Cancelled, or the fingerprint was not recognised: nothing was sent, so no code.
        relayCodeBusy.current = false;
        setRelayCode({ status: "error", message: "The scan was cancelled or did not work. No code was given." });
      });
    },
    dismissRelayCode: () => {
      relayCodeRound.current++;
      relayCodeBusy.current = false;
      relayCodeAsking.current = false;
      relayCodeChallenge.current = null;
      if (relayCodeTimer.current) clearTimeout(relayCodeTimer.current);
      setRelayCode({ status: "idle" });
    },
  };

  return { connection, console: consoleState };
}

