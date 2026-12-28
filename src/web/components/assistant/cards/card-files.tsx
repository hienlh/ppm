import { useRef } from "react";
import { AppWindow, Download, File, FileText, Image, Music, Play, Table } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { formatFileSize, type CardFile } from "../../../../shared/card-files";
import { cardFileView } from "@/lib/card-file-view";
import { cardAudioPlan, cardVideoInline, nextAudioId } from "@/lib/card-file-media";
import { cardFileUrl } from "./card-file-url";
import { openCardFile } from "./open-card-file";
import { CardAudioPlayer, type CardAudioHandle } from "./card-audio-player";
import { claimPlayback, releasePlayback } from "./card-media-exclusive";

/**
 * The files a manager put on a report card (`payload.files`): one row each with its name, size,
 * its view button and Download. The view button (always "Open") opens the file in PPM's ordinary
 * editor tab (`openCardFile`, the same tab a Telegram card's link opens): the file itself while it
 * is still there, else PPM's copy, with the editor's own viewers and its Code / Preview switch.
 * Which files offer it is `cardFileView` (`lib/card-file-view.ts`): anything the editor can show
 * (pictures, video, PDF, workbooks, documents, Markdown, text, HTML); a binary or a file too large
 * to load is Download only. On a desktop the window button beside Open opens the same tab in a floating
 * window, so the cards and other chats stay in view while it is read. A small picture also shows a thumbnail on the card; a video plays right
 * on the card; an audio file (`lib/card-file-media.ts`) gets a player with a seek bar and its length,
 * and a card with several clips plays them one after another (one at a time, see
 * `card-media-exclusive.ts`), so they can be compared.
 *
 * Every byte comes from `/api/card-files/<id>` behind the login. `<img>`, `<video>` and a download
 * link cannot send the token as a header, so it rides in the query string on that one route,
 * which names an id PPM made, never a path. Download is answered as an attachment
 * (`?download=1`), so a browser that ignores `download` still never opens an HTML file as a page.
 */
export function CardFiles({ files }: { files?: CardFile[] }) {
  const players = useRef(new Map<string, CardAudioHandle>());
  if (!files?.length) return null;
  const playNext = (id: string) => {
    const next = nextAudioId(files, id);
    if (next) players.current.get(next)?.play();
  };
  return (
    <ul className="space-y-1.5" data-card-files>
      {files.map((file) => (
        <CardFileRow
          key={file.id}
          file={file}
          onEnded={() => playNext(file.id)}
          audioHandle={(h) => { if (h) players.current.set(file.id, h); else players.current.delete(file.id); }}
        />
      ))}
    </ul>
  );
}

const KIND_ICON = { image: Image, video: Play, audio: Music, pdf: FileText, other: File } as const;
/** Pictures this small show a thumbnail on the card; larger ones wait for Open. */
const THUMBNAIL_BYTES = 8 * 1024 * 1024;

interface RowProps {
  file: CardFile;
  onEnded: () => void;
  audioHandle: (h: CardAudioHandle | null) => void;
}

function CardFileRow({ file, onEnded, audioHandle }: RowProps) {
  const open = (inWindow = false) => void openCardFile({ id: file.id, inWindow });
  const view = cardFileView(file);
  const audio = cardAudioPlan(file);
  const Icon = audio.play ? Music : view.mode === "sheet" ? Table : view.mode === "markdown" || view.mode === "code" || view.mode === "document" ? FileText : KIND_ICON[file.kind];
  const thumbnail = file.kind === "image" && file.size <= THUMBNAIL_BYTES;
  const tooLarge = view.tooLarge || (!audio.play && audio.tooLarge);
  // An audio file is not something the editor can open: the player is its view.
  const canOpen = view.mode !== "none" && !audio.play;
  return (
    <li className="overflow-hidden rounded-xl border border-border-soft bg-panel-2" data-card-file={audio.play ? "audio" : file.kind}>
      <div className="flex min-w-0 items-center gap-2.5 py-2 pl-2.5 pr-2">
        <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-lg bg-surface-hover text-text-secondary"><Icon className="size-[15px]" /></span>
        <div className="min-w-0 flex-1">
          <div className="truncate text-[13px] font-medium text-text-primary" title={file.name}>{file.name}</div>
          <div className="text-[11px] text-text-secondary">{formatFileSize(file.size)}{tooLarge ? " · too large to read here" : ""}</div>
        </div>
        {canOpen && (
          <Button variant="outline" size="sm" className={TEXT_BUTTON} onClick={() => open()} data-card-file-open>
            {file.kind === "video" && <Play className="size-3.5" />}Open
          </Button>
        )}
        {/* The window layer exists from `md` up; a phone opens the tab. A text button, not a bare icon: the icon
            alone was too unclear to keep on the card. */}
        {canOpen && (
          <Button variant="outline" size="sm" className={cn(TEXT_BUTTON, "max-md:hidden")} onClick={() => open(true)}
            aria-label={`Open ${file.name} in a window`} data-card-file-window>
            <AppWindow className="size-3.5" />Open in a window
          </Button>
        )}
        {/* Below `md` Download is an icon (its name stays for screen readers): the small icon button's 22px. */}
        <Button asChild variant="outline" size="sm" className={cn(TEXT_BUTTON, "max-md:h-[22px] max-md:min-w-[22px] max-md:justify-center max-md:px-0")}>
          <a href={cardFileUrl(file.id, { download: true })} download={file.name} aria-label={`Download ${file.name}`} data-card-file-download>
            <Download className="size-3.5" /><span className="max-md:sr-only">Download</span>
          </a>
        </Button>
      </div>
      {thumbnail && (
        <button type="button" className="block w-full border-t border-border-soft bg-background" onClick={() => open()} aria-label={`Open ${file.name}`}>
          <img src={cardFileUrl(file.id)} alt={file.name} loading="lazy" className="max-h-56 w-full object-contain" />
        </button>
      )}
      {cardVideoInline(file) && <CardInlineVideo id={file.id} name={file.name} />}
      {audio.play && <CardAudioPlayer id={file.id} name={file.name} size={file.size} onEnded={onEnded} handleRef={audioHandle} />}
    </li>
  );
}

/**
 * The video on the card itself. It streams from the bytes route (which answers Range, so seeking
 * does not download the file), reads only its header until played, and pauses whatever else was
 * playing when it starts. `#t=0.001` makes a phone browser draw the first frame as the poster.
 */
function CardInlineVideo({ id, name }: { id: string; name: string }) {
  return (
    <video
      src={`${cardFileUrl(id)}#t=0.001`}
      controls
      playsInline
      preload="metadata"
      aria-label={name}
      className="block max-h-64 w-full border-t border-border-soft bg-black object-contain"
      onPlay={(e) => claimPlayback(e.currentTarget)}
      ref={(el) => (el ? () => releasePlayback(el) : undefined)}
      data-card-video={id}
    />
  );
}
