import { lazy, Suspense, useEffect, useState } from "react";
import { api } from "@/lib/api-client";
import { cardFileView } from "@/lib/card-file-view";
import { Download, Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { usePanelStore } from "@/stores/panel-store";
import { cardFileUrl } from "./card-file-url";
import { formatFileSize, type CardFile, type CardFileSmoothState } from "../../../../shared/card-files";

const ImagePreview = lazy(() => import("@/components/editor/image-preview").then((m) => ({ default: m.ImagePreview })));
const PdfPreview = lazy(() => import("@/components/editor/pdf-preview").then((m) => ({ default: m.PdfPreview })));
const DocxPreview = lazy(() => import("@/components/editor/docx-preview").then((m) => ({ default: m.DocxPreview })));
const XlsxPreview = lazy(() => import("@/components/editor/xlsx-preview").then((m) => ({ default: m.XlsxPreview })));
const CardFileText = lazy(() => import("./card-file-text").then((m) => ({ default: m.CardFileText })));
const CardFileVideo = lazy(() => import("./card-file-video").then((m) => ({ default: m.CardFileVideo })));

/**
 * A file from a report card in a tab (`type: "card-file"`, opened by `openCardFile`), or in a
 * floating window on a desktop. It is shown by the editor's own viewers, reading PPM's copy through
 * `/api/card-files/<id>` (`preview-file-urls.ts`) rather than a project path: a picture, a PDF, a
 * workbook (`xlsx-preview.tsx`), a .docx, Markdown, a CSV table or code (`card-file-text.tsx`), and
 * a video with its Original / Smooth choice (`card-file-video.tsx`). Which one is `cardFileView`.
 *
 * The header keeps the file's name and size and Download, a plain link the server answers as an
 * attachment. Only files a report copied can be opened, so the card's allowed-folder and secret
 * checks already applied; a file pruned after 30 days says so.
 */
export function CardFileTab({ metadata, tabId }: { metadata?: Record<string, unknown>; tabId?: string }) {
  const id = typeof metadata?.cardFileId === "string" ? metadata.cardFileId : "";
  const [file, setFile] = useState<CardFile | null>(null);
  const [smooth, setSmooth] = useState<CardFileSmoothState>("none");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setFile(null);
    setError(null);
    setSmooth("none");
    if (!id) { setError("This file could not be opened"); return; }
    let live = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    // While a video's smooth copy is being made, ask again every few seconds.
    const load = (first: boolean) => api.get<{ file: CardFile; smooth?: CardFileSmoothState }>(`/api/card-files/${encodeURIComponent(id)}/info`)
      .then((res) => {
        if (!live) return;
        if (first) setFile(res.file);
        const state = res.smooth ?? "none";
        setSmooth(state);
        if (state === "pending") timer = setTimeout(() => load(false), 5000);
      })
      .catch((e: Error) => { if (live && first) setError(e.message || "This file could not be opened"); });
    void load(true);
    return () => { live = false; if (timer) clearTimeout(timer); };
  }, [id]);

  // A tab opened from an address knows only the id: it takes the file's name once it is known.
  useEffect(() => {
    if (!file || !tabId) return;
    const tab = usePanelStore.getState().getPanelForTab(tabId)?.tabs.find((t) => t.id === tabId);
    if (tab && tab.title !== file.name) usePanelStore.getState().updateTab(tabId, { title: file.name });
  }, [file, tabId]);

  const view = file ? cardFileView(file) : null;
  return (
    <div className="flex h-full min-h-0 w-full flex-col bg-background" data-card-file-tab={view?.mode ?? (error ? "error" : "loading")}>
      <header className="flex min-w-0 shrink-0 items-center gap-2 border-b border-border px-3 py-1.5">
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-medium text-text-primary" title={file?.name}>{file?.name ?? "Loading…"}</div>
          {file && <div className="text-xs text-text-subtle">{formatFileSize(file.size)} · as the manager attached it</div>}
        </div>
        {file && (
          <Button asChild variant="outline" size="sm" className={TEXT_BUTTON}>
            <a href={cardFileUrl(file.id, { download: true })} download={file.name} data-card-file-download>
              <Download className="size-3.5" /><span className="max-md:sr-only">Download</span>
            </a>
          </Button>
        )}
      </header>
      <div className="min-h-0 flex-1 overflow-hidden">
        {error && <p className="px-4 py-8 text-center text-sm text-text-secondary" role="alert">{error}</p>}
        {!error && !file && <Spinner />}
        {file && view && (
          <Suspense fallback={<Spinner />}>
            <CardFileBody file={file} mode={view.mode} tooLarge={view.tooLarge} smooth={smooth} />
          </Suspense>
        )}
      </div>
    </div>
  );
}

function CardFileBody({ file, mode, tooLarge, smooth }: { file: CardFile; mode: string; tooLarge?: boolean; smooth: CardFileSmoothState }) {
  switch (mode) {
    case "image": return <ImagePreview filePath={file.name} cardFileId={file.id} />;
    case "pdf": return <PdfPreview filePath={file.name} cardFileId={file.id} />;
    case "sheet": return <XlsxPreview filePath={file.name} cardFileId={file.id} />;
    case "document": return <DocxPreview filePath={file.name} cardFileId={file.id} />;
    case "video": return <CardFileVideo file={file} smooth={smooth} />;
    case "markdown":
    case "code": return <CardFileText file={file} />;
    default:
      return (
        <div className="px-6 py-10 text-center text-sm text-text-secondary" data-card-file-no-preview>
          <p>{tooLarge ? "This file is too large to read here." : "This file has no preview in PPM."}</p>
          <p className="mt-1 text-text-subtle">Use Download to save it.</p>
        </div>
      );
  }
}

function Spinner() {
  return <div className="flex justify-center py-8"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>;
}
