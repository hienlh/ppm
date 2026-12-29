import { useEffect, useRef, useState } from "react";
import { api } from "@/lib/api-client";
import { Loader2 } from "@/lib/icons";
import { beginPreviewLoad, endPreviewLoads, finishPreviewLoad, previewKey } from "@/lib/html-preview-loads";
import { openPreviewLink } from "@/lib/open-preview-link";
import { previewScroll } from "@/lib/preview-scroll";
import { MAX_BRIDGE_ISSUES } from "../../../shared/design-bridge-protocol";
import { newBridgeNonce, useDesignBridge } from "../design/canvas/use-design-bridge";
import { runCanvasCheck } from "../design/canvas/use-design-canvas-check";
import type { CanvasIssue } from "../design/canvas/design-issues-badge";

/** A preview whose page went quiet (it followed a link, say) is left alone: Refresh brings it back. */
const ignoreDeadFrame = () => {};

/** When, after `load`, an unanswered scroll restore is sent again. */
const RESEND_MS = [100, 300, 1000];

/**
 * The server also enforces the sandbox, including when a preview URL is opened directly.
 *
 * Every load gets a fresh nonce (`?n=`) for the bridge the server puts in the page, which
 * reports the page's errors and failed loads here and answers the self-check that the AI's
 * `open_preview` tool asks for through `html-preview-loads.ts`.
 */
export function HtmlPreview({ filePath, projectName, revision, tabId }: {
  filePath: string;
  projectName?: string;
  revision: number;
  tabId?: string;
}) {
  const [load, setLoad] = useState<{ url: string; nonce: string; seq: number }>();
  const [error, setError] = useState<string>();
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  const issues = useRef<CanvasIssue[]>([]);
  const bridge = useDesignBridge(iframeRef, load?.nonce ?? null, ignoreDeadFrame);
  // The check runs long after the load that registered it; it must use the bridge as it is then.
  const bridgeRef = useRef(bridge);
  bridgeRef.current = bridge;
  const key = previewKey(projectName, filePath);

  useEffect(() => {
    const controller = new AbortController();
    setLoad(undefined);
    setError(undefined);
    const timeout = setTimeout(() => controller.abort(new Error("Preview request timed out. Try Refresh.")), 30_000);
    let active = true;
    api.post<{ url: string }>("/api/html-preview", { filePath, projectName }, { signal: controller.signal })
      .then((data) => {
        if (!active) return;
        issues.current = [];
        const seq = beginPreviewLoad(key, (opts) =>
          runCanvasCheck(bridgeRef.current, { issues: issues.current, frame: opts.frame }, { screenshot: opts.screenshot }));
        setLoad({ url: data.url, nonce: newBridgeNonce(), seq });
      })
      .catch((reason: unknown) => { if (active) setError(reason instanceof Error ? reason.message : "Could not open HTML preview"); })
      .finally(() => clearTimeout(timeout));
    return () => { active = false; clearTimeout(timeout); controller.abort(); };
  }, [filePath, projectName, revision, key]);

  useEffect(() => {
    if (!load) return;
    const { seq } = load;
    return () => endPreviewLoads(key, seq);
  }, [key, load]);

  useEffect(() => bridge.on("issue", (m) => {
    if (issues.current.length < MAX_BRIDGE_ISSUES) issues.current.push({ kind: m.kind, message: m.message, source: m.source, line: m.line });
  }), [bridge.on]); // eslint-disable-line react-hooks/exhaustive-deps

  // Every new document starts at the top: a moved frame reloads, and Code unmounts this one.
  const scroll = previewScroll(tabId ?? "", key);
  const scrollRef = useRef(scroll);
  scrollRef.current = scroll;
  const resends = useRef<ReturnType<typeof setTimeout>[]>([]);
  useEffect(() => () => { resends.current.forEach(clearTimeout); }, []);
  // Until the page answers with a `scroll`, or the reader makes one: a frame that has only
  // just appeared can ignore the first restore, and late images make the page taller.
  const resend = () => {
    const at = scrollRef.current.again();
    if (at) bridge.send({ type: "restore-scroll", ...at });
  };
  useEffect(() => {
    const offs = [
      // A frame parked in the hidden container has no size.
      bridge.on("scroll", (m) => scrollRef.current.record({ x: m.x, y: m.y }, (iframeRef.current?.clientHeight ?? 0) > 0)),
      bridge.onReplay((send) => {
        const at = scrollRef.current.restore();
        if (at) send({ type: "restore-scroll", ...at });
      }),
    ];
    return () => { for (const off of offs) off(); };
  }, [bridge.on, bridge.onReplay]); // eslint-disable-line react-hooks/exhaustive-deps

  // A link leaving the page: the sandbox cannot open it, so the bridge hands it here.
  useEffect(() => bridge.on("open-link", (m) => { openPreviewLink(m.href); }), [bridge.on]); // eslint-disable-line react-hooks/exhaustive-deps

  // Pages written for PPM may ask outright, with `{ ppm: "open-tab", url }`, and fall back to
  // a browser tab unless `open-tab-ack` comes back — so the ack goes only when it was opened.
  useEffect(() => {
    const onMessage = (event: MessageEvent) => {
      const frame = iframeRef.current?.contentWindow;
      if (!frame || event.source !== frame) return;
      const data = event.data as { ppm?: unknown; url?: unknown } | null;
      if (data?.ppm !== "open-tab" || typeof data.url !== "string") return;
      // "*": the frame's origin is opaque, and the ack carries nothing.
      if (openPreviewLink(data.url)) frame.postMessage({ ppm: "open-tab-ack" }, "*");
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, []);

  if (error) return <div data-keep-place role="alert" className="p-4 text-sm text-destructive">{error}. Use Refresh to retry.</div>;
  if (!load) return <div data-keep-place role="status" className="flex flex-1 items-center justify-center gap-2 text-sm text-muted-foreground"><Loader2 className="size-5 animate-spin" />Loading preview…</div>;
  return <iframe data-keep-place ref={iframeRef} title="HTML preview" src={`${load.url}?n=${encodeURIComponent(load.nonce)}`}
    sandbox="allow-scripts" referrerPolicy="no-referrer" className="flex-1 min-h-0 w-full border-0 bg-white"
    onLoad={() => {
      bridge.frameLoaded();
      resends.current.forEach(clearTimeout);
      resend();
      resends.current = RESEND_MS.map((ms) => setTimeout(resend, ms));
      finishPreviewLoad(key, load.seq);
    }} />;
}
