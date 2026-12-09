import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Loader2, FileWarning, ExternalLink } from "@/lib/icons";
import { useBlobUrl } from "@/hooks/use-blob-url";
import { isPreviewFileChange, previewRawUrl, withTokenQuery } from "@/lib/preview-file-urls";

/**
 * A PDF in the browser's own viewer. A project or outside file is framed from its raw URL, which
 * keeps the scroll across a reload. A report card's file is framed from a blob of its bytes: the
 * card route answers with a `sandbox` CSP, which stops the browser's PDF viewer.
 */
export function PdfPreview({ filePath, projectName, cardFileId }: { filePath: string; projectName?: string; cardFileId?: string }) {
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState(false);
  // A card's PDF only; with no `cardFileId` the hook fetches nothing.
  const card = useBlobUrl(cardFileId ? filePath : "", "", cardFileId ? "application/pdf" : undefined, 0, cardFileId);

  // Build stable direct URL (no blob) so reload() preserves scroll
  const directSrc = useMemo(() => (cardFileId ? null : withTokenQuery(previewRawUrl({ filePath, projectName }))), [filePath, projectName, cardFileId]);
  const iframeSrc = cardFileId ? card.blobUrl : directSrc;

  // Auto-reload on file change — reload() preserves browser PDF viewer scroll
  useEffect(() => {
    const handler = (e: Event) => {
      if (!isPreviewFileChange({ filePath, projectName, cardFileId }, (e as CustomEvent).detail)) return;
      try {
        iframeRef.current?.contentWindow?.location.reload();
      } catch { /* cross-origin fallback — shouldn't happen for same-origin */ }
    };
    window.addEventListener("file:changed", handler);
    return () => window.removeEventListener("file:changed", handler);
  }, [filePath, projectName, cardFileId]);

  const openInNewTab = useCallback(() => { if (iframeSrc) window.open(iframeSrc, "_blank"); }, [iframeSrc]);

  if (error || (cardFileId && card.error)) {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-3 text-text-secondary">
        <FileWarning className="size-10 text-text-subtle" />
        <p className="text-sm">Failed to load PDF.</p>
      </div>
    );
  }
  return (
    <div className="flex flex-col h-full">
      {!loaded && (
        <div className="flex items-center justify-center h-full"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>
      )}
      <div className={`flex flex-col h-full ${loaded ? "" : "hidden"}`}>
        <div className="flex items-center justify-between px-3 py-1.5 border-b border-border bg-background shrink-0">
          <span className="text-xs text-text-secondary truncate">{filePath}</span>
          <button onClick={openInNewTab} className="flex items-center gap-1 text-xs text-text-secondary hover:text-text-primary transition-colors">
            <ExternalLink className="size-3" /> Open in new tab
          </button>
        </div>
        {iframeSrc && <iframe
          ref={iframeRef}
          src={iframeSrc}
          title={filePath}
          className="flex-1 w-full border-none"
          onLoad={() => setLoaded(true)}
          onError={() => setError(true)}
        />}
      </div>
    </div>
  );
}
