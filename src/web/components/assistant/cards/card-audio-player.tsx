import { useCallback, useEffect, useImperativeHandle, useRef, useState, type Ref } from "react";
import { Loader2, Pause, Play } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { CARD_AUDIO_EAGER_MAX_BYTES, formatClock, sniffAudioMime } from "@/lib/card-file-media";
import { cardFileUrl } from "./card-file-url";
import { claimPlayback, releasePlayback } from "./card-media-exclusive";

/** What a card hands the audio row so the list can start the next clip when this one ends. */
export interface CardAudioHandle {
  play(): void;
}

interface Props {
  id: string;
  name: string;
  size: number;
  /** Called when the clip plays to its end; the list starts the next one. */
  onEnded?: () => void;
  handleRef?: Ref<CardAudioHandle>;
}

type Source = { state: "idle" } | { state: "loading" } | { state: "ready"; url: string } | { state: "failed" };

/**
 * A compact player for one audio file on a card: play/pause, a seek bar, and the position and length.
 *
 * The bytes are fetched once and played from a blob URL typed from the file's own first bytes. The
 * card route answers audio as a download (`application/octet-stream`, attachment), which a phone's
 * `<audio src>` may refuse; a blob with the right type plays everywhere, and it seeks without the
 * server. Small files are fetched when the card shows (their length is then known up front); larger
 * ones on the first tap. Controls take the sizes of rule 3: 24px (22px phone) buttons, no hit area
 * beyond what is drawn.
 */
export function CardAudioPlayer({ id, name, size, onEnded, handleRef }: Props) {
  const audio = useRef<HTMLAudioElement>(null);
  const [source, setSource] = useState<Source>({ state: "idle" });
  const [playing, setPlaying] = useState(false);
  const [time, setTime] = useState(0);
  const [length, setLength] = useState(NaN);
  const wantPlay = useRef(false);
  const started = useRef(false);

  const load = useCallback(() => {
    if (started.current) return;
    started.current = true;
    setSource({ state: "loading" });
    fetch(cardFileUrl(id))
      .then(async (res) => {
        if (!res.ok) throw new Error(String(res.status));
        const buf = await res.arrayBuffer();
        const mime = sniffAudioMime(new Uint8Array(buf, 0, Math.min(buf.byteLength, 16)));
        if (!mime) throw new Error("not audio");
        setSource({ state: "ready", url: URL.createObjectURL(new Blob([buf], { type: mime })) });
      })
      .catch(() => setSource({ state: "failed" }));
  }, [id]);

  useEffect(() => { if (size <= CARD_AUDIO_EAGER_MAX_BYTES) load(); }, [size, load]);
  useEffect(() => () => { if (source.state === "ready") URL.revokeObjectURL(source.url); }, [source]);
  useEffect(() => { const el = audio.current; return () => { if (el) releasePlayback(el); }; }, []);

  // A tap before the bytes arrive plays as soon as they do.
  useEffect(() => {
    if (source.state === "ready" && wantPlay.current) { wantPlay.current = false; void audio.current?.play().catch(() => {}); }
  }, [source]);

  const toggle = useCallback(() => {
    const el = audio.current;
    if (source.state !== "ready" || !el) { wantPlay.current = true; load(); return; }
    if (el.paused) void el.play().catch(() => {}); else el.pause();
  }, [source, load]);

  useImperativeHandle(handleRef, () => ({ play: () => { if (!playing) toggle(); } }), [playing, toggle]);

  const failed = source.state === "failed";
  const busy = source.state === "loading";
  const seekable = Number.isFinite(length) && length > 0;
  return (
    <div className="flex min-w-0 items-center gap-2 border-t border-border-soft px-2.5 py-1.5" data-card-audio={id}>
      <button
        type="button"
        onClick={toggle}
        disabled={failed}
        aria-label={`${playing ? "Pause" : "Play"} ${name}`}
        className="grid h-6 min-w-[26px] shrink-0 place-items-center rounded-full bg-surface-hover text-text-primary hover:bg-surface-elevated disabled:opacity-50 max-md:h-[22px] max-md:min-w-[22px]"
        data-card-audio-toggle
      >
        {busy ? <Loader2 className="size-3.5 animate-spin" /> : playing ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
      </button>
      <input
        type="range"
        min={0}
        max={seekable ? length : 1}
        step="any"
        value={seekable ? Math.min(time, length) : 0}
        disabled={!seekable}
        aria-label={`Seek in ${name}`}
        onChange={(e) => { const el = audio.current; if (el) { el.currentTime = Number(e.target.value); setTime(el.currentTime); } }}
        className={cn("h-4 min-w-0 flex-1 accent-primary", !seekable && "opacity-50")}
        data-card-audio-seek
      />
      <span className="shrink-0 text-[11px] tabular-nums text-text-secondary" data-card-audio-time>
        {failed ? "Cannot play" : source.state === "idle" && size > CARD_AUDIO_EAGER_MAX_BYTES ? "Tap to play" : `${formatClock(time)} / ${formatClock(length)}`}
      </span>
      {source.state === "ready" && (
        <audio
          ref={audio}
          src={source.url}
          preload="metadata"
          className="hidden"
          onLoadedMetadata={(e) => setLength(e.currentTarget.duration)}
          onDurationChange={(e) => setLength(e.currentTarget.duration)}
          onTimeUpdate={(e) => setTime(e.currentTarget.currentTime)}
          onPlay={(e) => { claimPlayback(e.currentTarget); setPlaying(true); }}
          onPause={() => setPlaying(false)}
          onEnded={() => { setPlaying(false); setTime(0); onEnded?.(); }}
          onError={() => setSource({ state: "failed" })}
        />
      )}
    </div>
  );
}
