import { useEffect, useRef, useState } from "react";
import { getAuthToken } from "@/lib/api-client";
import { previewRawUrl } from "@/lib/preview-file-urls";

/** Shared hook: fetch a project file as a blob URL via /files/raw endpoint.
 *  Detects absolute paths (external files) and uses /api/fs/raw instead; with `cardFileId`, a
 *  report card's file from `/api/card-files/<id>` (see `preview-file-urls.ts`).
 *  Pass a changing `refreshKey` to re-fetch without unmounting. */
export function useBlobUrl(
  filePath: string,
  projectName: string,
  mimeOverride?: string,
  refreshKey = 0,
  cardFileId?: string,
) {
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  const [blob, setBlob] = useState<Blob | null>(null);
  const [error, setError] = useState(false);
  const [errorCode, setErrorCode] = useState<string | null>(null);
  const urlRef = useRef<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    // Reset so a retry (bumped refreshKey) leaves the error state.
    setError(false);
    setErrorCode(null);
    // Nothing named (a caller that only sometimes needs bytes, like a PDF framed from its URL).
    if (!filePath && !cardFileId) return () => { cancelled = true; };
    const url = previewRawUrl({ filePath, projectName, cardFileId });
    const token = getAuthToken();
    fetch(url, { headers: token ? { Authorization: `Bearer ${token}` } : {} })
      .then((r) => {
        if (!r.ok) throw new Error(String(r.status));
        return r.blob();
      })
      .then((blob) => {
        if (cancelled) return;
        const final = mimeOverride ? new Blob([blob], { type: mimeOverride }) : blob;
        const u = URL.createObjectURL(final);
        // Revoke old URL only after new one is ready (avoids blank flash)
        if (urlRef.current) URL.revokeObjectURL(urlRef.current);
        urlRef.current = u;
        setBlobUrl(u);
        setBlob(final);
      })
      .catch((e: Error) => {
        if (cancelled) return;
        setError(true);
        setErrorCode(/^\d+$/.test(e.message) ? e.message : "network");
      });
    return () => { cancelled = true; };
  }, [filePath, projectName, mimeOverride, refreshKey, cardFileId]);

  // Revoke on unmount
  useEffect(() => () => {
    if (urlRef.current) URL.revokeObjectURL(urlRef.current);
  }, []);

  // `blob` is exposed so callers can read size and MIME type without a second request.
  return { blobUrl, blob, error, errorCode };
}
