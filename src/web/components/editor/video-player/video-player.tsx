import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { newMediaSessionId, rawMediaUrl, stopTranscode, transcodeMediaUrl } from "@/lib/media-url";
import { downloadFile } from "@/lib/file-download";
import { TEXT_BUTTON } from "@/lib/control-size";
import { toast } from "sonner";
import { VideoPlayerControls } from "./video-player-controls";
import {
  DOUBLE_TAP_MS, TAP_MAX_MS, TAP_SLOP_PX, doubleTapSeek, isDoubleTap, tapZone, type Tap,
} from "./video-tap-gesture";
import { SPEED_STEPS } from "./video-settings-menu";
import { useVideoKeyboardShortcuts, type VideoPlayerActions } from "./use-video-keyboard-shortcuts";
import {
  IDENTITY_TRANSFORM, fittedMaxSize, rotateClockwise, rotateCounterClockwise, toCssTransform, type VideoTransform,
} from "./video-transform";

/** `HTMLMediaElement.readyState` levels. */
const HAVE_METADATA = 1;
const HAVE_FUTURE_DATA = 3;

/** Picture in picture: the standard API, or Safari's own presentation mode (iPhone, iPad, Mac). */
type PipVideo = HTMLVideoElement & {
  webkitSetPresentationMode?: (mode: "inline" | "picture-in-picture") => void;
  webkitPresentationMode?: string;
};

function canPictureInPicture(): boolean {
  if (typeof document === "undefined") return false;
  if ((document as Document & { pictureInPictureEnabled?: boolean }).pictureInPictureEnabled) return true;
  return typeof HTMLVideoElement !== "undefined" && "webkitSetPresentationMode" in HTMLVideoElement.prototype;
}

function togglePictureInPicture(v: PipVideo | null) {
  if (!v) return;
  if (document.pictureInPictureElement) { void document.exitPictureInPicture().catch(() => {}); return; }
  if (v.requestPictureInPicture) { void v.requestPictureInPicture().catch(() => {}); return; }
  v.webkitSetPresentationMode?.(v.webkitPresentationMode === "picture-in-picture" ? "inline" : "picture-in-picture");
}

function clampSeek(t: number, duration: number | null): number {
  return Math.max(0, duration ? Math.min(t, duration - 0.5) : t);
}

interface Props {
  filePath: string;
  projectName: string;
  /**
   * `native`: the browser decodes the file itself, streamed by Range requests — seeking
   * is a `currentTime` assignment. `transcode`: ffmpeg pipes a live fragmented MP4 with
   * no duration, so the bar uses ffprobe's duration and a seek restarts the stream at
   * `?start=`; position on screen = start + currentTime.
   */
  mode: "native" | "transcode";
  /** Seconds from ffprobe (transcode mode); native mode reads it from the element. */
  probeDuration?: number | null;
  /** Transcode mode: `smooth` holds the stream to ~4 Mbit/s for a slow link (the File Explorer's Smooth choice). */
  quality?: "smooth";
  /** Native decode failed (e.g. HEVC in .mov) — caller may retry through ffmpeg. */
  onNativeError?: () => void;
}

/**
 * PPM's own player for every video, on both playback paths, so speed, rotation, picture in picture,
 * download, shortcuts and touch behave the same in every browser. The browser's controls are never
 * used: their 3-dot menu has no speed item in some browsers (Firefox has no such menu at all).
 */
export function VideoPlayer({ filePath, projectName, mode, quality, probeDuration = null, onNativeError }: Props) {
  const rootRef = useRef<HTMLDivElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  // Whether the user wants playback. Read after a transcode restart to decide between
  // resuming and staying paused; derived from user actions, not `video.paused`, because
  // the element reports paused while a fresh stream is still loading.
  const wantPlayRef = useRef(true);
  // Set while a drag holds a playing video still, so the release knows to play it again.
  const resumeAfterScrubRef = useRef(false);
  // How the last press on the picture was made: only a mouse click toggles play (see the stage).
  const lastPointerRef = useRef<string>("mouse");
  // One id per mounted player: the server replaces (kills) this player's previous
  // ffmpeg job on every seek and stops it when told the player is gone.
  const [sessionId] = useState(newMediaSessionId);

  const [start, setStart] = useState(0);
  const [elapsed, setElapsed] = useState(0);
  const [nativeDuration, setNativeDuration] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [waiting, setWaiting] = useState(true);
  const [scrub, setScrub] = useState<number | null>(null);
  const [volume, setVolume] = useState(1);
  const [muted, setMuted] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [transform, setTransform] = useState<VideoTransform>(IDENTITY_TRANSFORM);
  const [fullscreen, setFullscreen] = useState(false);
  const [box, setBox] = useState({ width: 0, height: 0 });
  const [error, setError] = useState<string | null>(null);
  // Touch layout: the bar floats over the picture and a tap on the picture shows or hides it.
  const [touchUi, setTouchUi] = useState(() => typeof window !== "undefined" && !!window.matchMedia?.("(pointer: coarse)").matches);
  const [controlsShown, setControlsShown] = useState(true);
  const [seekFlash, setSeekFlash] = useState<{ id: number; seconds: number } | null>(null);
  const pressRef = useRef<{ x: number; y: number; t: number } | null>(null);
  const lastTapRef = useRef<Tap | null>(null);
  const singleTapTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const flashTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const isTranscode = mode === "transcode";
  const src = isTranscode ? transcodeMediaUrl(filePath, projectName, start, sessionId, quality) : rawMediaUrl(filePath, projectName);
  const duration = isTranscode ? probeDuration : nativeDuration;
  const position = scrub ?? (isTranscode ? start + elapsed : elapsed);

  // New source (mount, other file, or transcode restart) → back to loading state.
  useEffect(() => { setElapsed(0); setWaiting(true); setError(null); }, [src]);
  useEffect(() => { setStart(0); setNativeDuration(null); setTransform(IDENTITY_TRANSFORM); }, [filePath, mode]);

  const applyMetadata = (v: HTMLVideoElement) => {
    // Re-apply user settings: a fresh load (seek restart, retry) resets the element.
    v.playbackRate = speed;
    v.volume = volume;
    v.muted = muted;
    if (!isTranscode && Number.isFinite(v.duration)) setNativeDuration(v.duration);
    if (isTranscode && !wantPlayRef.current) v.pause();
    // A file that does not autoplay stops at its first frame, and `canplay` may never fire for it.
    if (!isTranscode && v.paused) setWaiting(false);
  };

  // React sets `src` while it renders, before the element is in the page, and the browser
  // starts loading right then — so a file already in its media cache fires `loadedmetadata`,
  // `canplay` and `play` before React commits the element, and React drops events aimed at an
  // element it has not committed. None of them fires again, which left the seek bar (drawn
  // only once the duration is known) missing. Read what the element already knows instead;
  // declared after the resets above so that it, not they, has the last word.
  useEffect(() => {
    const v = videoRef.current;
    if (!v) return;
    if (v.readyState >= HAVE_METADATA) applyMetadata(v);
    if (v.readyState >= HAVE_FUTURE_DATA || (!isTranscode && v.readyState >= HAVE_METADATA && v.paused)) setWaiting(false);
    setPlaying(!v.paused);
  }, [src]);

  // A paused video always shows its controls, so a hidden bar never strands a stopped picture.
  useEffect(() => { if (!playing) setControlsShown(true); }, [playing]);
  useEffect(() => () => { clearTimeout(singleTapTimerRef.current); clearTimeout(flashTimerRef.current); }, []);

  // Element properties survive src changes but not a remount; keep them in sync with state.
  useEffect(() => { const v = videoRef.current; if (v) { v.volume = volume; v.muted = muted; } }, [volume, muted]);
  useEffect(() => { const v = videoRef.current; if (v) v.playbackRate = speed; }, [speed, src]);

  // Leaving the player must stop its ffmpeg job explicitly: a detached <video> keeps its
  // fetch alive until garbage-collected, and a proxy such as Cloudflare Tunnel keeps the
  // origin request open even after the browser has dropped it. Emptying the source aborts
  // the local load; the DELETE tells the server. `isConnected` guards StrictMode's
  // simulated unmount, where the element stays in the DOM and React would not re-apply
  // the src attribute afterwards. `pagehide` covers reload/close, where cleanups never run.
  useEffect(() => {
    const v = videoRef.current;
    const stop = () => { if (isTranscode) stopTranscode(filePath, projectName, sessionId); };
    window.addEventListener("pagehide", stop);
    return () => {
      window.removeEventListener("pagehide", stop);
      if (v && !v.isConnected) {
        v.pause();
        v.removeAttribute("src");
        v.load();
        stop();
      }
    };
  }, [filePath, projectName, isTranscode, sessionId]);

  useEffect(() => {
    const onFs = () => setFullscreen(document.fullscreenElement === rootRef.current);
    document.addEventListener("fullscreenchange", onFs);
    return () => document.removeEventListener("fullscreenchange", onFs);
  }, []);

  // Rotated 90°/270° video must be sized against the swapped stage axes.
  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setBox({ width: el.clientWidth, height: el.clientHeight }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // A drag seeks as it goes, the way other players do, and holds a playing video still
  // meanwhile: otherwise it plays on from each frame the drag reaches and the picture runs
  // away from the thumb. A transcoded stream waits for the release — each seek there is a
  // new ffmpeg job.
  const scrubTo = useCallback((t: number) => {
    setScrub(t);
    const v = videoRef.current;
    if (isTranscode || !v) return;
    if (!v.paused) { resumeAfterScrubRef.current = true; v.pause(); }
    v.currentTime = clampSeek(t, duration);
  }, [duration, isTranscode]);

  const seekTo = useCallback((t: number) => {
    const v = videoRef.current;
    const clamped = clampSeek(t, duration);
    setScrub(null);
    if (!isTranscode) {
      if (!v) return;
      v.currentTime = clamped;
      // `timeupdate` reports the new position only once the seek has decoded, and until
      // then the thumb went back to where it had been.
      setElapsed(clamped);
      if (resumeAfterScrubRef.current) {
        resumeAfterScrubRef.current = false;
        void v.play().catch(() => {});
      }
      return;
    }
    // Restarting ffmpeg for a sub-second nudge is wasteful.
    if (Math.abs(clamped - (start + (v?.currentTime ?? 0))) < 0.5) return;
    setStart(clamped);
  }, [duration, isTranscode, start]);

  const actions = useMemo<VideoPlayerActions>(() => ({
    togglePlay: () => {
      const v = videoRef.current;
      if (!v) return;
      wantPlayRef.current = v.paused;
      if (v.paused) void v.play().catch(() => {});
      else v.pause();
    },
    seekBy: (d) => seekTo((isTranscode ? start : 0) + (videoRef.current?.currentTime ?? 0) + d),
    toggleFullscreen: () => {
      if (document.fullscreenElement) { void document.exitFullscreen(); return; }
      const root = rootRef.current;
      // iPhone Safari has no element full screen, only the video's own (its native player).
      if (root?.requestFullscreen) void root.requestFullscreen();
      else (videoRef.current as (HTMLVideoElement & { webkitEnterFullscreen?: () => void }) | null)?.webkitEnterFullscreen?.();
    },
    toggleMute: () => setMuted((m) => !m),
    volumeBy: (d) => { setMuted(false); setVolume((v) => Math.min(1, Math.max(0, Math.round((v + d) * 100) / 100))); },
    speedStep: (dir) => setSpeed((s) => {
      const i = SPEED_STEPS.indexOf(s as typeof SPEED_STEPS[number]);
      return SPEED_STEPS[Math.min(SPEED_STEPS.length - 1, Math.max(0, (i === -1 ? 3 : i) + dir))] ?? 1;
    }),
    rotate: (dir) => setTransform((t) => (dir === 1 ? rotateClockwise(t) : rotateCounterClockwise(t))),
  }), [seekTo, isTranscode, start]);

  const onKeyDown = useVideoKeyboardShortcuts(actions);

  const flash = (seconds: number) => {
    setSeekFlash((f) => ({ id: (f?.id ?? 0) + 1, seconds }));
    clearTimeout(flashTimerRef.current);
    flashTimerRef.current = setTimeout(() => setSeekFlash(null), 600);
  };

  // A touch tap is read here, from pointer events: iOS gives `click.detail === 1` for every tap, so
  // neither it nor `dblclick` can tell a double tap. One tap shows or hides the controls (after the
  // double-tap window, so the first half of a double tap does not flicker them), two taps on the
  // left or right third seek 10 s, two in the middle play or pause.
  const onTap = (e: React.PointerEvent<HTMLDivElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const tap: Tap = { t: Date.now(), x: e.clientX, y: e.clientY };
    clearTimeout(singleTapTimerRef.current);
    if (isDoubleTap(lastTapRef.current, tap)) {
      lastTapRef.current = null;
      const seconds = doubleTapSeek(tapZone(e.clientX - rect.left, rect.width));
      if (seconds) { actions.seekBy(seconds); flash(seconds); } else actions.togglePlay();
      return;
    }
    lastTapRef.current = tap;
    singleTapTimerRef.current = setTimeout(() => setControlsShown((s) => !s), DOUBLE_TAP_MS);
  };
  const controlsHidden = touchUi && playing && !controlsShown;
  const pipSupported = canPictureInPicture();
  const fitted = fittedMaxSize(transform, box);

  // Retry re-requests the same position; the nudge makes the URL differ so the element reloads.
  const retry = () => { setError(null); setStart((s) => s + 0.001); };

  return (
    <div
      ref={rootRef}
      data-testid="video-player"
      data-controls={controlsHidden ? "hidden" : "shown"}
      tabIndex={0}
      onKeyDown={onKeyDown}
      className="relative flex flex-col h-full bg-black outline-none focus-visible:ring-1 focus-visible:ring-primary/60"
    >
      <div
        ref={stageRef}
        className="relative flex-1 min-h-0 flex items-center justify-center overflow-hidden touch-manipulation select-none [-webkit-touch-callout:none]"
        // A mouse click on the picture plays or pauses, a double click goes full screen. A tap does
        // neither: iOS reports every tap as `detail` 1, so a double tap played and paused at once.
        // On a touch screen the control bar's buttons do it.
        onPointerDown={(e) => {
          lastPointerRef.current = e.pointerType;
          setTouchUi(e.pointerType !== "mouse");
          pressRef.current = e.pointerType === "mouse" ? null : { x: e.clientX, y: e.clientY, t: Date.now() };
        }}
        onPointerUp={(e) => {
          const press = pressRef.current;
          pressRef.current = null;
          if (!press || e.pointerType === "mouse") return;
          if (Math.hypot(e.clientX - press.x, e.clientY - press.y) > TAP_SLOP_PX || Date.now() - press.t > TAP_MAX_MS) return;
          onTap(e);
        }}
        onPointerCancel={() => { pressRef.current = null; }}
        onClick={(e) => { rootRef.current?.focus(); if (lastPointerRef.current === "mouse" && e.detail === 1) actions.togglePlay(); }}
        onDoubleClick={() => { if (lastPointerRef.current === "mouse") actions.toggleFullscreen(); }}
      >
        <video
          ref={videoRef}
          src={src}
          // A transcode restart resumes by itself; a file opened for viewing waits for Play, as the
          // browser's own player did.
          autoPlay={isTranscode}
          playsInline
          preload={isTranscode ? "auto" : "metadata"}
          style={{ transform: toCssTransform(transform), maxWidth: fitted.maxWidth || undefined, maxHeight: fitted.maxHeight || undefined }}
          onLoadedMetadata={(e) => applyMetadata(e.currentTarget)}
          onPlay={() => setPlaying(true)}
          // The button keeps saying what the release will do, not flicker for the drag.
          onPause={() => { if (!resumeAfterScrubRef.current) setPlaying(false); }}
          onWaiting={() => setWaiting(true)}
          onPlaying={() => setWaiting(false)}
          onCanPlay={() => setWaiting(false)}
          onTimeUpdate={(e) => setElapsed(e.currentTarget.currentTime)}
          onEnded={() => { setPlaying(false); wantPlayRef.current = false; }}
          onError={() => {
            if (!isTranscode) onNativeError?.();
            else setError("Transcoding failed. ffmpeg may have stopped or the file is corrupt.");
          }}
        />
        {seekFlash && (
          <div
            key={seekFlash.id}
            data-testid="video-seek-flash"
            className={`absolute top-1/2 -translate-y-1/2 px-3 py-1.5 rounded-full bg-black/60 text-white text-sm tabular-nums pointer-events-none ${seekFlash.seconds < 0 ? "left-[12%]" : "right-[12%]"}`}
          >
            {seekFlash.seconds < 0 ? "−" : "+"}{Math.abs(seekFlash.seconds)} s
          </div>
        )}
        {/* Fades in only after 300 ms: a seek that decodes sooner would otherwise flash it
            over the picture for a frame or two, on every release and every arrow key. */}
        {waiting && !error && (
          <Loader2 className="absolute size-8 animate-spin text-white/80 pointer-events-none transition-opacity delay-300 starting:opacity-0" />
        )}
        {/* Overlay rather than a replacement tree: the <video> stays mounted so volume,
            mute and speed survive a retry. */}
        {error && (
          <div
            className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-black/85 text-text-secondary p-4 text-center"
            onClick={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
          >
            <p className="text-sm">{error}</p>
            <Button variant="outline" size="sm" className={TEXT_BUTTON} onClick={retry}>Retry</Button>
          </div>
        )}
      </div>

      <VideoPlayerControls
        playing={playing}
        position={position}
        duration={duration}
        volume={volume}
        muted={muted}
        speed={speed}
        transform={transform}
        fullscreen={fullscreen}
        onTogglePlay={actions.togglePlay}
        onScrub={scrubTo}
        onSeek={seekTo}
        onVolume={(v) => { setVolume(v); setMuted(v === 0); }}
        onToggleMute={actions.toggleMute}
        onSpeed={setSpeed}
        onRotate={actions.rotate}
        onFlipH={() => setTransform((t) => ({ ...t, flipH: !t.flipH }))}
        onFlipV={() => setTransform((t) => ({ ...t, flipV: !t.flipV }))}
        onResetTransform={() => setTransform(IDENTITY_TRANSFORM)}
        onToggleFullscreen={actions.toggleFullscreen}
        onPictureInPicture={pipSupported ? () => togglePictureInPicture(videoRef.current) : undefined}
        onDownload={() => downloadFile(projectName, filePath).catch((e) => toast.error(`Download failed: ${(e as Error).message}`))}
        overlay={touchUi}
        hidden={controlsHidden}
      />
    </div>
  );
}
