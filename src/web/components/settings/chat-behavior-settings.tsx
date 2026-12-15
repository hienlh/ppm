/**
 * How the chat behaves on this device: the switches PPM took from Claude Code's new look.
 * Device-local, like word wrap: a phone has no Escape key worth trusting.
 */
import { MessageSquare } from "@/lib/icons";
import { Switch } from "@/components/ui/switch";
import { useSettingsStore } from "@/stores/settings-store";

export function ChatBehaviorSettings() {
  const escapeStopsTurn = useSettingsStore((s) => s.escapeStopsTurn);
  const setEscapeStopsTurn = useSettingsStore((s) => s.setEscapeStopsTurn);
  const compactToolRows = useSettingsStore((s) => s.compactToolRows);
  const setCompactToolRows = useSettingsStore((s) => s.setCompactToolRows);
  return (
    <section className="space-y-3" aria-label="Chat">
      <div className="flex items-center gap-3">
        <MessageSquare className="size-4 text-muted-foreground shrink-0" />
        <p className="text-sm font-medium">Chat</p>
      </div>
      <label className="flex items-center justify-between gap-4 cursor-pointer">
        <span className="min-w-0">
          <span className="block text-sm">Escape stops the AI</span>
          <span className="block text-xs text-muted-foreground">
            Press Escape while a reply is running to stop it. Escape still closes menus and pickers first.
          </span>
        </span>
        <Switch checked={escapeStopsTurn} onCheckedChange={setEscapeStopsTurn} aria-label="Escape stops the AI" />
      </label>
      <label className="flex items-center justify-between gap-4 cursor-pointer">
        <span className="min-w-0">
          <span className="block text-sm">Compact tool rows</span>
          <span className="block text-xs text-muted-foreground">
            MCP, shell, web and search calls as one line with the first lines of their output under it. Off shows the bordered card.
          </span>
        </span>
        <Switch checked={compactToolRows} onCheckedChange={setCompactToolRows} aria-label="Compact tool rows" />
      </label>
    </section>
  );
}
