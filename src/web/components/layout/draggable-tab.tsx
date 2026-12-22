import { useState, useRef, useEffect } from "react";
import { X, Download, MessageCircle, Pin, PinOff } from "@/lib/icons";
import type { Tab, TabType } from "@/stores/tab-store";
import { cn } from "@/lib/utils";
import { isDarkColor } from "@/lib/color-utils";
import { notificationColor } from "@/stores/notification-store";
import { useSettingsStore } from "@/stores/settings-store";
import { tabButtonClass } from "@/lib/tab-bar-style";
import { isDbTabDirty } from "@/lib/db-tabs";
import { isPreviewTab } from "@/lib/ppm-tasks/task-tab-preview";
import { keepTaskTab } from "@/lib/ppm-tasks/keep-task-tab";
import { tabSessionId } from "@/lib/tab-session-id";
import { useOrgAgent } from "@/stores/org-store";
import { orgIconComponent } from "@/components/org-chart/org-icons";
import { tabUnsavedRows, useUnsavedGridRows } from "@/stores/unsaved-grid-rows-store";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubTrigger,
  ContextMenuSubContent,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";

interface DraggableTabProps {
  tab: Tab;
  isActive: boolean;
  icon: React.ElementType;
  /** The side of this tab a dragged tab would land on, when the drop line is here. */
  dropSide: "before" | "after" | null;
  /** True while this tab is the one being dragged. */
  isDragged: boolean;
  /** Notification type if unread (null = no unread). Controls badge color. */
  notificationType?: string | null;
  /** True when unread was set by an explicit "mark as unread" — shows the dot even on the active tab. */
  notificationManual?: boolean;
  /** True when this chat tab is actively streaming an AI response */
  isStreaming?: boolean;
  onSelect: () => void;
  onClose: () => void;
  onDragStart: (e: React.DragEvent) => void;
  onDragEnd: () => void;
  onTouchStart?: (e: React.TouchEvent) => void;
  onTouchMove?: (e: React.TouchEvent) => void;
  onTouchEnd?: (e: React.TouchEvent) => void;
  /**
   * Forwarded like the others and easy to leave out, which is what happened.
   * The press that arms a tab drag lives in `use-touch-tab-drag`, so a cancel
   * that never reaches this element leaves that timer to fire into a scroll.
   */
  onTouchCancel?: (e: React.TouchEvent) => void;
  tabRef: (el: HTMLButtonElement | null) => void;
  /** If provided, double-clicking the title enters inline rename mode */
  onRename?: (newTitle: string) => void;
  /** Context menu action handler — receives action name */
  onContextAction?: (action: string) => void;
  /** Tag color dot for chat tabs */
  tagColor?: string;
  /** Extra menu content injected before Close section */
  extraMenuContent?: React.ReactNode;
}

export function DraggableTab({
  tab, isActive, icon: Icon, dropSide, isDragged, notificationType, notificationManual, isStreaming, onSelect, onClose,
  onDragStart, onDragEnd, onTouchStart, onTouchMove, onTouchEnd, onTouchCancel, tabRef, onRename, onContextAction,
  tagColor, extraMenuContent,
}: DraggableTabProps) {
  const [editing, setEditing] = useState(false);
  const [editValue, setEditValue] = useState(tab.title);
  const inputRef = useRef<HTMLInputElement>(null);
  const editorTabStyle = useSettingsStore((s) => s.editorTabStyle);
  const unsavedRows = useUnsavedGridRows((s) => tabUnsavedRows(s, tab.id));
  // A chat that holds a role on the agent team shows the role's icon instead of its provider's logo.
  const agentMark = useOrgAgent(tab.type === "chat" ? tabSessionId(tab) : null);
  const AgentIcon = agentMark && !agentMark.archived && !agentMark.manager ? orgIconComponent(agentMark.icon) : null;

  useEffect(() => {
    if (editing) {
      setEditValue(tab.title);
      setTimeout(() => inputRef.current?.select(), 0);
    }
  }, [editing]); // eslint-disable-line react-hooks/exhaustive-deps

  const commitRename = () => {
    setEditing(false);
    const trimmed = editValue.trim();
    if (trimmed && trimmed !== tab.title && onRename) {
      onRename(trimmed);
    }
  };

  const tabColor = tab.metadata?.connectionColor as string | undefined;
  const colorStyle = tabColor
    ? {
        backgroundColor: isActive ? tabColor : `${tabColor}33`,
        color: isActive && isDarkColor(tabColor) ? "#fff" : undefined,
      }
    : undefined;

  const isFile = tab.type === "editor";

  const tabButton = (
    <button
      ref={tabRef}
      data-tab-item
      data-tab-id={tab.id}
      draggable={!editing}
      onClick={onSelect}
      // A middle press inside a strip that overflows starts Chrome's autoscroll (Windows, and
      // Linux with autoscroll on), and then no `auxclick` follows — so middle-click-to-close
      // worked only while every tab fitted. Cancelling the press keeps the `auxclick`.
      // A pinned tab is not closed by a middle click (VS Code's preventPinnedEditorClose); its menu's Close does.
      onMouseDown={(e) => { if (e.button === 1 && tab.closable && !tab.pinned) e.preventDefault(); }}
      onAuxClick={(e) => { if (e.button === 1 && tab.closable && !tab.pinned) { e.preventDefault(); onClose(); } }}
      onDragStart={onDragStart}
      onDragEnd={onDragEnd}
      onTouchStart={onTouchStart}
      onTouchMove={onTouchMove}
      onTouchEnd={onTouchEnd}
      onTouchCancel={onTouchCancel}
      style={colorStyle}
      className={tabButtonClass(editorTabStyle, isActive, !!colorStyle)}
    >
      <span
        // Streaming: force amber (matches favicon streaming bg) so typing state is unmistakable
        // regardless of tab active state. Otherwise inherits parent button's color (primary/text-secondary).
        // Tag identity is now shown as a separate left-edge bar (see wrapper div below), not icon color.
        className={cn("relative", isStreaming && "text-warning")}
      >
        {/*
         * The empty bubble while streaming, because the dots go *inside* it. Fluent's
         * `chat` glyph draws two message lines of its own, so at 16px the dots landed
         * on top of them in the same colour and the three of them read as one bar —
         * an indicator that looked broken rather than animated. `MessageCircle` is
         * `chat-empty`: the same bubble, nothing in it. Safe to swap unconditionally
         * because `isStreaming` is only ever set for a chat tab (both tab-bar.tsx and
         * mobile-tab-switcher-sheet.tsx read `sessionId` only when `type === "chat"`).
         * A chat tab at rest now shows its provider's logo, so this is a visible
         * change of shape — deliberately so: the dots can no more sit on a logo
         * than they could sit on `chat`'s message lines.
         */}
        {isStreaming ? <MessageCircle className="size-4" /> : AgentIcon ? <AgentIcon className="size-4" data-org-agent-tab-icon="" /> : <Icon className="size-4" />}
        {isStreaming ? (
          // Messenger-style typing dots inside chat bubble — inherits current icon color (amber while streaming)
          <span aria-hidden className="absolute inset-0 flex items-center justify-center gap-[1.5px]">
            <span className="tab-typing-dot size-[2px] rounded-full bg-current" />
            <span className="tab-typing-dot size-[2px] rounded-full bg-current" style={{ animationDelay: "0.15s" }} />
            <span className="tab-typing-dot size-[2px] rounded-full bg-current" style={{ animationDelay: "0.3s" }} />
          </span>
        ) : notificationType && (!isActive || notificationManual) ? (
          <span className={cn("absolute -top-1 -right-1 size-2 rounded-full", notificationColor(notificationType))} />
        ) : null}
      </span>
      {editing ? (
        <input
          ref={inputRef}
          value={editValue}
          onChange={(e) => setEditValue(e.target.value)}
          onBlur={commitRename}
          onKeyDown={(e) => {
            if (e.key === "Enter") commitRename();
            if (e.key === "Escape") setEditing(false);
            e.stopPropagation();
          }}
          onClick={(e) => e.stopPropagation()}
          className="max-w-[120px] bg-surface-elevated text-xs px-1 py-0.5 rounded border border-border outline-none focus:border-primary"
          autoFocus
        />
      ) : (
        <span
          className={cn("max-w-[120px] truncate", isPreviewTab(tab) && "italic")}
          title={isPreviewTab(tab) ? `${tab.title} (preview: double-click to keep)` : tab.title}
          onDoubleClick={(e) => {
            // A task preview is kept by a double-click, as in VS Code; it has no rename.
            if (isPreviewTab(tab)) { e.stopPropagation(); keepTaskTab(String(tab.metadata?.taskId)); return; }
            if (onRename) { e.stopPropagation(); setEditing(true); }
          }}
        >
          {tab.title}
        </span>
      )}
      {(isDbTabDirty(tab.type, tab.metadata) || unsavedRows > 0) && (
        // SQL typed, a table or rows changed since the tab opened live nowhere else: DBGate's unsaved dot.
        <span role="img" aria-label="Unsaved" title="Unsaved" className="size-[7px] shrink-0 rounded-full bg-text-2" />
      )}
      {tab.pinned && !editing ? (
        // Always shown, where the × would be: the pin says why the tab has no ×, and clicking it unpins.
        <span
          role="button"
          tabIndex={0}
          aria-label="Unpin"
          title="Unpin"
          data-tab-pin
          onClick={(e) => { e.stopPropagation(); onContextAction?.("unpin"); }}
          onKeyDown={(e) => { if (e.key === "Enter") { e.stopPropagation(); onContextAction?.("unpin"); } }}
          className="ml-1 rounded-sm hover:bg-surface-elevated p-0.5"
        >
          <Pin className="size-3" />
        </span>
      ) : tab.closable && !editing && (
        <span
          role="button"
          tabIndex={0}
          onClick={(e) => { e.stopPropagation(); onClose(); }}
          onKeyDown={(e) => { if (e.key === "Enter") { e.stopPropagation(); onClose(); } }}
          className="ml-1 can-hover:opacity-0 can-hover:group-hover:opacity-100 rounded-sm hover:bg-surface-elevated p-0.5 transition-opacity"
        >
          <X className="size-3" />
        </span>
      )}
    </button>
  );

  return (
    <div className={cn("relative flex items-center", isDragged && "opacity-40")}>
      {dropSide && (
        // Laid over the tab's edge, so the bar never shifts while dragging.
        <div
          data-tab-drop-line={dropSide}
          className={cn("absolute top-0.5 bottom-0.5 w-[3px] bg-primary rounded-full z-20 pointer-events-none", dropSide === "before" ? "left-0" : "right-0")}
        />
      )}
      {tagColor && (
        // Tag identity marker — VS Code-style vertical bar on left edge (centered, ~60% height, rounded right)
        <span
          aria-hidden
          className="absolute left-0 top-2 bottom-2 w-[3px] rounded-r-full pointer-events-none"
          style={{ backgroundColor: tagColor }}
        />
      )}
      {onContextAction ? (
        <ContextMenu>
          <ContextMenuTrigger asChild>
            {tabButton}
          </ContextMenuTrigger>
          <ContextMenuContent>
            {isFile && (
              <>
                <ContextMenuItem onClick={() => onContextAction("copy-path")}>
                  Copy Path
                </ContextMenuItem>
                <ContextMenuItem onClick={() => onContextAction("copy-full-path")}>
                  Copy Full Path
                </ContextMenuItem>
                <ContextMenuItem onClick={() => onContextAction("download")}>
                  <Download className="size-3.5 mr-2" />
                  Download
                </ContextMenuItem>
                <ContextMenuSeparator />
                <ContextMenuItem onClick={() => onContextAction("rename")}>
                  Rename
                </ContextMenuItem>
                <ContextMenuItem variant="destructive" onClick={() => onContextAction("delete")}>
                  Delete
                </ContextMenuItem>
                <ContextMenuSeparator />
              </>
            )}
            {extraMenuContent}
            <ContextMenuItem onClick={() => onContextAction(tab.pinned ? "unpin" : "pin")}>
              {tab.pinned ? <PinOff className="size-3.5 mr-2" /> : <Pin className="size-3.5 mr-2" />}
              {tab.pinned ? "Unpin" : "Pin"}
            </ContextMenuItem>
            <ContextMenuSeparator />
            {tab.closable && (
              <ContextMenuItem onClick={() => onContextAction("close")}>
                Close
              </ContextMenuItem>
            )}
            <ContextMenuItem onClick={() => onContextAction("close-others")}>
              Close Others
            </ContextMenuItem>
            <ContextMenuItem onClick={() => onContextAction("close-right")}>
              Close to the Right
            </ContextMenuItem>
            <ContextMenuItem onClick={() => onContextAction("close-saved")}>
              Close Saved
            </ContextMenuItem>
            <ContextMenuItem onClick={() => onContextAction("close-all")}>
              Close All
            </ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      ) : tabButton}
    </div>
  );
}
