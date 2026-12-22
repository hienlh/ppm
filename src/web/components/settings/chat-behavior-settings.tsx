/**
 * How the chat behaves: the switches PPM took from Claude Code's new look.
 * "Escape stops the AI" is kept on the server (one value on every device, and the PPM Assistant can change it);
 * the other two are device-local, like word wrap.
 */
import { MessageSquare } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { cn } from "@/lib/utils";
import { useSettingsStore, type ShellCommandStyle } from "@/stores/settings-store";

const SHELL_COMMAND_STYLE_OPTIONS: { value: ShellCommandStyle; label: string }[] = [
  { value: "card", label: "Card" },
  { value: "terminal", label: "Terminal block" },
];

export function ChatBehaviorSettings() {
  const escapeStopsTurn = useSettingsStore((s) => s.escapeStopsTurn);
  const setEscapeStopsTurn = useSettingsStore((s) => s.setEscapeStopsTurn);
  const compactToolRows = useSettingsStore((s) => s.compactToolRows);
  const setCompactToolRows = useSettingsStore((s) => s.setCompactToolRows);
  const shellCommandStyle = useSettingsStore((s) => s.shellCommandStyle);
  const setShellCommandStyle = useSettingsStore((s) => s.setShellCommandStyle);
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
            MCP, web and search calls as one line with the first lines of their output under it. Off shows the bordered card.
          </span>
        </span>
        <Switch checked={compactToolRows} onCheckedChange={setCompactToolRows} aria-label="Compact tool rows" />
      </label>
      <div className="space-y-2">
        <div>
          <span className="block text-sm">Shell commands in chat</span>
          <span className="block text-xs text-muted-foreground">
            Card keeps Bash and PowerShell collapsed until opened. Terminal block shows the command and output inline.
          </span>
        </div>
        <div className="flex gap-2" role="radiogroup" aria-label="Shell commands in chat">
          {SHELL_COMMAND_STYLE_OPTIONS.map((opt) => (
            <Button
              key={opt.value}
              type="button"
              role="radio"
              aria-checked={shellCommandStyle === opt.value}
              variant={shellCommandStyle === opt.value ? "default" : "outline"}
              size="sm"
              onClick={() => setShellCommandStyle(opt.value)}
              className={cn("flex-1 cursor-pointer", shellCommandStyle === opt.value && "ring-2 ring-primary")}
            >
              {opt.label}
            </Button>
          ))}
        </div>
      </div>
    </section>
  );
}
