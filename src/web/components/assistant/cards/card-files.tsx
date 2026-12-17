import { Download, File, FileText, Image, Play, Table } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { formatFileSize, type CardFile } from "../../../../shared/card-files";
import { cardFileView } from "@/lib/card-file-view";
import { cardFileUrl } from "./card-file-url";
import { openCardFile } from "./open-card-file";

/**
 * The files a manager put on a report card (`payload.files`): one row each with its name, size,
 * its view button and Download. The view button (always "Open") opens the file in PPM's ordinary
 * editor tab (`openCardFile`, the same tab a Telegram card's link opens): the file itself while it
 * is still there, else PPM's copy, with the editor's own viewers and its Code / Preview switch.
 * Which files offer it is `cardFileView` (`lib/card-file-view.ts`): anything the editor can show
 * (pictures, video, PDF, workbooks, documents, Markdown, text, HTML); a binary or a file too large
 * to load is Download only. A small picture also shows a thumbnail on the card.
 *
 * Every byte comes from `/api/card-files/<id>` behind the login. `<img>`, `<video>` and a download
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

const KIND_ICON = { image: Image, video: Play, pdf: FileText, other: File } as const;
/** Pictures this small show a thumbnail on the card; larger ones wait for Open. */
const THUMBNAIL_BYTES = 8 * 1024 * 1024;

function CardFileRow({ file }: { file: CardFile }) {
  const open = () => void openCardFile({ id: file.id });
  const view = cardFileView(file);
  const Icon = view.mode === "sheet" ? Table : view.mode === "markdown" || view.mode === "code" || view.mode === "document" ? FileText : KIND_ICON[file.kind];
  const thumbnail = file.kind === "image" && file.size <= THUMBNAIL_BYTES;
  return (
    <li className="overflow-hidden rounded-xl border border-border-soft bg-panel-2" data-card-file={file.kind}>
      <div className="flex min-w-0 items-center gap-2.5 py-2 pl-2.5 pr-2">
        <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-lg bg-surface-hover text-text-secondary"><Icon className="size-[15px]" /></span>
        <div className="min-w-0 flex-1">
          <div className="truncate text-[13px] font-medium text-text-primary" title={file.name}>{file.name}</div>
          <div className="text-[11px] text-text-secondary">{formatFileSize(file.size)}{view.tooLarge ? " · too large to read here" : ""}</div>
        </div>
        {view.mode !== "none" && (
          <Button variant="outline" size="sm" className={TEXT_BUTTON} onClick={() => open()} data-card-file-open>
            {file.kind === "video" && <Play className="size-3.5" />}Open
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
    </li>
  );
}
