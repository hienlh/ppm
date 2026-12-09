import { useEffect, useRef, useState } from "react";
import { NativeVideo } from "@/components/media/native-video";
import { QualityToggle } from "@/components/media/quality-toggle";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { readVideoQuality, writeVideoQuality } from "@/lib/video-quality-pref";
import { cardFileUrl } from "./card-file-url";
import type { CardFile, CardFileSmoothState, VideoQuality } from "../../../../shared/card-files";

/**
 * A card's video in its tab (`card-file-tab.tsx`): the browser's own player streaming
 * `/api/card-files/<id>` with Range, and the Original / Smooth choice once the smooth copy exists.
 * The choice is remembered per device (a phone starts on Smooth, a desktop on Original), and a
 * switch of copy carries on from where the playing one was.
 */
export function CardFileVideo({ file, smooth }: { file: CardFile; smooth: CardFileSmoothState }) {
  const isMobile = useIsMobile();
  const [quality, setQuality] = useState<VideoQuality>(() => readVideoQuality(isMobile));
  const progress = useRef({ time: 0, playing: false });
  const [resume, setResume] = useState<{ at: number; play: boolean } | null>(null);

  // The copy that plays: Smooth only once it exists; until then the original.
  const playing: VideoQuality = quality === "smooth" && smooth === "ready" ? "smooth" : "original";
  // When the smooth copy becomes ready while this device wants it, it takes over where the original was.
  const lastPlaying = useRef<VideoQuality>(playing);
  useEffect(() => {
    if (lastPlaying.current !== playing) {
      lastPlaying.current = playing;
      setResume({ at: progress.current.time, play: progress.current.playing });
    }
  }, [playing]);

  const pick = (q: VideoQuality) => {
    writeVideoQuality(q);
    setResume({ at: progress.current.time, play: progress.current.playing });
    setQuality(q);
  };

  return (
    <div className="flex h-full min-h-0 flex-col bg-black/90">
      {smooth !== "none" && (
        <div className="flex shrink-0 items-center justify-end gap-2 px-3 py-1.5">
          <span className="text-xs text-white/70">{playing === "smooth" ? "Smooth copy, about 4 Mbit/s" : "Original"}</span>
          <QualityToggle value={quality} onChange={pick} smoothPending={smooth === "pending"} />
        </div>
      )}
      <div className="flex min-h-0 flex-1 items-center justify-center">
        <NativeVideo
          src={cardFileUrl(file.id, { smooth: playing === "smooth" })}
          autoPlay={resume ? resume.play : true}
          startAt={resume?.at}
          onProgress={(time, isPlaying) => { progress.current = { time, playing: isPlaying }; }}
          label={file.name}
        />
      </div>
    </div>
  );
}
