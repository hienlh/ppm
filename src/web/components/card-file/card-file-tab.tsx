/**
 * A card's file, read-only: the tab "Open" on a report card's file opens. It reads one registered
 * copy by id (`/api/card-files/<id>/info` and the bytes route) and shows it the way its kind allows:
 * a picture, a video, Markdown (drawn inert by `card-file-markdown.tsx`: no path lookups, no editor
 * navigation, no HTML), or other text as it is.
 * A PDF opens in the browser's own viewer in a new tab, and what cannot be shown here (a workbook,
 * a document, anything large or binary) is Download only. Nothing here can change the file.
 */
import { useEffect, useState } from "react";
import { Download, ExternalLink, Loader2 } from "@/lib/icons";
import { api } from "@/lib/api-client";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { CardFileMarkdown } from "./card-file-markdown";
import { cardFileUrl } from "@/components/assistant/cards/card-file-url";
import { cardFileView, isViewableInPpm } from "@/lib/card-file-view";
import { formatFileSize, type CardFile } from "../../../shared/card-files";

type Loaded = { file: CardFile; text: string | null };
type State = { status: "loading" } | { status: "error"; message: string } | ({ status: "ready" } & Loaded);

const BUTTON = cn(TEXT_BUTTON, "inline-flex items-center border border-border bg-panel-2 text-text can-hover:hover:bg-surface-hover");

export function CardFileTab({ metadata }: { metadata?: Record<string, unknown> }) {
  const id = typeof metadata?.fileId === "string" ? metadata.fileId : null;
  const [state, setState] = useState<State>({ status: "loading" });
  useEffect(() => {
    if (!id) { setState({ status: "error", message: "This file could not be found." }); return; }
    let live = true;
    setState({ status: "loading" });
    (async () => {
      try {
        const { file } = await api.get<{ file: CardFile }>(`/api/card-files/${encodeURIComponent(id)}/info`);
        const view = cardFileView(file);
        let text: string | null = null;
        if (view.mode === "markdown" || view.mode === "code") {
          const response = await fetch(cardFileUrl(id));
          if (!response.ok) throw new Error("This file is no longer kept (files stay 30 days)");
          text = await response.text();
        }
        if (live) setState({ status: "ready", file, text });
      } catch (error) {
        if (live) setState({ status: "error", message: error instanceof Error ? error.message : "This file could not be opened" });
      }
    })();
    return () => { live = false; };
  }, [id]);

  if (state.status === "loading") return <div className="grid h-full place-content-center"><Loader2 className="size-5 animate-spin text-text-secondary" /></div>;
  if (state.status === "error") return <div className="grid h-full place-content-center p-6 text-center text-sm text-text-secondary" role="alert">{state.message}</div>;
  const { file, text } = state;
  const view = cardFileView(file);
  return (
    <section className="flex h-full min-h-0 flex-col bg-bg" data-card-file-viewer={file.id}>
      <header className="flex shrink-0 items-center gap-2 border-b border-border-soft px-4 py-2.5">
        <div className="min-w-0 flex-1">
          <h1 className="truncate text-sm font-semibold" title={file.name}>{file.name}</h1>
          <p className="text-[11.5px] text-text-secondary">{formatFileSize(file.size)} · read only</p>
        </div>
        {view.mode === "pdf" && <a className={BUTTON} href={cardFileUrl(file.id)} target="_blank" rel="noopener noreferrer"><ExternalLink className="size-3.5" />Open in browser</a>}
        <a className={BUTTON} href={cardFileUrl(file.id, { download: true })} download={file.name} data-card-file-viewer-download=""><Download className="size-3.5" />Download</a>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-4" data-card-file-viewer-body="">
        {view.mode === "image" && <img src={cardFileUrl(file.id)} alt={file.name} className="mx-auto max-h-full max-w-full object-contain" />}
        {view.mode === "video" && <video src={cardFileUrl(file.id)} controls className="mx-auto max-h-full max-w-full" />}
        {view.mode === "markdown" && text !== null && <div className="card-markdown mx-auto max-w-[80ch] break-words text-sm text-text"><CardFileMarkdown content={text} /></div>}
        {view.mode === "code" && text !== null && <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-text" data-card-file-text="">{text}</pre>}
        {!isViewableInPpm(view.mode) && <p className="py-10 text-center text-sm text-text-secondary">{view.tooLarge ? "This file is too large to read here." : "This kind of file cannot be shown here."} Download it to open it.</p>}
        {view.mode === "pdf" && <p className="py-10 text-center text-sm text-text-secondary">A PDF opens in your browser's own viewer.</p>}
      </div>
    </section>
  );
}
