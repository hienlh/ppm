import { AppWindow, Download, File, FileText, Image, Music, Play, Table } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { formatFileSize, type CardFile } from "../../../../shared/card-files";
import { cardFileOpenLabel, cardFileView } from "@/lib/card-file-view";
import { cardFileUrl } from "./card-file-url";
import { openCardFile } from "./open-card-file";

/**
 * The files a manager put on a report card (`payload.files`): one row each with its name, size,
 * its view button and Download. The view button (Read, Play, View, Open) opens the file in an
 * ordinary editor tab (`openCardFile`, the same tab a Telegram card's link opens): the file itself
 * while it is still there, else PPM's copy. On a desktop the window button beside it opens that tab
 * in a floating window, so the cards and other chats stay in view while it is read. Which files
 * offer a view is `cardFileView` (`lib/card-file-view.ts`). A small picture also shows a thumbnail
 * on the card, and an audio file a player, so a clip is heard without leaving the card.
 *
 * Every byte comes from `/api/card-files/<id>` behind the login. `<img>`, `<video>`, `<audio>` and a download
 * link cannot send the token as a header, so it rides in the query string on that one route,
 * which names an id PPM made, never a path. Download is answered as an attachment
 * (`?download=1`), so a browser that ignores `download` still never opens an HTML file as a page.
 */
export function CardFiles({ files }: { files?: CardFile[] }) {
  if (!files?.length) return null;
  return (
    <ul className="space-y-1.5" data-card-files>
      {files.map((file) => <CardFileRow key={file.id} file={file} />)}
    </ul>
  );
}

const KIND_ICON = { image: Image, video: Play, audio: Music, pdf: FileText, other: File } as const;
/** Pictures this small show a thumbnail on the card; larger ones wait for Open. */
const THUMBNAIL_BYTES = 8 * 1024 * 1024;

function CardFileRow({ file }: { file: CardFile }) {
  const open = (inWindow = false) => void openCardFile({ id: file.id, inWindow });
  const view = cardFileView(file);
  const Icon = view.mode === "sheet" ? Table : view.mode === "markdown" || view.mode === "code" || view.mode === "document" ? FileText : KIND_ICON[file.kind];
  const thumbnail = file.kind === "image" && file.size <= THUMBNAIL_BYTES;
  const openLabel = cardFileOpenLabel(view.mode);
  return (
    <li className="overflow-hidden rounded-md border border-border bg-panel-2" data-card-file={file.kind}>
      <div className="flex min-w-0 items-center gap-2 px-2.5 py-1.5">
        <Icon className="size-4 shrink-0 text-text-secondary" />
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm text-text-primary" title={file.name}>{file.name}</div>
          <div className="text-xs text-text-subtle">{formatFileSize(file.size)}{view.tooLarge ? " · too large to read here" : ""}</div>
        </div>
        {view.mode !== "none" && (
          <Button variant="outline" size="sm" className={TEXT_BUTTON} onClick={() => open()} data-card-file-open>
            {file.kind === "video" && <Play className="size-3.5" />}{openLabel}
          </Button>
        )}
        {/* The window layer exists from `md` up; a phone opens the tab. */}
        {view.mode !== "none" && (
          <Button variant="outline" size="icon-xs" className="max-md:hidden" onClick={() => open(true)}
            aria-label={`Open ${file.name} in a window`} title="Open in a window" data-card-file-window>
            <AppWindow className="size-3.5" />
          </Button>
        )}
        <Button asChild variant="outline" size="sm" className={TEXT_BUTTON}>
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
      {file.kind === "audio" && (
        <div className="border-t border-border-soft bg-background px-2.5 py-2">
          {/* `metadata`: the length shows at once, the clip itself loads only when played. */}
          <audio src={cardFileUrl(file.id)} controls preload="metadata" aria-label={`Play ${file.name}`} className="block w-full" data-card-file-audio />
        </div>
      )}
    </li>
  );
}
