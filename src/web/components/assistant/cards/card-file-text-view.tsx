import { useEffect, useState } from "react";
import { getAuthToken } from "@/lib/api-client";
import { Loader2 } from "@/lib/icons";
import { MarkdownRenderer } from "@/components/shared/markdown-renderer";
import { CARD_TEXT_FORMAT_MAX_BYTES, decodeCardText, fencedCode, type CardFileView } from "@/lib/card-file-view";
import type { CardFile } from "../../../../shared/card-files";

/**
 * A text file on a report card, read in PPM rather than downloaded (`card-file-viewer.tsx`
 * mounts it, lazily, so the Markdown renderer stays out of the app's first download).
 *
 * The bytes come from the same `/api/card-files/<id>` route as every other card file, behind
 * PPM's login (the token goes as a header: only `<img>` and `<video>` need it in the URL). The
 * route serves them as `application/octet-stream`, so they are only ever text in this page, never
 * a document of their own. A manager AI wrote them, so Markdown renders in the card mode the
 * Assistant's cards use: HTML in it is shown as text, nothing is loaded on its own (no image,
 * local or remote), and a link leaves in a new tab. Code is one fenced block through the same
 * renderer, coloured by shiki like a code block in chat. A file over
 * {@link CARD_TEXT_FORMAT_MAX_BYTES}, Markdown or code, is shown plain: formatting it would hold
 * the page up.
 */
export function CardFileTextView({ file, view }: { file: CardFile; view: CardFileView }) {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setText(null);
    setError(null);
    const abort = new AbortController();
    const token = getAuthToken();
    fetch(`/api/card-files/${encodeURIComponent(file.id)}`, { signal: abort.signal, headers: token ? { Authorization: `Bearer ${token}` } : {} })
      .then((r) => { if (!r.ok) throw new Error(String(r.status)); return r.arrayBuffer(); })
      .then((buf) => {
        const decoded = decodeCardText(new Uint8Array(buf));
        if (decoded === null) setError("This file is not text, so it has no preview. Use Download to save it.");
        else setText(decoded);
      })
      .catch(() => { if (!abort.signal.aborted) setError("This file could not be loaded"); });
    return () => abort.abort();
  }, [file.id]);

  if (error) return <p className="px-4 py-8 text-center text-sm text-text-secondary" role="alert">{error}</p>;
  if (text === null) return <div className="flex justify-center py-8"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>;
  if (!text.trim()) return <p className="px-4 py-8 text-center text-sm text-text-secondary" data-card-file-text="empty">This file is empty.</p>;
  if (file.size > CARD_TEXT_FORMAT_MAX_BYTES) {
    return (
      <div className="px-4 py-4 md:px-6" data-card-file-text="plain">
        <p className="mb-3 text-xs text-text-subtle">Shown as plain text: this file is too large to format.</p>
        <pre className="min-w-0 whitespace-pre-wrap break-words font-mono text-xs text-text-primary">{text}</pre>
      </div>
    );
  }
  if (view.mode === "markdown") {
    return (
      <article className="mx-auto w-full max-w-3xl px-4 py-4 md:px-6 md:py-6" data-card-file-text="markdown">
        <MarkdownRenderer content={text} card />
      </article>
    );
  }
  return (
    <div className="mx-auto w-full max-w-5xl px-2 py-2 md:px-4 md:py-4" data-card-file-text="code">
      <MarkdownRenderer content={fencedCode(text, view.lang)} card />
    </div>
  );
}
