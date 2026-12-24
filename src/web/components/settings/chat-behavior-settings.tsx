/**
 * How the chat behaves: the switches PPM took from Claude Code's new look. Escape stops a turn is
 * device-local, like word wrap (a phone has no Escape key worth trusting); "Tool calls in chat" is a
 * UI pref kept on the server, the same on every device and readable by the PPM Assistant.
 */
import { MessageSquare } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { useSettingsStore, type ShellCommandStyle } from "@/stores/settings-store";

const LOOKS: { value: ShellCommandStyle; label: string }[] = [
  { value: "card", label: "Blocks" },
  { value: "terminal", label: "Claude Code" },
];

export function ChatBehaviorSettings() {
  const escapeStopsTurn = useSettingsStore((s) => s.escapeStopsTurn);
  const setEscapeStopsTurn = useSettingsStore((s) => s.setEscapeStopsTurn);
  const look = useSettingsStore((s) => s.shellCommandStyle);
  const setLook = useSettingsStore((s) => s.setShellCommandStyle);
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
      <div className="space-y-2">
        <div>
          <span className="block text-sm">Tool calls in chat</span>
          <span className="block text-xs text-muted-foreground">
            Blocks draws each call as one line in a frame of its own. Claude Code shows shell commands and their
            output inline, MCP and search calls as compact rows, and the rest as cards.
          </span>
        </div>
        <div className="flex gap-2" role="radiogroup" aria-label="Tool calls in chat">
          {LOOKS.map((opt) => (
            <Button
              key={opt.value}
              type="button"
              role="radio"
              aria-checked={look === opt.value}
              variant={look === opt.value ? "default" : "outline"}
              size="sm"
              onClick={() => setLook(opt.value)}
              className={cn(TEXT_BUTTON, "flex-1 cursor-pointer", look === opt.value && "ring-2 ring-primary")}
            >
              {opt.label}
            </Button>
          ))}
        </div>
      </div>
    </section>
  );
}
