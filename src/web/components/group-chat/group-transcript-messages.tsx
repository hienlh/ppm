import { useState } from "react";
import { ChevronRight, Brain, Settings2 } from "@/lib/icons";
import { MarkdownRenderer } from "@/components/shared/markdown-renderer";
import { ToolCard } from "@/components/chat/tool-cards";
import { groupEvents } from "@/lib/chat-run";
import { cn } from "@/lib/utils";
import type { ChatMessage, ChatEvent } from "../../../types/chat";
import type { TranscriptConfig } from "@/lib/api-group-chat";

interface Props {
  messages: ChatMessage[];
  config: TranscriptConfig | null;
  projectName?: string;
}

/** Read-only, chat-style render of an archived member transcript: text (markdown),
 *  collapsible thinking, tool calls with inputs + outputs, and the session input config.
 *  Deliberately minimal — no approvals / fork / version affordances. */
export function GroupTranscriptMessages({ messages, config, projectName }: Props) {
  return (
    <div className="flex flex-col gap-3">
      {config && <ConfigBlock config={config} />}
      {messages.map((m) => (
        <div key={m.id} className="flex flex-col gap-1.5">
          <span className="text-[10px] font-semibold uppercase tracking-wide text-text-subtle">
            {m.role === "user" ? "User" : m.role === "assistant" ? "Assistant" : m.role}
          </span>
          <MessageBody message={m} projectName={projectName} />
        </div>
      ))}
      {messages.length === 0 && (
        <p className="py-6 text-center text-sm text-text-subtle">Transcript is empty.</p>
      )}
    </div>
  );
}

function MessageBody({ message, projectName }: { message: ChatMessage; projectName?: string }) {
  const events = message.events ?? [];
  if (events.length === 0) {
    return message.content.trim()
      ? <MarkdownRenderer content={message.content} />
      : null;
  }
  return (
    <div className="flex flex-col gap-2">
      {groupEvents(events).map((item, i) => {
        if (item.kind === "text") {
          return item.content.trim() ? <MarkdownRenderer key={i} content={item.content} /> : null;
        }
        if (item.kind === "thinking") {
          return <ThinkingBlock key={i} content={item.content} />;
        }
        if (item.kind === "tool" && item.tool.type === "tool_use") {
          return <ToolCard key={i} tool={item.tool} result={item.result} completed={!!item.result || item.impliedDone} projectName={projectName} />;
        }
        return null;
      })}
    </div>
  );
}

/** Collapsible reasoning block (collapsed by default). */
function ThinkingBlock({ content }: { content: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="rounded-md border border-border bg-surface-elevated/40">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-xs text-text-subtle hover:text-text-secondary"
      >
        <ChevronRight className={cn("size-3.5 transition-transform", open && "rotate-90")} />
        <Brain className="size-3.5" />
        <span>Thinking</span>
      </button>
      {open && (
        <div className="border-t border-border px-3 py-2 text-xs leading-relaxed text-text-secondary">
          <MarkdownRenderer content={content} />
        </div>
      )}
    </div>
  );
}

/** Collapsible input-config summary (model / cwd / branch / version / permission mode). */
function ConfigBlock({ config }: { config: TranscriptConfig }) {
  const [open, setOpen] = useState(false);
  const rows: Array<[string, string | undefined]> = [
    ["Model", config.model],
    ["Permission", config.permissionMode],
    ["CWD", config.cwd],
    ["Git branch", config.gitBranch],
    ["CLI version", config.version],
  ];
  const shown = rows.filter(([, v]) => v);
  if (shown.length === 0) return null;
  return (
    <div className="rounded-md border border-border bg-surface-elevated/40">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-xs font-medium text-text-secondary hover:text-foreground"
      >
        <ChevronRight className={cn("size-3.5 transition-transform", open && "rotate-90")} />
        <Settings2 className="size-3.5" />
        <span>Input config</span>
      </button>
      {open && (
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 border-t border-border px-3 py-2 text-xs">
          {shown.map(([k, v]) => (
            <div key={k} className="contents">
              <dt className="text-text-subtle">{k}</dt>
              <dd className="break-all font-mono text-text-secondary">{v}</dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
}
