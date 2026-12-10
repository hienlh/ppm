import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import { getAuthToken } from "@/lib/api-client";
import { Loader2 } from "@/lib/icons";
import { CARD_TEXT_FORMAT_MAX_BYTES, cardFileView, decodeCardText } from "@/lib/card-file-view";
import type { CardFile } from "../../../../shared/card-files";

const CodeEditor = lazy(() => import("@/components/editor/code-editor").then((m) => ({ default: m.CodeEditor })));

/**
 * A text file on a report card in its tab, shown by the editor itself (`code-editor.tsx`) with the
 * text in hand (`inlineContent`), so it is read-only and touches no project: Markdown in the
 * editor's preview, a CSV as the editor's table, code and any other text in Monaco. The name gives
 * the language. The Markdown renders in the cards' mode (`untrustedContent`): a manager AI wrote it.
 *
 * The bytes come from `/api/card-files/<id>` behind the login, as `octet-stream`, and are shown
 * only if they decode as text (`decodeCardText`). Markdown over {@link CARD_TEXT_FORMAT_MAX_BYTES}
 * opens on its source: rendering it would hold the page up.
 */
export function CardFileText({ file }: { file: CardFile }) {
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

  const metadata = useMemo(() => text === null ? null : {
    filePath: editorName(file),
    inlineContent: text,
    // The editor's toolbars and HTML preview for PPM's copy (still read-only).
    cardFileId: file.id,
    untrustedContent: true,
    ...(file.size > CARD_TEXT_FORMAT_MAX_BYTES ? { aiView: "code" } : {}),
  }, [file.id, file.name, file.size, text]);

  if (error) return <p className="px-4 py-8 text-center text-sm text-text-secondary" role="alert">{error}</p>;
  if (!metadata) return <Spinner />;
  if (!text?.trim()) return <p className="px-4 py-8 text-center text-sm text-text-secondary" data-card-file-text="empty">This file is empty.</p>;
  return (
    <div className="flex h-full min-h-0 flex-col" data-card-file-text>
      <Suspense fallback={<Spinner />}>
        <CodeEditor metadata={metadata} />
      </Suspense>
    </div>
  );
}

/**
 * The name the editor goes by: it picks the language and the Markdown preview from the extension,
 * and knows Markdown only as `.md`/`.mdx`, so a `.markdown` or `.mkd` file is named as one.
 */
function editorName(file: CardFile): string {
  return cardFileView(file).mode === "markdown" && !/\.mdx?$/i.test(file.name) ? `${file.name}.md` : file.name;
}

function Spinner() {
  return <div className="flex justify-center py-8"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>;
}
