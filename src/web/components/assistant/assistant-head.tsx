/**
 * The Assistant's own head: its name, "Telegram" while the shown session is the one a Telegram
 * chat talks to, the Full/Ask switch, the "quiet while I'm at PPM" bell and the settings gear.
 * Drawn wherever no floating window's titlebar carries those: the full-screen tab on a phone, the
 * side panel on a desktop, and the tab a desktop user moved into the grid.
 *
 * Where it sits decides its last buttons (`placement`): the side panel offers "Move to editor
 * group" and Hide (Ctrl+J); a grid tab on a desktop offers "Move to side panel". Icon buttons are
 * 24px, 22px on a phone (docs/design-guidelines.md rule 3).
 */
import { Bot, ChevronsRight, Columns2, PanelRight, Send, Settings } from "@/lib/icons";
import { openSettings } from "@/components/settings/open-settings";
import { useAssistantTelegramBinding } from "@/hooks/use-assistant-telegram-binding";
import { useKeybindingsStore } from "@/stores/keybindings-store";
import { formatShortcut } from "@/lib/commands/format-shortcut";
import { ASSISTANT_SETTINGS_LABEL } from "./assistant-title-extras";
import { useAssistantShortName } from "@/stores/assistant-name-store";
import { TelegramQuietHeadButton } from "./telegram-quiet-button";
import { AssistantModeHeadButton } from "./assistant-mode-button";
import { moveAssistantToEditorGroup, moveAssistantToSidePanel, toggleAssistant } from "./open-assistant";

export type AssistantHeadPlacement = "dock" | "grid" | "phone";

export const MOVE_TO_EDITOR_GROUP_LABEL = "Move to editor group";
export const MOVE_TO_SIDE_PANEL_LABEL = "Move to side panel";

/**
 * 41px on a desktop, border included: the height of the editor's tab bar and the sidebar's head
 * (`tab-bar.tsx`, `sidebar.tsx`), so the line under the Assistant's head continues theirs.
 */
export const HEAD_HEIGHT = "h-[52px] md:h-[41px]";

const ICON_BUTTON ="grid size-[22px] shrink-0 place-items-center rounded-md text-text-secondary hover:bg-surface-elevated hover:text-text-primary md:size-6";

export function AssistantHead({ sessionId, placement = "phone" }: { sessionId: string | null; placement?: AssistantHeadPlacement }) {
  const { chatsOn } = useAssistantTelegramBinding();
  const onTelegram = !!sessionId && chatsOn(sessionId).length > 0;
  const name = useAssistantShortName();
  const toggleKey = useKeybindingsStore((s) => s.getBinding("open-assistant"));
  const hideLabel = toggleKey ? `Hide the Assistant (${formatShortcut(toggleKey)})` : "Hide the Assistant";
  return (
    <div className={`flex ${HEAD_HEIGHT} shrink-0 items-center gap-1.5 border-b border-border pl-3.5 pr-1.5`} data-assistant-head="" data-assistant-head-placement={placement}>
      <span className="grid size-6 shrink-0 place-items-center rounded-lg bg-gradient-to-br from-primary to-accent-2 text-primary-foreground">
        <Bot className="size-3.5" />
      </span>
      <span className="min-w-0 truncate text-[13px] font-semibold" data-assistant-name="">{name}</span>
      {onTelegram && (
        <span className="inline-flex items-center gap-1 text-[11px] text-info" data-telegram-label="">
          <Send className="size-3" />Telegram
        </span>
      )}
      <span className="ml-auto" />
      <AssistantModeHeadButton />
      <TelegramQuietHeadButton />
      <button
        type="button"
        onClick={() => openSettings("assistant")}
        aria-label={ASSISTANT_SETTINGS_LABEL}
        title={ASSISTANT_SETTINGS_LABEL}
        className={ICON_BUTTON}
      >
        <Settings className="size-4" />
      </button>
      {placement === "grid" && (
        <button
          type="button"
          onClick={moveAssistantToSidePanel}
          aria-label={MOVE_TO_SIDE_PANEL_LABEL}
          title={MOVE_TO_SIDE_PANEL_LABEL}
          className={ICON_BUTTON}
          data-assistant-move="side"
        >
          <PanelRight className="size-4" />
        </button>
      )}
      {placement === "dock" && (
        <>
          <button
            type="button"
            onClick={moveAssistantToEditorGroup}
            aria-label={MOVE_TO_EDITOR_GROUP_LABEL}
            title={MOVE_TO_EDITOR_GROUP_LABEL}
            className={ICON_BUTTON}
            data-assistant-move="grid"
          >
            <Columns2 className="size-4" />
          </button>
          <button
            type="button"
            onClick={() => toggleAssistant()}
            aria-label={hideLabel}
            title={hideLabel}
            className={ICON_BUTTON}
            data-assistant-hide=""
          >
            <ChevronsRight className="size-4" />
          </button>
        </>
      )}
    </div>
  );
}
