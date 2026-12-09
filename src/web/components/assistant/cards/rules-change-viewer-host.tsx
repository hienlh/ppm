import { lazy, Suspense } from "react";
import { useRulesChangeViewer } from "@/stores/rules-change-viewer-store";

/**
 * Mounts the rules change viewer only once a `/rules-change/<id>` address asked for it, so the
 * card code it shows stays out of the app's first load.
 */
const RulesChangeViewer = lazy(() => import("./rules-change-viewer"));

export function RulesChangeViewerHost() {
  const cardId = useRulesChangeViewer((s) => s.cardId);
  if (!cardId) return null;
  return <Suspense fallback={null}><RulesChangeViewer /></Suspense>;
}
