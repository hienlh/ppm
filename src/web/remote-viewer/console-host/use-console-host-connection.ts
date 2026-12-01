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
import { VideoCodec, type Bytes, type ServiceMsg, type SessionMsg, type SurfaceKind, type VideoHeader } from "../transport/sealed-channel-format";
import { isDecoderReset, isKeyFrame } from "../transport/service-protocol";
import { codecFromAccessUnit } from "./h264-codec-from-access-unit";
import { toConsoleMessages } from "./console-input-mapper";

export interface ConsoleBlocked { reason: string; surface: SurfaceKind; at: number }

export interface ConsoleHostState {
  transportState: TransportState;
  /** Why the last step failed or the connection ended, for the gate to show. */
  detail: string | null;
  session: SessionMsg | null;
  surface: SurfaceKind;
  controlEnabled: boolean;
  setControlEnabled: (on: boolean) => void;
  lastBlocked: ConsoleBlocked | null;
  scan: () => Promise<void>;
  enroll: (code: string, deviceName?: string) => Promise<void>;
  sas: () => void;
  reconnect: () => void;
  display: RemoteViewerDisplayChoice;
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
  const [session, setSession] = useState<SessionMsg | null>(null);
  const [surface, setSurface] = useState<SurfaceKind>("unknown");
  const [controlEnabled, setControlState] = useState(false);
  const [lastBlocked, setLastBlocked] = useState<ConsoleBlocked | null>(null);
  const [quality, setQualityState] = useState<{ preset: QualityPresetId; held: number }>({ preset: "balanced", held: 1 });
  const [audioOn, setAudioOnState] = useState(false);
  const [privacyOn, setPrivacyOnState] = useState(false);
  const [pendingHostClipboard, setPendingHostClipboard] = useState<string | null>(null);
  const [displayIndex, setDisplayIndex] = useState(0);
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
      case "surface": setSurface(msg.kind); return;
      case "blocked": setLastBlocked({ reason: msg.reason, surface: msg.surface, at: Date.now() }); return;
      case "control": setControlState(msg.enabled); return;
      case "quality": if (msg.tier) setQualityState({ preset: msg.tier, held: 1 }); return;
      case "audio":
        setAudioOnState(msg.on);
        if (msg.on) void audioRef.current.configure(2, 48_000); else audioRef.current.reset();
        return;
      case "privacy": setPrivacyOnState(msg.on); return;
      case "displays": setSession((s) => (s ? { ...s, displays: msg.displays, display: msg.display } : s)); setDisplayIndex(msg.display); return;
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
        onState: (s, d) => { setTransportState(s); setDetail(d ?? null); },
        onSession: (s) => {
          setSession(s);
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
        onClose: () => { audioRef.current.reset(); },
      },
    );
    transportRef.current = t;
    totalBytes.current = 0;
    void t.connect();
    // A tab coming back from the background may find its socket gone: reconnect once, which
    // resumes with the ticket when it is still fresh and asks for a scan otherwise.
    const onVisible = () => { if (!document.hidden && t.currentState === "closed") void t.connect(); };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      try { t.close(); } catch { /* tearing down regardless */ }
      try { decoderRef.current.reset(); } catch { /* tearing down regardless */ }
      try { audioRef.current.reset(); } catch { /* tearing down regardless */ }
      transportRef.current = null;
    };
  }, [generation, opts.url, opts.path, onMessage, onVideo]);

  useEffect(() => () => { if (clipboardTimer.current) clearTimeout(clipboardTimer.current); }, []);

  const send = useCallback((msg: Parameters<ServiceTransport["send"]>[0]) => { void transportRef.current?.send(msg); }, []);
  const sendMessage = useCallback((msg: Record<string, unknown>) => { for (const m of toConsoleMessages(msg)) send(m); }, [send]);

  const connState: RemoteViewerConnState = transportState === "session" ? "streaming"
    : transportState === "closed" ? "closed" : "connecting";
  const getTotalBytes = useCallback(() => totalBytes.current, []);
  const getFrameCount = useCallback(() => decoderRef.current.getFrameCount() + jpegFrames.current, []);

  const display: RemoteViewerDisplayChoice = useMemo(() => {
    const displays = (session?.displays ?? []).map((d) => ({ id: d.id, label: d.label, primary: d.primary, width: d.width, height: d.height }));
    return {
      displays,
      current: displays[displayIndex],
      select: (id: string) => send({ t: "display", id }),
      next: () => { if (displays.length > 1) send({ t: "display", id: displays[(displayIndex + 1) % displays.length]!.id }); },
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
    showCursor: true,
    setShowCursor: () => {},
    codec: null,
    setCodec: () => {},
    audioOn,
    setAudioOn: (on: boolean) => {
      setAudioOnState(on);
      // Created inside the click so the browser lets it play.
      if (on) void audio.configure(2, 48_000); else audio.reset();
      send({ t: "audio", on });
    },
    getAudioTracks: audio.getTracks,
    privacyOn,
    privacyError: null,
    setPrivacyOn: (on: boolean) => send({ t: "privacy", on }),
    hostModeId: null,
    hostOriginalModeId: null,
    resolutionError: null,
    setHostMode: () => {},
    // Refusals are shown by the console host's own notice, which knows the surface and the path.
    inputBlocked: null,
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
    enroll: (code, name) => transportRef.current?.enroll(code, name) ?? Promise.reject(new Error("not connected")),
    sas: () => send({ t: "sas" }),
    reconnect: () => setGeneration((g) => g + 1),
    display,
  };

  return { connection, console: consoleState };
}

