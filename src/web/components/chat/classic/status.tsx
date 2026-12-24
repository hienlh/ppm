/**
 * "Claude Code" in Settings → General → Chat → "Tool calls in chat" (ppm/313): the cards, rows and
 * terminal blocks PPM drew before the line design. The files here only draw; a call's state is read
 * once, by the components that draw the "Blocks" look too.
 */
import { AlertCircle, CheckCircle2, ChevronDown, ChevronRight, Loader2, XCircle } from "@/lib/icons";
import { useSettingsStore } from "@/stores/settings-store";
import type { ToolStatus } from "@/lib/tool-status";

export function useClaudeCodeLook(): boolean {
  return useSettingsStore((s) => s.shellCommandStyle === "terminal");
}

/** How a card says where its call stands, at the right of its header. */
export function CardStatusIcon({ status }: { status: ToolStatus }) {
  if (status === "error") return <XCircle className="size-3.5 text-error" />;
  if (status === "stopped" || status === "no-result") return <AlertCircle className="size-3.5 text-warning" />;
  if (status === "done") return <CheckCircle2 className="size-3.5 text-success" />;
  return <Loader2 className="size-3.5 text-primary animate-spin" />;
}

export function CardChevron({ open }: { open: boolean }) {
  return open ? <ChevronDown className="size-3 text-text-3" /> : <ChevronRight className="size-3 text-text-3" />;
}
