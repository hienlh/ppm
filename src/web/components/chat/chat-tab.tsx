import { useSettingsStore } from "@/stores/settings-store";
import { useState, useCallback, useRef, useEffect, useMemo } from "react";
import { AsyncQuestionContext } from "./async-question-card";
import { Loader2, Upload, X } from "@/lib/icons";
import { toast } from "sonner";
import { api, projectUrl } from "@/lib/api-client";
import type { ReplyReference } from "../../../shared/chat-reply";
import type { TurnReference } from "../../../shared/chat-turn-ref";
import { decodeMessageBlocks, encodeMessageBlocks } from "../../../shared/chat-message-blocks";
import { splitVoiceMessage, voicePlainText } from "../../../shared/voice-message";
import { buildTurnLink } from "@/lib/turn-link";
import { readChatPreparationSettings } from "@/lib/chat-preference-local-cache";
import { newChatPermissionMode } from "../../../shared/chat-preparation-settings";
import { useComposerTurnRefs } from "@/hooks/use-composer-turn-refs";
import { useChatJumpStore } from "@/stores/chat-jump-store";
import { selectInlineImages } from "@/lib/image-resize-limits";
import type { ChatAttemptEvent } from "@/lib/chat-attempt-lifecycle";
import { useChat } from "@/hooks/use-chat";
import { useChatPrewarm } from "@/hooks/use-chat-prewarm";
import { useEffortStatus } from "@/hooks/use-effort-status";
import { useUsage } from "@/hooks/use-usage";
import { useDesignSessionRedirect } from "@/hooks/use-design-session-redirect";
import { useTabStore } from "@/stores/tab-store";
import { usePanelStore } from "@/stores/panel-store";
import { useNotificationStore } from "@/stores/notification-store";
import { useFileStore } from "@/stores/file-store";
import { useRemoteFileSearch } from "@/hooks/use-remote-file-search";
import { useChatAccountClaim } from "@/hooks/use-chat-account-claim";
import { startPrepare, getPrepare, isPrepared, forgetPrepare } from "@/lib/new-chat-prepare-client";
import { shownPermissionMode, storedPermissionToAdopt } from "@/lib/session-permission";
import { MessageList } from "./message-list";
import type { ChatTimelineExtension } from "./chat-timeline-extension";
import { AssistantBackBar } from "@/components/assistant/assistant-back-button";
import { BackgroundCommandBar } from "./background-command-bar";
import { WorktreeChip } from "./worktree-chip";
import { ConnectionChip } from "./connection-chip";
import { useReconnectIndicator } from "@/hooks/use-reconnect-indicator";
import { useScrollEdgeFades } from "@/hooks/use-scroll-edge-fades";
import { ActivityChip } from "./activity-chip";
import { AgentSessionProvider, normalizeProviderId } from "./agent-session-context";
import { McpSignInBar } from "@/components/mcp-auth/mcp-sign-in-bar";
import { useMcpSignInNoticesFor } from "@/stores/mcp-sign-in-notices-store";
import { ManagerChatWaitingCards } from "@/components/assistant/manager-chat-waiting-cards";
import { DeferredApprovalsBar } from "./deferred-approvals-bar";
import { SessionChangesChip } from "./session-changes-chip";
import { ManagerTasksChip } from "@/components/ppm-tasks/chip/manager-tasks-chip";
import { ChatTaskStrip } from "@/components/ppm-tasks/chat-strip/chat-task-strip";
import { useManagerTasksSummary } from "@/components/ppm-tasks/chip/use-manager-tasks-summary";
import { SessionSchedulesChip } from "./session-schedules-chip";
import { CONTINUE_AFTER_STOP, TurnStopBar } from "./turn-stop-bar";
import { RunOutcomeLine } from "./run-outcome-line";
import { LessonsLine } from "./lessons-line";
import { stopCoversRun } from "../../../shared/run-outcome";
import { openSettings } from "@/components/settings/open-settings";
import { isSessionMissingStop } from "../../../shared/turn-stop";
import { SessionChangesContext, useSessionChangesValue } from "./session-changes-context";
import { AiApprovedMarksContext } from "./ai-approved-marks-context";
import { ShellBackgroundContext } from "./shell-command";
import { useSessionFileChanges } from "@/hooks/use-session-file-changes";
import { useTeamActivityFeed } from "@/hooks/use-team-activity-feed";
import { MessageInput, type ChatAttachment } from "./message-input";
import { useEscapeStopsTurn } from "@/lib/chat-escape-stop";
import { UsageLimitBanner } from "./usage-limit-banner";
import { sideQuestionDraft } from "@/lib/selection-quote";
import { QueuedMessagesStack } from "./queued-messages-stack";
import { QueuedEditBanner } from "./queued-edit-banner";
import { QUEUED_EDIT_BLOCKED, queuedEditBlocked } from "@/lib/queued-edit-draft";
import { useQueuedEdit } from "@/hooks/use-queued-edit";
import type { QueuedEditLink } from "@/lib/queued-edit-draft";
import { SlashCommandPicker, type SlashItem } from "./slash-command-picker";
import { FilePicker } from "./file-picker";
import { ChatFooterTools } from "./chat-footer-tools";
import { ComposerSuggestionChip } from "./composer-suggestion-chip";
import { feedbackToSend, suggestionToShow, type ChatSuggestion, type SuggestionFeedbackSent } from "@/lib/next-message-suggestion";

import { useIsMobile } from "@/hooks/use-is-mobile";
import { nextStepToShow } from "@/lib/next-step";
import { NextStepBox } from "./next-step-box";
import { buildMessageWithAttachments } from "./build-message-with-attachments";
import { NewChatProviderGate, useNewChatPreparation } from "./new-chat-provider-gate";
import { UserBubble } from "./message-user-bubble";
import { SideQuestionPanel, sideQuestionOf, useSideQuestion } from "./side-question-panel";
import { useDraft, type DraftAttachment } from "@/hooks/use-draft";
import { newChatDraftId } from "../../../shared/new-chat-draft";
import type { StoredVoiceDraft } from "../../../shared/voice-draft";
import { currentTabMetadata, patchTabMetadata } from "@/lib/patch-tab-metadata";
import { readTaskChips, setTaskChips, TASK_CHIP_META_KEY, taskChipsFromRefs, withTaskChip, type ComposerTaskChip } from "@/lib/ppm-tasks/composer-task-chip";
import { useSessionListStore } from "@/stores/session-list-store";
import { projectRefForName } from "@/stores/session-list-sync-triggers";

import { AssistantContentContext, ChatTabIdContext } from "@/components/shared/markdown-context";
import { isAssistantProject } from "../../../shared/assistant-project";

import type { DragEvent } from "react";
import type { FileNode } from "../../../types/project";
import type { Session, SessionInfo } from "../../../types/chat";
import { specsApi, specStartBody, specStartFromMetadata, type SpecStartChoice } from "@/lib/api-specs";
import { SPEC_PANE_EVENT, takeSpecPaneRequest } from "@/lib/open-spec-chat";
import { useSessionSpec, useSpec } from "@/hooks/use-spec";
import { SpecWorkflowChip, SpecWorkflowContext, SpecWorkflowMenuSection, type SpecWorkflowState } from "@/components/spec/spec-workflow";
import { SpecPane } from "@/components/spec/spec-pane";

/** Id prefix for Claude Code's own `prompt_suggestion`, which PPM's suggestion record knows nothing about. */
const CLAUDE_PROMPT_SUGGESTION_ID = "claude-prompt:";

/** A fork a host has taken over: the forked session, and the message to resend in it. */
export interface ChatForkRequest {
  sessionId: string;
  providerId: string;
  pendingMessage: string;
}

interface ChatTabProps {
  metadata?: Record<string, unknown>;
  tabId?: string;
  /**
   * Replaces "open a new chat tab" (`/clear`) for a host that keeps its conversation in
   * place — a design tab starts the next session inside itself, where it stays in design mode.
   */
  onNewSession?: (clearedFrom?: string) => void;
  /** Replaces "open the fork in a new tab"; the host swaps the fork into itself. */
  onFork?: (fork: ChatForkRequest) => void;
  /**
   * Told when the tab moves to another version of its conversation — an edited message's fork,
   * or the version switcher — after the tab already points at it.
   */
  onBranchSwitch?: (fromSessionId: string | null, toSessionId: string) => void;
  /** Lists only this design's sessions in the history picker. */
  historyFilter?: string;
  /** Items placed among the messages and rows hidden from view (the Assistant's cards and filter). */
  timeline?: ChatTimelineExtension;
  /**
   * Stands where the composer is while set (the Assistant's reply-to bar). The composer stays
   * mounted underneath, so what was typed in it is still there afterwards.
   */
  composerOverride?: React.ReactNode;
  /** First on the left of the footer's context row, beside the chat's own chips (the Assistant's "Waiting on you"). */
  contextChip?: React.ReactNode;
}

/**
 * How long a first message may wait for its session to be created, and then for the
 * new socket to report connected, before it is handed back to the user. Generous
 * because a codex app-server cold start alone takes ~30 s; the point is only that
 * "forever, silently" is not an option.
 */
const SESSION_CREATE_TIMEOUT_MS = 30_000;
/** How long a send's task chips wait for a refusal before they count as sent. */
const SENT_TASK_CHIPS_KEEP_MS = 15_000;
const PENDING_SEND_TIMEOUT_MS = 45_000;

export function ChatTab(props: ChatTabProps) {
  const { metadata, tabId } = props;
  return tabId && metadata ? (
    <NewChatProviderGate tabId={tabId} metadata={metadata}>
      <ChatTabContent {...props} />
    </NewChatProviderGate>
  ) : <ChatTabContent {...props} />;
}

function ChatTabContent({ metadata, tabId, onNewSession, onFork, onBranchSwitch, historyFilter, timeline, composerOverride, contextChip }: ChatTabProps) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const preparation = useNewChatPreparation();
  const metadataRef = useRef(metadata);
  metadataRef.current = metadata;
  // A design chat is created with its slug and keeps the design's name as its tab title.
  const designSlug = typeof metadata?.designSlug === "string" && metadata.designSlug ? metadata.designSlug : undefined;
  const [sessionId, setSessionId] = useState<string | null>(
    (metadata?.sessionId as string) ?? null,
  );
  const sessionIdRef = useRef(sessionId);
  sessionIdRef.current = sessionId;

  /**
   * Follow the session id when the provider adopts its own.
   *
   * PPM creates a session under a uuid it mints, then codex (or the Claude SDK)
   * reports the real id and the server re-keys to it. Everything written from
   * that point — transcript, title, account binding — lands under the new id, so
   * a tab left holding the original would reopen into an empty conversation even
   * though the history is on disk. Setting it here also persists it to the tab's
   * metadata through the effect below, which is what makes the fix survive a
   * reload rather than only lasting the turn.
   */
  const migrateComposerRef = useRef<(oldSessionId: string, newSessionId: string) => void>(() => {});
  const handleSessionMigrated = useCallback((newSessionId: string) => {
    // Read from the metadata ref, not the `projectName` const below — this
    // callback is created before that binding exists in this function body.
    const pn = metadataRef.current?.projectName as string | undefined;
    if (sessionIdRef.current && pn) {
      useSessionListStore.getState().replaceSessionId(projectRefForName(pn), sessionIdRef.current, newSessionId);
    }
    if (sessionIdRef.current) {
      migrateComposerRef.current(sessionIdRef.current, newSessionId);
      // A turn link or jump naming the old id still finds this tab.
      useChatJumpStore.getState().noteRename(sessionIdRef.current, newSessionId);
    }
    setSessionId(newSessionId);
  }, []);
  const [providerOverride, setProviderId] = useState<string>(
    (metadata?.providerId as string) ?? "claude",
  );
  const providerId = !sessionId && preparation.providerId ? preparation.providerId : providerOverride;

  // Slash picker state
  const [slashItems, setSlashItems] = useState<SlashItem[]>([]);
  const [showSlashPicker, setShowSlashPicker] = useState(false);
  const [slashFilter, setSlashFilter] = useState("");
  const [slashSelected, setSlashSelected] = useState<SlashItem | null>(null);
  const [slashRecentNames, setSlashRecentNames] = useState<string[]>([]);

  // File picker state
  const [fileItems, setFileItems] = useState<FileNode[]>([]);
  const [showFilePicker, setShowFilePicker] = useState(false);
  const [fileFilter, setFileFilter] = useState("");
  const [fileSelected, setFileSelected] = useState<FileNode | null>(null);

  // Permission mode — per-session sticky, falls back to global default
  const [permissionMode, setPermissionMode] = useState<string | undefined>(
    (metadata?.permissionMode as string) ?? undefined,
  );
  /**
   * Whether prepare's fresh permission may replace the one this tab carries.
   *
   * Only a mode that came from the local cache (`permissionModeSource: "cache"`), or no
   * mode at all, is a placeholder for the server's answer. A mode the user picked by hand
   * ("user") or one the tab inherited from a session it already ran ("inherited" — a
   * design tab's `/clear` remounts this component with the previous session's mode still
   * in metadata) is a decision, and a fresh default must not quietly loosen it. A mode
   * with no recorded source predates the distinction and is kept for the same reason.
   * The source lives in metadata rather than in component state so it survives exactly
   * that remount; the ref covers a tab the panel store does not know.
   */
  const permissionChosenByUser = useRef(false);
  const permissionReplaceable = useCallback((): boolean => {
    if (permissionChosenByUser.current) return false;
    const current = (tabId ? currentTabMetadata(tabId) : undefined) ?? metadataRef.current;
    return !current?.permissionMode || current.permissionModeSource === "cache";
  }, [tabId]);
  /** The chat a hand-picked mode was chosen for, so a reconnect greeting does not undo it. */
  const modePickedForSession = useRef<string | null | undefined>(undefined);
  /** `useChat`'s sender for the pick, set once the hook below has run. */
  const sendPermissionModeRef = useRef<((mode: string) => void) | null>(null);
  const handleModeChange = useCallback((mode: string) => {
    permissionChosenByUser.current = true;
    modePickedForSession.current = sessionId;
    setPermissionMode(mode);
    if (tabId) patchTabMetadata(tabId, { permissionMode: mode, permissionModeSource: "user" });
    // A chat that exists takes the mode now, its running turn included; a draft carries it on its first message.
    if (sessionId) sendPermissionModeRef.current?.(mode);
  }, [tabId, sessionId]);
  useEffect(() => {
    if (!preparation?.pending && !sessionId && metadata?.providerId) {
      setProviderId(metadata.providerId as string);
      setPermissionMode(metadata.permissionMode as string | undefined);
    }
  }, [preparation?.pending, metadata?.providerId, metadata?.permissionMode, sessionId]);

  // Pending message to send after WS connects (replaces unreliable setTimeout).
  // `draftId` is the draft it was composed under, deleted only once the message has
  // really been handed to the socket; until then that row is the only other copy.
  const pendingSendRef = useRef<{
    content: string;
    draftId: string;
    permissionMode?: string;
    images?: Array<{ data: string; mediaType: string }>;
    imagePaths?: string[];
    mediaPaths?: string[];
    replyTo?: ReplyReference | null;
    turnRefs?: TurnReference[] | null;
    taskRefs?: string[] | null;
  } | null>(null);
  const pendingSendTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Drag-and-drop state
  const [isDragging, setIsDragging] = useState(false);
  const [externalFiles, setExternalFiles] = useState<File[] | null>(null);
  const [externalPaths, setExternalPaths] = useState<string[] | null>(null);
  const [disambiguateItems, setDisambiguateItems] = useState<FileNode[] | null>(null);
  const dragCounterRef = useRef(0);

  // Use tab's own project, not global activeProject (keep-alive: hidden tabs must not react to switches)
  const projectName = (metadata?.projectName as string) ?? "";
  // A PPM Assistant chat: its virtual project answers only the chat routes, so everything here
  // that reaches a project's files, terminals, MCP sign-in or change review is left out.
  const assistant = isAssistantProject(projectName);
  // A manager chat's Tasks chip: its project's open tasks, while that project's task store is on.
  const tasksSummary = useManagerTasksSummary(assistant ? null : sessionId);
  const footerChipsRef = useScrollEdgeFades();

  // Spec mode: the workflow a new chat starts in, and the spec a chat is bound to (shown beside it).
  const [specStart, setSpecStartState] = useState<SpecStartChoice>(() => specStartFromMetadata(metadata));
  const setSpecStart = useCallback((next: SpecStartChoice) => {
    setSpecStartState(next);
    if (tabId) patchTabMetadata(tabId, { specStart: next });
  }, [tabId]);
  const specBinding = useSessionSpec(designSlug ? "" : projectName, sessionId);
  const specState = useSpec(projectName, specBinding?.slug ?? null);
  // A binding to a spec whose folder no longer exists is no spec: no pane, no chip, and Start here is offered again.
  const specGone = specBinding ? specState.missing : false;
  const isMobileLayout = useIsMobile();
  const [specPaneOpen, setSpecPaneOpen] = useState(() => !isMobileLayout);
  // Opening a spec from the sidebar shows its pane even when this chat was already open with it closed.
  useEffect(() => {
    if (!sessionId) return;
    if (takeSpecPaneRequest(sessionId)) setSpecPaneOpen(true);
    const onRequest = (e: Event) => {
      if ((e as CustomEvent<{ sessionId: string }>).detail?.sessionId === sessionId && takeSpecPaneRequest(sessionId)) setSpecPaneOpen(true);
    };
    window.addEventListener(SPEC_PANE_EVENT, onRequest);
    return () => window.removeEventListener(SPEC_PANE_EVENT, onRequest);
  }, [sessionId]);
  // The session's title is known further down; starting a spec in an existing chat names it after it.
  const specTitleRef = useRef("");
  const startSpecHere = useCallback(async (choice: SpecStartChoice) => {
    const body = specStartBody(choice, specTitleRef.current || "Spec");
    if (!body || !sessionId) return;
    try {
      await specsApi.create(projectName, { ...body, sessionId });
      setSpecPaneOpen(true);
    } catch (e) {
      toast.error("Could not start the spec", { description: (e as Error).message });
    }
  }, [projectName, sessionId]);
  const specWorkflow = useMemo<SpecWorkflowState>(() => ({
    choice: specStart,
    setChoice: setSpecStart,
    locked: !!sessionId || !!designSlug,
    boundTitle: specState.spec?.title ?? null,
    boundChecks: specState.spec?.checks ?? null,
    onTogglePane: () => setSpecPaneOpen((v) => !v),
    paneOpen: specPaneOpen,
    onStartHere: sessionId && !designSlug && (specBinding === null || specGone) ? startSpecHere : undefined,
  }), [specStart, setSpecStart, sessionId, designSlug, specState.spec?.title, specState.spec?.checks, specPaneOpen, specBinding, specGone, startSpecHere]);

  /**
   * Every sessionless chat tab (new, `/clear`, a design's chat, a reload mid-resolution)
   * fires one `/chat/prepare`, kept per tab id by the prepare client. Started from a lazy
   * state initializer — during this component's first render, not inside an effect —
   * because a child's own mount effect (the composer's slash-item load, a few lines of
   * JSX down) would otherwise run first and never get the chance to join it: on mount,
   * effects fire child-before-parent, but a component's own render always completes, for
   * its whole subtree, before any of them run at all.
   *
   * Once per mounted instance, never per render: a re-render after the client's join
   * window must not POST again. A remount only prepares again when this sessionless
   * stretch was never prepared successfully, and the pick is skipped whenever the tab
   * already holds a claim, so one tab never consumes two accounts.
   */
  useState(() => {
    if (!tabId || sessionId || !projectName || isPrepared(tabId)) return null;
    const pendingOnOpen = metadata?.providerPending === true;
    const openedOn = pendingOnOpen ? undefined : metadata?.providerId as string | undefined;
    const claimedFor = typeof metadata?.pickedAccountId === "string" ? metadata.pickedAccountProvider : undefined;
    startPrepare(tabId, projectRefForName(projectName), {
      ...(pendingOnOpen
        ? { focusedProvider: metadata?.focusedProviderOnOpen as string | undefined }
        : { providerId: openedOn }),
      // A pending tab does not know its provider yet, so any claim it carries counts.
      skipPick: claimedFor !== undefined && (pendingOnOpen || claimedFor === openedOn),
    });
    return null;
  });

  // Once the tab has a session nothing may join its old prepare again — a design tab's
  // `/clear` remounts under this same tab id, and would otherwise restore the draft that
  // was just sent along with the settings it was prepared with.
  useEffect(() => {
    if (tabId && sessionId) forgetPrepare(tabId);
  }, [tabId, sessionId]);

  // The chip shown before any message is sent should reflect the account's real
  // permission as soon as prepare answers, not only once the user finally sends —
  // unless the mode the tab carries is a decision rather than a cached default.
  useEffect(() => {
    if (!tabId || sessionId) return;
    const prepared = getPrepare(tabId);
    if (!prepared) return;
    let cancelled = false;
    prepared.then((result) => {
      if (cancelled || !permissionReplaceable()) return;
      const fresh = newChatPermissionMode(result.settings, result.providerId) ?? "bypassPermissions";
      if (fresh !== metadataRef.current?.permissionMode) {
        setPermissionMode(fresh);
        patchTabMetadata(tabId, { permissionMode: fresh, permissionModeSource: "cache" });
      }
    }).catch(() => {});
    return () => { cancelled = true; };
  }, [tabId, sessionId, permissionReplaceable]);

  useDesignSessionRedirect({ tabId, sessionId, designSlug, projectName, providerId });
  const updateTab = useTabStore((s) => s.updateTab);

  // Usage runs independently — auto-refreshes on interval. Scoped to this session so the
  // account shown is the one bound to it, not whichever session ran most recently.
  const { usageInfo, usageLoading, lastFetchedAt, refreshUsage, reloadUsage } =
    useUsage(projectName, providerId, sessionId ?? undefined,
      metadata?.pickedAccountProvider === providerId ? metadata?.pickedAccountId as string | undefined : undefined,
      !preparation?.pending, tabId);

  // Draft auto-save/restore
  const { draft, draftLoading, saveDraft, clearDraft, cancelPendingSave, moveDraft, forgetLoadedDraft } = useDraft(projectName, sessionId, tabId);

  const replyOwner = JSON.stringify([projectName, sessionId, providerId]);
  // A fork opens with its message as stored. As with an edit, the body goes in the composer
  // (`forkDraft`) and the quote becomes a reply in this conversation, which the fork copied the
  // quoted message into.
  const [replySelection, setReplySelection] = useState<{ owner: string; reply: ReplyReference | null } | null>(() => {
    const forkedReply = decodeMessageBlocks((metadata?.pendingMessage as string | undefined) ?? "").replyTo;
    return forkedReply && sessionId ? { owner: replyOwner, reply: { ...forkedReply, sessionId } } : null;
  });
  const heldReply = replySelection?.owner === replyOwner ? replySelection.reply : draft?.replyTo ?? null;
  // Only a reply into this conversation is one. The server refuses any other on every send,
  // and each refusal hands it back to this composer, so a reply that reached a draft from
  // another conversation would otherwise never let the text go out.
  const replyTo = heldReply?.sessionId === sessionId && heldReply.providerId === providerId ? heldReply : null;
  const replyToRef = useRef(replyTo);
  replyToRef.current = replyTo;
  const [replyChangeSignal, setReplyChangeSignal] = useState(0);
  // Turn chips live beside the reply, under the same owner: a fork opens with the chips of the
  // message it was forked at, and a draft keeps them as the message's own block.
  const turnChips = useComposerTurnRefs({
    owner: replyOwner,
    draftRefs: draft?.turnRefs,
    initialRefs: sessionId ? decodeMessageBlocks((metadata?.pendingMessage as string | undefined) ?? "").turnRefs : null,
  });
  const turnRefsRef = turnChips.refsRef;
  const replaceTurnChips = turnChips.replace;
  const mergeTurnChips = turnChips.merge;
  // The task the chat was opened from ("Open chat" on a task), kept in the tab's metadata until
  // the next message takes it: that message tells the AI which task it is about.
  const taskChips = useMemo(() => readTaskChips(metadata), [metadata]);
  const taskChipsRef = useRef(taskChips);
  taskChipsRef.current = taskChips;
  /**
   * The chips the last send took, put back if the server refuses that message. A refusal comes
   * at once, so they are kept only briefly: a later refusal of another message must not bring
   * back chips whose message went through.
   */
  const lastSentTaskChipsRef = useRef<ComposerTaskChip[] | null>(null);
  const lastSentTaskChipsTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const rememberSentTaskChips = useCallback((chips: ComposerTaskChip[] | null) => {
    lastSentTaskChipsRef.current = chips;
    if (lastSentTaskChipsTimer.current) clearTimeout(lastSentTaskChipsTimer.current);
    lastSentTaskChipsTimer.current = chips ? setTimeout(() => { lastSentTaskChipsRef.current = null; }, SENT_TASK_CHIPS_KEEP_MS) : null;
  }, []);
  useEffect(() => () => { if (lastSentTaskChipsTimer.current) clearTimeout(lastSentTaskChipsTimer.current); }, []);
  const removeTaskChip = useCallback((taskId: string) => {
    if (tabId) setTaskChips(tabId, taskChipsRef.current.filter((c) => c.taskId !== taskId));
  }, [tabId]);
  // The composer's voice message as the draft keeps it. Seeded from the loaded draft, so a typed
  // change saved before the composer reports anything does not drop a voice it is restoring.
  const voiceDraftRef = useRef<StoredVoiceDraft | null>(null);
  useEffect(() => { voiceDraftRef.current = draft?.voice ?? null; }, [draft]);
  const loadedDraftRef = useRef(draft);
  loadedDraftRef.current = draft;
  /** Everything the draft keeps besides the text, as it stands now. */
  // The queued message the composer's text edits, kept with the draft (set from `useQueuedEdit` below).
  const queuedEditLinkRef = useRef<QueuedEditLink | null>(null);
  const draftBlocks = useCallback(() => ({ replyTo: replyToRef.current, turnRefs: turnRefsRef.current, voice: voiceDraftRef.current, queuedEdit: queuedEditLinkRef.current }), [turnRefsRef]);
  const composerDraftRef = useRef<{ owner: string; text: string; observed?: boolean; attachments?: DraftAttachment[] }>({ owner: replyOwner, text: "" });
  const rejectedSendRef = useRef<(event: { content: string; replyTo?: ReplyReference | null; turnRefs?: TurnReference[] | null; message: string }) => void>(() => {});
  const replyTransportOptions = useMemo(() => ({
    onMessageRejected: (event: { content: string; replyTo?: ReplyReference | null; turnRefs?: TurnReference[] | null; message: string }) => rejectedSendRef.current(event),
  }), []);
  const selectReply = useCallback((reply: ReplyReference | null) => {
    replyToRef.current = reply;
    setReplySelection({ owner: replyOwner, reply });
    setReplyChangeSignal((signal) => signal + 1);
  }, [replyOwner]);
  const handleReply = useCallback((reply: ReplyReference) => selectReply(reply), [selectReply]);
  const handleCancelReply = useCallback(() => selectReply(null), [selectReply]);
  migrateComposerRef.current = (oldSessionId, newSessionId) => {
    if (oldSessionId === newSessionId) return;
    const selected = replyToRef.current;
    const migrated = selected?.sessionId === oldSessionId ? { ...selected, sessionId: newSessionId } : selected;
    const nextOwner = JSON.stringify([projectName, newSessionId, providerId]);
    const current = composerDraftRef.current;
    const refs = turnRefsRef.current;
    if (current.owner === replyOwner && (current.text || current.attachments?.length || migrated || refs.length || voiceDraftRef.current)) {
      saveDraft(current.observed ? current.text : draft?.content ?? current.text, current.attachments ?? draft?.attachments, { replyTo: migrated, turnRefs: refs, voice: voiceDraftRef.current });
      cancelPendingSave();
    }
    moveDraft(newSessionId);
    replyToRef.current = migrated;
    setReplySelection({ owner: nextOwner, reply: migrated });
    turnChips.moveTo(nextOwner);
    composerDraftRef.current = { ...current, owner: nextOwner };
  };


  // Persist sessionId, providerId, and permissionMode to tab metadata.
  //
  // The claimed account is dropped at the same moment: once a session exists, its binding
  // is the only account that matters, and it is the one the server re-routes when an
  // account goes bad. Keeping the tab's copy alongside it would give the chip a second,
  // staler answer to the same question.
  //
  // Merged into the metadata the store holds now, never the `metadata` prop: the prop is
  // whatever this component last rendered with, and spreading it back would revert keys a
  // host (a design tab) or the panel store wrote in the meantime.
  //
  // A mode a session ran with is no longer a cached default: if this tab goes sessionless
  // again (a design `/clear`), its next session keeps it rather than taking prepare's.
  useEffect(() => {
    if (!tabId || !sessionId) return;
    const source = currentTabMetadata(tabId)?.permissionModeSource === "user" ? "user" : "inherited";
    patchTabMetadata(tabId, {
      sessionId,
      providerId,
      permissionMode,
      permissionModeSource: permissionMode ? source : undefined,
      pickedAccountId: undefined,
      pickedAccountLabel: undefined,
      pickedAccountProvider: undefined,
    });
  }, [sessionId, providerId, permissionMode]); // eslint-disable-line react-hooks/exhaustive-deps

  /**
   * The tab's icon is this provider's logo, and the effect above only persists
   * the provider once a session exists — which is after the provider can no
   * longer be changed. Without this, a Codex or Cursor chat wears the Claude
   * logo for as long as its first message is being written.
   */
  const handleProviderChange = useCallback((id: string) => {
    setProviderId(id);
    if (tabId) patchTabMetadata(tabId, { providerId: id });
  }, [tabId]);

  /** The account this tab claimed while it had no session yet, and who it was claimed from. */
  const pickedAccountId = metadata?.pickedAccountId as string | undefined;
  const pickedAccountLabel = metadata?.pickedAccountLabel as string | undefined;
  const pickedAccountProvider = metadata?.pickedAccountProvider as string | undefined;
  // A tab with no session can still switch provider, and accounts do not cross that line.
  // Without this the claim from the old provider survives the switch and the chip names a
  // Codex account on a Claude chat — confidently, and wrongly.
  const claimMatchesProvider = Boolean(pickedAccountId) && pickedAccountProvider === providerId;

  /**
   * Claim an account the moment the tab opens, instead of at the first message.
   *
   * A tab with no session has no WebSocket and no row anywhere, so there is nothing
   * server-side to hang this on. The tab's own metadata is the natural home: it is
   * persisted with the panel layout, so the claim survives a reload, and it is discarded
   * with the tab, which is exactly the lifetime asked for.
   *
   * Guarded on `pickedAccountId` being absent, not merely on having no session. Without
   * that, every reload would claim a fresh account and the tab would keep changing its
   * mind about who is answering. The claim is consumed — several tabs opened in a row
   * deliberately spread across the pool, and are allowed to collide.
   */
  const ensureAccountClaim = useChatAccountClaim(tabId, providerId,
    !sessionId && !preparation?.pending && !claimMatchesProvider);

  /**
   * Move this chat onto an account the user picked in the panel.
   *
   * Two destinations, one for each half of a tab's life. Before the first message there is
   * no session, so the choice replaces the tab's claim and is redeemed when the session is
   * created. After that the session's binding is the only thing that decides, so it is
   * written directly. Both end up in the same place — this is the same path the automatic
   * route uses, not a parallel one.
   */
  const handleSelectAccount = useCallback(async (accountId: string, label: string | null): Promise<string | null> => {
    if (sessionId) {
      try {
        await api.put(`${projectUrl(projectName)}/chat/sessions/${sessionId}/account`, { accountId });
        // Say it locally too. The panel marks the serving card from this state, and the only
        // other source is the usage endpoint on a two-minute poll — so without this the badge
        // sits on the old account long after the switch, which reads as the button not working.
        setServingAccount({ id: accountId, label });
        // The header chip reports the account BOUND to this session, and that binding has
        // just changed — so re-read it now instead of leaving the chip on the previous
        // account's figures for up to the two-minute poll. Before the first message a
        // session has no binding at all, so those figures were blank, and the chip sat at
        // "--%" beside a panel already showing the chosen account's quota.
        void reloadUsage();
        // Switching costs a full prompt-cache write, so it is worth saying out loud rather
        // than letting the chip quietly change.
        toast.success("This chat will use the selected account from the next message.");
      } catch (e) {
        // Returned rather than toasted: the panel shows it beside the cards, which is where
        // the user just clicked and where the account they picked is still on screen.
        return (e as Error).message || "Could not switch account";
      }
      return null;
    }
    if (!tabId) return null;
    patchTabMetadata(tabId, { pickedAccountId: accountId, pickedAccountLabel: label, pickedAccountProvider: providerId });
    return null;
  }, [sessionId, projectName, tabId, metadata, providerId, updateTab, reloadUsage]); // eslint-disable-line react-hooks/exhaustive-deps

  /**
   * The account this chat is on, as far as the UI can tell.
   *
   * One piece of state with two writers, and last write wins — which is the right answer
   * chronologically. The stream writes it whenever a turn reports who served (including a
   * forced switch), and the manual picker writes it the moment the server accepts a choice.
   * Deriving it instead from the polled usage endpoint is what made the badge lag two
   * minutes behind a switch the user had just made.
   */
  const [servingAccount, setServingAccount] = useState<{ id: string; label: string | null } | null>(null);

  const tourTabActive = usePanelStore((state) => Object.values(state.panels).some((panel) => panel.activeTabId === tabId));
  const observeAttempt = useCallback((event: ChatAttemptEvent) => {
    if (!tabId) return;
    const visible = !document.hidden && Object.values(usePanelStore.getState().panels).some((panel) => panel.activeTabId === tabId);
    const types = { started: "chat-started", succeeded: "chat-succeeded", failed: "chat-failed", session: "chat-session" } as const;
    window.dispatchEvent(new CustomEvent("ppm:onboarding-evidence", {
      detail: { ...event, type: types[event.type], projectName, tabId, visible },
    }));
  }, [projectName, tabId]);

  const {
    messages,
    renderedMessages,
    expandCompact,
    isCompactExpanded,
    dismissMessage,
    clearErrors,
    messagesLoading,
    versionMap,
    hasOlderHistory,
    loadOlderHistory,
    userOrdinalOffset,
    historyPredecessorId,
    isStreaming,
    phase,
    isReconnecting,
    connectingElapsed,
    pendingApproval,
    contextWindowPct,
    compactStatus,
    promptCache,
    mcpNeedsAuth,
    turnStop,
    runOutcome,
    aiApprovedMarks,
    promptSuggestion,
    nextStep,
    sessionPermission,
    boundPermissionMode,
    statusMessage,
    sessionTitle,
    liveAccount,
    model,
    setModel,
    effort,
    setEffort,
    effortStatus: sessionEffortStatus,
    thinking,
    setThinking,
    turnSettings,
    sendMessage,
    respondToApproval,
    sendPermissionMode,
    cancelStreaming,
    reconnect,
    refetchMessages,
    isConnected,
    teamActivity,
    teamMessages,
    markTeamRead,
    bashPartialOutput,
    backgroundShells,
    killBackgroundShell,
    liveTasks,
    stopBackgroundTask,
    backgroundTool,
    worktree,
    worktreeWanted,
    setWorktreeWanted,
    queuedMessages,
    takeBackQueued,
    startQueuedEdit,
    cancelQueuedEdit,
    queuedEditRefused,
    sendQueuedNow,
    takenBack,
    clearTakenBack,
    suggestion,
    sendSuggestionFeedback,
  } = useChat(sessionId, providerId, projectName, handleSessionMigrated, observeAttempt, replyTransportOptions);
  const queuedEdit = useQueuedEdit({
    queue: queuedMessages, draftReady: !draftLoading, draftLink: draft?.queuedEdit,
    refused: queuedEditRefused, start: startQueuedEdit, stop: cancelQueuedEdit,
  });
  queuedEditLinkRef.current = queuedEdit.link;
  // The draft keeps the link as it changes (an edit begun, given up, taken back), not only on the next keystroke.
  const savedEditLinkRef = useRef<string | null>(null);
  useEffect(() => {
    const key = queuedEdit.link ? `${queuedEdit.link.id}@${queuedEdit.link.since}` : null;
    if (key === savedEditLinkRef.current) return;
    const first = savedEditLinkRef.current === null && key !== null && draft?.queuedEdit?.id === queuedEdit.link?.id;
    savedEditLinkRef.current = key;
    const current = composerDraftRef.current;
    if (first || (!key && !current.text)) return;
    saveDraft(current.observed ? current.text : draft?.content ?? current.text, current.attachments ?? draft?.attachments, draftBlocks());
  }, [queuedEdit.link, draft, saveDraft, draftBlocks]);
  const chatRootRef = useRef<HTMLDivElement>(null);
  const [openUsageSignal, setOpenUsageSignal] = useState(0);
  const [findSignal, setFindSignal] = useState(0);
  useEscapeStopsTurn(chatRootRef, isStreaming, cancelStreaming);
  sendPermissionModeRef.current = sendPermissionMode;
  // Servers a call of this chat was refused for: its sign-in bar names them even when hidden there.
  const mcpSignInNotices = useMcpSignInNoticesFor(assistant ? null : sessionId);

  // The chat's stored mode replaces whatever this tab carries, so the chip shows the mode the
  // chat really runs in and the next send repeats it rather than overwriting it. The metadata
  // effect above then records it as the session's own ("inherited").
  useEffect(() => {
    const adopt = storedPermissionToAdopt(sessionPermission, sessionId, permissionMode, modePickedForSession.current);
    // A change made from outside the tab overrides an earlier pick here; a later pick wins again.
    if (sessionPermission?.changedElsewhere && sessionPermission.sessionId === sessionId) modePickedForSession.current = undefined;
    if (adopt) setPermissionMode(adopt);
  }, [sessionPermission, sessionId]); // eslint-disable-line react-hooks/exhaustive-deps
  const chipPermissionMode = shownPermissionMode(permissionMode, sessionPermission, sessionId);

  // Shared by the ··· menu's Reload messages and the connection chip's Retry.
  const reloadChat = useCallback(() => {
    if (!isConnected) reconnect();
    refetchMessages();
  }, [isConnected, reconnect, refetchMessages]);
  // What the footer says about the socket: nothing for a quick reconnect, then "Reconnecting…",
  // then "Connection lost · Retry". The composer's placeholder follows the same stages.
  const { stage: connectionStage, restart: restartReconnect } = useReconnectIndicator(isReconnecting);
  const retryConnection = useCallback(() => {
    restartReconnect();
    reloadChat();
  }, [restartReconnect, reloadChat]);

  // A chat with no session has had no `session_state`, so its chip would read "Model": until one
  // arrives it shows the provider's default model and effort, which its first message runs on
  // unless something is picked (only picks are sent, `turnSettings`).
  const providerDefaults = !sessionId && !preparation.pending
    ? readChatPreparationSettings()?.providers[preparation.providerId ?? providerId ?? "claude"]
    : undefined;
  const shownModel = model ?? providerDefaults?.model ?? null;
  const shownEffort = effort ?? providerDefaults?.effort ?? null;

  const effortStatus = useEffortStatus({
    projectName,
    // Not while the provider is still a guess: the answer would be about another provider.
    providerId: preparation.pending ? undefined : preparation.providerId ?? providerId,
    model: shownModel,
    sessionStatus: sessionEffortStatus,
  });

  // An Assistant session has no project to review changes against: no session keeps both hooks idle.
  const reviewSessionId = minimalMode || assistant ? null : sessionId;
  const sessionChanges = useSessionFileChanges({ projectName, sessionId: reviewSessionId, messages, isStreaming });
  // Each turn's change tray answers the same list the bar shows.
  const { value: sessionChangesValue, openReview } = useSessionChangesValue({
    projectName, sessionId: reviewSessionId, title: sessionTitle || undefined, providerId, changes: sessionChanges,
  });

  // `model`/`effort`/`thinking` are what change when a pick does; the picks sent are read
  // through `turnSettings`, which leaves out whatever the user has not chosen.
  const firstMessagePicks = useMemo(() => turnSettings(), [turnSettings, model, effort, thinking]);
  const touchPrewarm = useChatPrewarm({
    // Not while the provider is still being resolved: the process would start for a guess.
    // Nor for the Assistant: a warm spare is started without its instructions and policy.
    enabled: !sessionId && !designSlug && !assistant && tourTabActive && !!projectName && !preparation.pending,
    projectName,
    providerId,
    permissionMode,
    accountId: claimMatchesProvider ? pickedAccountId : undefined,
    picks: firstMessagePicks,
  });

  useEffect(() => {
    // The composer is mounted while the provider is still being resolved, and that can fail
    // ("Could not load chat settings"): the chat counts as open for the tour only once it can be used.
    if (!tabId || !tourTabActive || draftLoading || isStreaming || preparation.pending) return;
    const announce = () => window.dispatchEvent(new CustomEvent("ppm:onboarding-evidence", {
      detail: { type: "chat-opened", projectName, tabId, sessionId, visible: !document.hidden },
    }));
    announce();
    window.addEventListener("ppm:onboarding-refresh", announce);
    return () => window.removeEventListener("ppm:onboarding-refresh", announce);
  }, [tabId, projectName, sessionId, tourTabActive, draftLoading, isStreaming, preparation.pending]);

  // The stream's report is the second writer. A turn that ran — or was forced onto another
  // account mid-flight — is ground truth, and it arrives after whatever the picker last said.
  useEffect(() => {
    if (liveAccount) setServingAccount(liveAccount);
  }, [liveAccount]);

  // Automatic rotation keeps the same session id, so useUsage's polling scope
  // does not change. Re-read its binding as soon as the stream names an account.
  const liveAccountId = liveAccount?.id;
  useEffect(() => {
    if (liveAccountId) void reloadUsage();
  }, [liveAccountId, reloadUsage]);

  // A different conversation has a different account; carrying this one's over would label
  // it wrongly until the next turn corrected it.
  useEffect(() => { setServingAccount(null); }, [sessionId]);


  // Teammates keep working long after their spawn card scrolled away — a resume
  // arrives by SendMessage and writes no card at all. Poll the roster whenever this
  // session has a team so the working bar below the conversation stays truthful.
  const primaryTeam = teamActivity?.teamNames?.[0] ?? "";
  const { members: teamMembers } = useTeamActivityFeed(primaryTeam, !!primaryTeam);

  // Identity every Agent/Task card's one-line summary reads to open its session window —
  // memoized so a card's context read doesn't churn on every unrelated re-render.
  const agentSessionIdentity = useMemo(
    () => ({ projectName, providerId: normalizeProviderId(providerId), sessionId: sessionId ?? "" }),
    [projectName, providerId, sessionId],
  );

  // Auto-clear notification badge when this tab is active and document is visible.
  // Checks ALL panels (not just focused) so split-panel scenarios also clear.
  useEffect(() => {
    if (!sessionId || !tabId) return;
    const maybeClear = () => {
      if (document.hidden) return;
      const { panels } = usePanelStore.getState();
      const isActive = Object.values(panels).some((p) => p.activeTabId === tabId);
      if (!isActive) return;
      // Manual "mark as unread" stays sticky while the tab is active; only the explicit
      // clear-on-(re)select path (handleSelectSession / tab onSelect) clears it.
      if (useNotificationStore.getState().notifications.get(sessionId)?.manual) return;
      useNotificationStore.getState().clearForSession(sessionId);
    };
    maybeClear();
    document.addEventListener("visibilitychange", maybeClear);
    const unsub = usePanelStore.subscribe(maybeClear);
    // Also auto-clear when notification store changes (cross-tab broadcast may add for active session)
    const unsub2 = useNotificationStore.subscribe(maybeClear);
    return () => {
      document.removeEventListener("visibilitychange", maybeClear);
      unsub();
      unsub2();
    };
  }, [sessionId, tabId]);

  // Update tab title when SDK summary arrives. A design tab is named after its design, not
  // after whichever of its sessions happens to be open, and the Assistant tab after itself.
  useEffect(() => {
    if (tabId && sessionTitle && !designSlug && !assistant) {
      updateTab(tabId, { title: sessionTitle });
    }
    if (sessionId && projectName && sessionTitle) {
      useSessionListStore.getState().renameSession(projectRefForName(projectName), sessionId, sessionTitle);
    }
  }, [sessionTitle]); // eslint-disable-line react-hooks/exhaustive-deps

  // Pending fork message — show in input for user to edit, not auto-send
  const [forkDraft, setForkDraft] = useState<string | undefined>(() => {
    const pending = metadata?.pendingMessage as string | undefined;
    return pending === undefined ? undefined : decodeMessageBlocks(pending).content;
  });

  // "Build in new chat" hands a design screenshot over as a data URL on the tab's own
  // metadata (never a live event: there is no mounted composer yet for a brand new tab). It
  // is fed through `externalFiles`, the same drop path a screenshot dragged in by hand would
  // take, so the upload, thumbnail and inline-image handling are exactly the drop code path's
  // rather than a second copy of it. Cleared right away: attaching it needs no session.
  useEffect(() => {
    const dataUrl = metadata?.pendingAttachmentDataUrl as string | undefined;
    if (!dataUrl || !tabId) return;
    patchTabMetadata(tabId, { pendingAttachmentDataUrl: undefined, pendingAttachmentName: undefined });
    const name = (metadata?.pendingAttachmentName as string | undefined) || "screenshot.jpg";
    fetch(dataUrl)
      .then((r) => r.blob())
      .then((blob) => {
        setExternalFiles([new File([blob], name, { type: blob.type || "image/jpeg" })]);
        setTimeout(() => setExternalFiles(null), 100);
      })
      .catch(() => { /* best effort: the draft still opens, just without the screenshot attached */ });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // True from the moment an edit is submitted until the forked session starts
  // responding. Drives a "working" indicator so the ~10s fork + codex connect
  // doesn't leave the user staring at a frozen screen. (No optimistic message
  // echo — appending it to the still-visible source transcript would render the
  // edit in the wrong place; the real message appears once the fork loads.)
  const [editForking, setEditForking] = useState(false);
  // Covers session creation AND the wait for its socket greeting. Streaming
  // starts only after the queued first message reaches that socket.
  const [firstSendPending, setFirstSendPending] = useState(false);
  const [firstSendPreview, setFirstSendPreview] = useState<{ content: string; timestamp: string } | null>(null);
  const firstSendAttempt = useRef(0);
  const firstSendLocked = useRef(false);
  const firstSendContent = useRef<string | null>(null);

  /**
   * A message that could not be sent, on its way back into the composer. A nonce
   * rather than the bare string: the text is often identical to the draft the
   * composer was prefilled with, and a value that does not change applies nothing.
   */
  const [restore, setRestore] = useState<{ text: string; nonce: number; replace?: boolean; clear?: boolean } | null>(null);
  // Cancel edit: the queued message stays as it was, so its edited text leaves the composer (sending it would add both).
  const cancelQueuedEditAndClear = useCallback(() => {
    if (queuedEdit.cancel()) setRestore({ text: "", nonce: Date.now(), replace: true, clear: true });
  }, [queuedEdit.cancel]);

  // The next-message suggestion: ghost text in the desktop box, a chip in the context row on a
  // phone. Shown while the chat is idle and the box is empty — typing hides it and emptying the
  // box brings it back, as Claude Code does — until the next message replaces it. Only turning
  // suggestions off hides one for good. Feedback for one suggestion goes out once per action.
  const isMobile = useIsMobile();
  const [composerEmpty, setComposerEmpty] = useState(true);
  const [hiddenSuggestionId, setHiddenSuggestionId] = useState<string | null>(null);
  const feedbackSentRef = useRef<SuggestionFeedbackSent | null>(null);
  // Claude Code's own guess at the next prompt (`prompt_suggestion`) stands in when no PPM
  // suggestion came. It has no server record, so no feedback is sent for it.
  const claudePromptSuggestion = useMemo<ChatSuggestion | null>(
    () => (providerId === "claude" && promptSuggestion ? { id: `${CLAUDE_PROMPT_SUGGESTION_ID}${promptSuggestion}`, text: promptSuggestion } : null),
    [providerId, promptSuggestion],
  );
  // The next-step box under the last answer (ppm/155): its buttons send their label as a message, and while it shows
  // the suggestion stays hidden — the box's first reply is the AI's own pick for the same moment.
  const shownNextStep = nextStepToShow({ box: nextStep, idle: phase === "idle", disabled: firstSendPending || !!composerOverride || !isConnected });
  // Sent the way Continue under a stopped turn is: the label alone, in the chat's mode. The server withdraws the box.
  const sendNextStepReply = useCallback((label: string) => sendMessage(label, { permissionMode }), [sendMessage, permissionMode]);
  const shownSuggestion = shownNextStep ? null : suggestionToShow({
    suggestion: suggestion ?? claudePromptSuggestion,
    hiddenId: hiddenSuggestionId,
    idle: phase === "idle",
    composerEmpty,
    disabled: firstSendPending || !!composerOverride,
  });
  const settleSuggestion = useCallback((id: string, action: "used" | "dismissed") => {
    if (id.startsWith(CLAUDE_PROMPT_SUGGESTION_ID)) return;
    const next = feedbackToSend(feedbackSentRef.current, id, action);
    if (!next) return;
    feedbackSentRef.current = next;
    sendSuggestionFeedback(id, action);
  }, [sendSuggestionFeedback]);
  const handleSuggestionUsed = useCallback((id: string) => settleSuggestion(id, "used"), [settleSuggestion]);
  const handleSuggestionDismissed = useCallback((id: string) => settleSuggestion(id, "dismissed"), [settleSuggestion]);
  /** The phone chip: the text goes into the box through the same path a returned message takes. */
  const takeSuggestionFromChip = useCallback(() => {
    if (!shownSuggestion) return;
    settleSuggestion(shownSuggestion.id, "used");
    setRestore({ text: shownSuggestion.text, nonce: Date.now(), replace: true });
  }, [shownSuggestion, settleSuggestion]);
  const hideSuggestionAfterTurnOff = useCallback(() => {
    if (shownSuggestion) setHiddenSuggestionId(shownSuggestion.id);
  }, [shownSuggestion]);

  /**
   * Give an unsent message back to the user.
   *
   * The composer empties itself the moment Enter is pressed, and the first send of a
   * new tab still has a session to create and a socket to open before anything leaves
   * the browser. Whichever of those fails, the text goes back into the input — the
   * composer re-saves it as the draft so a reload keeps it — and the failure is said
   * out loud: a cleared input over an unchanged transcript reads as nothing having
   * happened at all.
   *
   * What comes back is the full message as it would have been sent, attachment
   * markers included. The files themselves are already uploaded and the markers name
   * them, so re-sending still hands the model every file; the composer has no way to
   * re-attach them as chips, and a picture-only message would otherwise come back as
   * nothing at all.
   */
  const restoreUnsentMessage = useCallback((content: string, reason: string) => {
    firstSendLocked.current = false;
    firstSendContent.current = null;
    setFirstSendPreview(null);
    setFirstSendPending(false);
    // Its reply and turn chips go back as a reply card and chips, never as text. The chips join
    // any pasted since, as the text joins what was typed since; one over the limit goes back as
    // its link, in the text.
    const decoded = decodeMessageBlocks(content);
    replyToRef.current = decoded.replyTo;
    setReplySelection({ owner: replyOwner, reply: decoded.replyTo });
    const overflow = mergeTurnChips(decoded.turnRefs);
    // A voice message comes back as its words: the marker and its file path in the box would be
    // sent as typed text, outside the transcript block. The recording itself cannot come back.
    const hadVoice = !!splitVoiceMessage(decoded.content).voice;
    const text = [voicePlainText(decoded.content), ...overflow.map((ref) => buildTurnLink(window.location.origin, ref))].filter(Boolean).join("\n");
    saveDraft(text, undefined, { replyTo: decoded.replyTo, turnRefs: turnRefsRef.current, voice: voiceDraftRef.current });
    setRestore({ text, nonce: Date.now() });
    toast.error("Message not sent", {
      description: `${reason} Your text is back in the input${hadVoice ? "; the voice message came back as its transcript, without the recording" : ""}.`,
    });
  }, [replyOwner, saveDraft, mergeTurnChips, turnRefsRef]);

  const removeQueued = useCallback((id: string) => takeBackQueued(id, true), [takeBackQueued]);

  // A queued message's text goes into the composer, its reply card and turn chips included, the way
  // Claude Code's Up puts queued messages back into the input. Answers the text put in.
  const putQueuedTextInComposer = useCallback((content: string) => {
    const decoded = decodeMessageBlocks(content);
    if (decoded.replyTo) {
      replyToRef.current = decoded.replyTo;
      setReplySelection({ owner: replyOwner, reply: decoded.replyTo });
    }
    const overflow = mergeTurnChips(decoded.turnRefs);
    const text = [decoded.content, ...overflow.map((ref) => buildTurnLink(window.location.origin, ref))].filter(Boolean).join("\n");
    if (text) setRestore({ text, nonce: Date.now() });
    return text;
  }, [replyOwner, mergeTurnChips]);

  // A queued message taken out by an older server's take-back.
  useEffect(() => {
    if (!takenBack) return;
    clearTakenBack();
    putQueuedTextInComposer(takenBack.content);
  }, [takenBack, clearTakenBack, putQueuedTextInComposer]);

  // Edit puts the message's text in the composer at once, from the queue this tab already has: the server's answer
  // can come after the person has typed or even sent, and text arriving then would join or follow the edit, so the
  // chat would get both. Only into an empty composer: text already there would mix two messages into one.
  const insertedEditRef = useRef<{ id: string; text: string } | null>(null);
  const beginQueuedEdit = useCallback((id: string) => {
    if (queuedEditBlocked(composerDraftRef.current.text)) {
      toast.info(QUEUED_EDIT_BLOCKED);
      return;
    }
    const entry = queuedMessages.find((m) => m.id === id);
    queuedEdit.begin(id);
    insertedEditRef.current = entry ? { id, text: putQueuedTextInComposer(entry.content) } : null;
  }, [queuedMessages, queuedEdit.begin, putQueuedTextInComposer]);
  // A refused edit (the AI is already reading the message): its text leaves the composer again if the person has not
  // changed it; changed, it stays, and the banner says Send adds it as a new message.
  useEffect(() => {
    const inserted = insertedEditRef.current;
    if (!queuedEditRefused || inserted?.id !== queuedEditRefused.id) return;
    insertedEditRef.current = null;
    if (composerDraftRef.current.text !== inserted.text) return;
    queuedEdit.dismiss();
    setRestore({ text: "", nonce: Date.now(), replace: true, clear: true });
  }, [queuedEditRefused, queuedEdit.dismiss]);

  rejectedSendRef.current = (event) => {
    // The task chips that went with it come back too, joining any added since.
    const sentTasks = lastSentTaskChipsRef.current;
    lastSentTaskChipsRef.current = null;
    if (sentTasks?.length && tabId) {
      setTaskChips(tabId, sentTasks.reduceRight((chips, chip) => withTaskChip(chips, chip), [...taskChipsRef.current]));
    }
    const current = composerDraftRef.current;
    const unsent = encodeMessageBlocks(event.content, { replyTo: event.replyTo, turnRefs: event.turnRefs });
    if ((current.owner !== replyOwner || (!current.text.trim() && !current.attachments?.length && !draft?.content.trim()))
      && !replyToRef.current && !turnChips.chips.length) {
      restoreUnsentMessage(unsent, event.message);
    } else {
      toast.error("Message not sent", { description: event.message, action: {
        label: "Restore", onClick: () => restoreUnsentMessage(unsent, event.message),
      } });
    }
  };

  /**
   * Drop a pending send that never got its socket; hand the text back.
   *
   * The draft it was composed under is cleared first: the composer re-saves the
   * restored text under the session the tab is on now, and leaving the old row
   * behind would prefill the next new tab with this message as well.
   */
  const abandonPendingSend = useCallback((reason: string) => {
    const preparingContent = firstSendContent.current;
    ++firstSendAttempt.current;
    firstSendLocked.current = false;
    setFirstSendPending(false);
    setFirstSendPreview(null);
    if (pendingSendTimerRef.current) { clearTimeout(pendingSendTimerRef.current); pendingSendTimerRef.current = null; }
    setEditForking(false);
    const pending = pendingSendRef.current;
    if (!pending) {
      if (preparingContent) restoreUnsentMessage(preparingContent, reason);
      return;
    }
    pendingSendRef.current = null;
    clearDraft(pending.draftId);
    restoreUnsentMessage(encodeMessageBlocks(pending.content, { replyTo: pending.replyTo, turnRefs: pending.turnRefs }), reason);
  }, [restoreUnsentMessage, clearDraft]);

  /**
   * Queue a message for the moment the (new) session's socket reports connected.
   * Bounded: a socket that never says hello would otherwise keep the text in a ref
   * with nothing on screen, for as long as the tab lives.
   */
  const queuePendingSend = useCallback((pending: NonNullable<typeof pendingSendRef.current>) => {
    pendingSendRef.current = pending;
    if (pendingSendTimerRef.current) clearTimeout(pendingSendTimerRef.current);
    pendingSendTimerRef.current = setTimeout(
      () => abandonPendingSend("The chat did not connect in time."),
      PENDING_SEND_TIMEOUT_MS,
    );
  }, [abandonPendingSend]);

  // Flush pending message once WS connects (replaces unreliable setTimeout)
  useEffect(() => {
    if (isConnected && pendingSendRef.current) {
      const { content, draftId, permissionMode: pm, images: pendingImages, imagePaths: pendingPaths, mediaPaths: pendingMedia, replyTo: pendingReply, turnRefs: pendingRefs, taskRefs: pendingTasks } = pendingSendRef.current;
      pendingSendRef.current = null;
      if (pendingSendTimerRef.current) { clearTimeout(pendingSendTimerRef.current); pendingSendTimerRef.current = null; }
      sendMessage(content, { permissionMode: pm, replyTo: pendingReply ?? undefined, ...(pendingRefs?.length && { turnRefs: pendingRefs }), ...(pendingTasks?.length && { taskRefs: pendingTasks }), ...(pendingImages?.length && { images: pendingImages }), ...(pendingPaths?.length && { imagePaths: pendingPaths }), ...(pendingMedia?.length && { mediaPaths: pendingMedia }) });
      firstSendLocked.current = false;
      firstSendContent.current = null;
      setFirstSendPreview(null);
      setFirstSendPending(false);
      clearDraft(draftId);
    }
  }, [isConnected, sendMessage, clearDraft]);

  // A closed tab takes its pending message with it; the timer must not fire into an
  // unmounted component.
  useEffect(() => () => {
    ++firstSendAttempt.current;
    if (pendingSendTimerRef.current) clearTimeout(pendingSendTimerRef.current);
  }, []);
  // Pending edit: when set, the next send forks at `anchorMsgId` and continues
  // in THIS tab (swap sessionId) instead of opening a new tab.
  // anchorMsgId = fork anchor (prev message); ownMsgId = the edited message itself (for highlight).
  const [editFork, setEditFork] = useState<{ anchorMsgId?: string; ownMsgId?: string } | null>(null);
  // Bumped to tell MessageInput to clear its textarea when an edit is cancelled.
  const [clearInputSignal, setClearInputSignal] = useState(0);
  // True while a same-tree version swap loads: versions share an identical prefix,
  // so we keep the stale transcript on screen (only the divergent tail visibly
  // changes) instead of flashing the full-screen loading state.
  const [staleSwap, setStaleSwap] = useState(false);
  const prevMsgsLoadingRef = useRef(false);
  useEffect(() => {
    // Reset only on the true→false transition — the swap render happens before
    // messagesLoading turns true, so resetting on any !loading would fire early.
    if (prevMsgsLoadingRef.current && !messagesLoading) setStaleSwap(false);
    prevMsgsLoadingRef.current = !!messagesLoading;
  }, [messagesLoading]);
  // The composer stays mounted from the first paint; drafts hydrate in the background.
  useEffect(() => {
    if (forkDraft && isConnected && sessionId && tabId) {
      // Clear from tab metadata once consumed
      patchTabMetadata(tabId, { pendingMessage: undefined });
    }
  }, [isConnected, sessionId]); // eslint-disable-line react-hooks/exhaustive-deps

  // Stop the "working" indicator once the forked session begins streaming (its
  // own activity UI takes over). Safety timeout covers a connect that never
  // arrives so the spinner can't get stuck forever.
  useEffect(() => {
    if (editForking && isStreaming) setEditForking(false);
  }, [editForking, isStreaming]);
  useEffect(() => {
    if (!editForking) return;
    const t = setTimeout(() => setEditForking(false), 60_000);
    return () => clearTimeout(t);
  }, [editForking]);

  const handleNewSession = useCallback((title?: string, clearedFrom?: string) => {
    if (onNewSession) {
      onNewSession(clearedFrom);
      return;
    }
    // The new tab starts from the global default like any new chat, so this tab's mode is
    // handed over only as a cached placeholder: it keeps the chip from opening blank, and
    // both the local cache (`openTab`) and the fresh prepare still replace it.
    useTabStore.getState().openTab({
      type: "chat",
      title: title || "AI Chat",
      metadata: {
        projectName, providerId,
        ...(permissionMode && { permissionMode, permissionModeSource: "cache" }),
        ...(clearedFrom && { clearedFrom }),
      },
      projectId: projectName || null,
      closable: true,
    });
  }, [projectName, providerId, permissionMode, onNewSession]);

  const handleSelectSession = useCallback((session: SessionInfo) => {
    // A message still waiting for its own session's socket must not ride the
    // connect of the one picked here: `isConnected` is session-scoped, so the flush
    // would fire on the selected conversation and post it there.
    abandonPendingSend("You switched to another chat before it connected.");
    setRestore(null);
    setForkDraft(undefined);
    setEditFork(null);
    setClearInputSignal((signal) => signal + 1);
    // A task chip was put here for the chat that was open; it is not about the one picked.
    if (tabId) setTaskChips(tabId, []);
    setSessionId(session.id);
    setProviderId(session.providerId);
    if (tabId && !designSlug && !assistant) updateTab(tabId, { title: session.title || "Chat" });
    // Immediately clear notification for the selected session
    useNotificationStore.getState().clearForSession(session.id);
  }, [tabId, updateTab, abandonPendingSend, designSlug, assistant]);

  /** Fork current session and open new tab with the forked session, resending userMessage */
  const handleFork = useCallback(async (userMessage: string, messageId?: string) => {
    if (!sessionId || !projectName) return;
    try {
      const { api, projectUrl } = await import("@/lib/api-client");
      const forked = await api.post<{ id: string; forkedFrom: string }>(
        `${projectUrl(projectName)}/chat/sessions/${sessionId}/fork?providerId=${providerId}`,
        { messageId },
      );
      // Titled by its body: the message as stored ends in its quote when it was a reply.
      const body = decodeMessageBlocks(userMessage).content;
      useSessionListStore.getState().upsertSession(projectRefForName(projectName), {
        id: forked.id, providerId, title: body.slice(0, 50), createdAt: new Date().toISOString(),
        // A fork keeps its design, so a design tab's history list still shows it.
        ...(designSlug && { designSlug }),
      });
      // A host that keeps the conversation in place takes the fork over; otherwise open a
      // new chat tab with the forked session — it will send userMessage on connect.
      if (onFork) {
        onFork({ sessionId: forked.id, providerId, pendingMessage: userMessage });
        return;
      }
      useTabStore.getState().openTab({
        type: "chat",
        title: `Fork: ${body.slice(0, 30)}`,
        metadata: {
          projectName, sessionId: forked.id, providerId, pendingMessage: userMessage,
          // The forked message's task comes back as a chip, as its reply and turn chips do.
          ...(decodeMessageBlocks(userMessage).taskRefs ? { [TASK_CHIP_META_KEY]: taskChipsFromRefs(decodeMessageBlocks(userMessage).taskRefs) } : {}),
        },
        projectId: projectName || null,
        closable: true,
      });
    } catch (e) {
      console.error("Fork failed:", e);
      // Backend returns 400 when upToMessageId is missing from source JSONL (ghost uuid
      // from interrupted streams, compaction edge cases). Surface to user instead of
      // silent failure / empty session.
      const msg = (e as Error)?.message || "Unknown error";
      toast.error("Cannot fork from this message", {
        description: msg.includes("not found") || msg.includes("Invalid upToMessageId")
          ? "The original message is no longer available in the session transcript. Try forking from a different message."
          : msg,
      });
    }
  }, [sessionId, projectName, providerId, onFork, designSlug]);

  /** Edit a user message: prefill input + arm same-tab fork on next send */
  const handleEdit = useCallback((userMessage: string, messageId?: string, ownMsgId?: string) => {
    const decoded = decodeMessageBlocks(userMessage);
    // The edited message is in this conversation, and so is what it quotes — including a
    // message copied in when this conversation was forked, whose quote names the one it came from.
    const reply = decoded.replyTo && sessionId ? { ...decoded.replyTo, sessionId } : decoded.replyTo;
    // A voice message is edited as its words; the recording is not sent again (as ArrowUp recall).
    const text = voicePlainText(decoded.content);
    setForkDraft(text);
    setRestore({ text, nonce: Date.now(), replace: true });
    replyToRef.current = reply;
    setReplySelection({ owner: replyOwner, reply });
    replaceTurnChips(decoded.turnRefs);
    if (tabId) setTaskChips(tabId, taskChipsFromRefs(decoded.taskRefs));
    setEditFork({ anchorMsgId: messageId, ownMsgId });
  }, [replyOwner, sessionId, replaceTurnChips, tabId]);

  /** Abandon an armed edit: disarm the fork, drop the prefill, clear the input. */
  const handleCancelEdit = useCallback(() => {
    setEditFork(null);
    setForkDraft(undefined);
    replyToRef.current = null;
    setReplySelection({ owner: replyOwner, reply: null });
    replaceTurnChips(null);
    if (tabId) setTaskChips(tabId, []);
    setEditForking(false);
    clearDraft();
    setClearInputSignal((n) => n + 1);
  }, [clearDraft, replyOwner, replaceTurnChips, tabId]);

  /** Fork at the edit anchor, swap THIS tab to the forked session, queue the edited message */
  const handleEditSend = useCallback(
    async (fullContent: string, anchorMsgId?: string, reply?: ReplyReference | null, turnRefs?: TurnReference[] | null, taskIds?: string[] | null) => {
      if (!fullContent.trim() || !sessionId || !projectName) return;
      // Surface a working indicator immediately — the fork API and the forked
      // session's codex connect can take ~10s; don't await in silence.
      setEditForking(true);
      try {
        // Bounded like session creation below, and with the same accepted cost: a
        // fork the server finished after the abort is a stray sibling in the tree.
        const forked = await api.post<{ id: string }>(
          `${projectUrl(projectName)}/chat/sessions/${sessionId}/fork?providerId=${providerId}&mode=edit`,
          { messageId: anchorMsgId },
          { signal: AbortSignal.timeout(SESSION_CREATE_TIMEOUT_MS) },
        );
        useSessionListStore.getState().upsertSession(projectRefForName(projectName), {
          id: forked.id, providerId, title: decodeMessageBlocks(fullContent).content.slice(0, 50), createdAt: new Date().toISOString(),
          ...(designSlug && { designSlug }),
        });
        // The tree gained a sibling. Swapping sessionId below refetches
        // /messages, which carries a fresh versionMap, so the switcher's n/m
        // counts update without any cache to invalidate.
        // Queue the edited message — flushed by the connect effect once the WS
        // reconnects to the forked session. The draft was composed under the
        // source session, so that is the one to clear when it goes. The edit continues in the
        // fork, so its reply is the fork's — sent beside the text, where the server checks it,
        // and handed back as the fork's if the queued message is dropped before it goes.
        queuePendingSend({ content: fullContent, draftId: sessionId, permissionMode, replyTo: reply && { ...reply, sessionId: forked.id }, turnRefs, taskRefs: taskIds?.length ? taskIds : null });
        moveDraft(forked.id);
        // Swap the current tab to the forked session (no new tab).
        setStaleSwap(true);
        if (tabId) patchTabMetadata(tabId, { sessionId: forked.id });
        setSessionId(forked.id);
        onBranchSwitch?.(sessionId, forked.id);
      } catch (e) {
        setEditForking(false);
        const msg = (e as Error)?.name === "TimeoutError"
          ? "The server did not answer in time."
          : (e as Error)?.message || "Unknown error";
        toast.error("Cannot edit from this message", {
          description: msg.includes("not found") || msg.includes("Invalid upToMessageId")
            ? "The original message is no longer available in the session transcript."
            : msg,
        });
        // The edited text was cleared from the composer on Enter — put it back.
        restoreUnsentMessage(encodeMessageBlocks(fullContent, { replyTo: reply, turnRefs }), msg);
      }
    },
    [sessionId, projectName, providerId, permissionMode, tabId, queuePendingSend, moveDraft, designSlug, restoreUnsentMessage, onBranchSwitch],
  );

  /** Swap THIS tab to another version's session (version switcher prev/next) */
  const handleSwitchVersion = useCallback(
    (targetSessionId: string) => {
      if (!targetSessionId || targetSessionId === sessionId) return;
      // Same as handleSelectSession: a queued edit must not land in the version switched to.
      abandonPendingSend("You switched to another version before it connected.");
      setRestore(null);
      setForkDraft(undefined);
      setEditFork(null);
      setClearInputSignal((signal) => signal + 1);
      setStaleSwap(true);
      if (tabId) patchTabMetadata(tabId, { sessionId: targetSessionId });
      setSessionId(targetSessionId);
      onBranchSwitch?.(sessionId, targetSessionId);
    },
    [sessionId, tabId, abandonPendingSend, onBranchSwitch],
  );

  const handleSend = useCallback(
    async (content: string, attachments: ChatAttachment[] = [], selectedReply?: ReplyReference | null, selectedRefs?: TurnReference[] | null, selectedTaskIds?: string[] | null, sendNow = false) => {
      const turnRefs = selectedRefs?.length ? selectedRefs : null;
      const taskRefs = selectedTaskIds?.length ? selectedTaskIds : null;
      const images = selectInlineImages(attachments);
      const fullContent = buildMessageWithAttachments(content, attachments, images);
      // Providers that take a file rather than a payload (codex) read these instead.
      const mediaPaths = providerId === "codex" ? attachments
        .filter((a) => a.serverPath && /\.(mp3|wav|m4a|ogg|mp4|mov|webm)$/i.test(a.name))
        .map((a) => a.serverPath!) : [];
      const voicePath = splitVoiceMessage(content).voice?.path;
      if (providerId === "codex" && voicePath && !mediaPaths.includes(voicePath)) mediaPaths.push(voicePath);
      const imagePaths = attachments.filter((a) => a.isImage && a.serverPath).map((a) => a.serverPath!);
      if (!fullContent.trim() && images.length === 0) return;

      if (!sessionId) {
        if (firstSendLocked.current) return;
        firstSendLocked.current = true;
        firstSendContent.current = encodeMessageBlocks(fullContent, { replyTo: selectedReply, turnRefs });
        const attempt = ++firstSendAttempt.current;
        // The text has left the loaded draft: a failure gives it back once, through `restore`.
        forgetLoadedDraft();
        setFirstSendPending(true);
        setFirstSendPreview({ content: fullContent, timestamp: new Date().toISOString() });
        try {
          const resolved = preparation?.pending ? await preparation.prepare() : null;
          if (attempt !== firstSendAttempt.current) return;
          const selectedProvider = resolved?.providerId ?? providerId;
          let selectedPermission = resolved?.permissionMode ?? permissionMode ?? preparation.permissionMode;

          // The tab's own `/chat/prepare` may still be running (a send within the first
          // second) or may already carry a fresher permission than the one the tab opened
          // with — bounded by the promise's own request timeout, so a dead server never
          // holds up a send: on failure the values already resolved above are used as-is.
          const prepared = tabId ? await getPrepare(tabId)?.catch(() => undefined) : undefined;
          if (attempt !== firstSendAttempt.current) return;
          if (prepared && permissionReplaceable()) {
            selectedPermission = newChatPermissionMode(prepared.settings, selectedProvider) ?? selectedPermission;
          }
          setProviderId(selectedProvider);
          setPermissionMode(selectedPermission);
          if (tabId) patchTabMetadata(tabId, { permissionMode: selectedPermission });
          // The claim is advisory, and so is the server's use of it: a pick that fails
          // starts the session on whichever account the server chooses, rather than
          // refusing the first message.
          const picked = await ensureAccountClaim(selectedProvider).catch(() => null);
          if (attempt !== firstSendAttempt.current) return;
          const latest = metadataRef.current;
          const accountId = latest?.pickedAccountProvider === selectedProvider
            ? latest.pickedAccountId as string | undefined : picked?.id;
          const pName = projectName;
          // Bounded: the composer is already empty by now, and a create call that hangs
          // (a stale tunnel connection after a long idle is the usual way) would otherwise
          // leave it empty over an unchanged transcript for as long as the tab lives.
          // Accepted cost: a create the server completed after the abort leaves one empty
          // session behind, which the retry does not reuse.
          const session = await api.post<Session>(`${projectUrl(pName)}/chat/sessions`, {
            providerId: selectedProvider,
            title: voicePlainText(content).slice(0, 50),
            // Set by /clear — the session only exists now, so persist the lineage here.
            clearedFrom: metadata?.clearedFrom as string | undefined,
            // The account this tab claimed on open and has been displaying since. Redeeming
            // it here is what makes that display true rather than a guess.
            accountId,
            // Fixed at creation: the server gives every turn of this session the design's
            // instructions and the design permission default.
            ...(designSlug && { designSlug }),
            // Fixed at creation too: the server runs every turn with the Assistant's
            // instructions and its ask-before-changing policy.
            ...(assistant && { assistant: true }),
            // A spec workflow: the server creates the spec bound to this session, so the first
            // message already carries its rules.
            ...(!designSlug && specStartBody(specStart, content) && { spec: specStartBody(specStart, content) }),
          }, { signal: AbortSignal.timeout(SESSION_CREATE_TIMEOUT_MS) });
          if (attempt !== firstSendAttempt.current) return;
          useSessionListStore.getState().upsertSession(projectRefForName(pName), {
            id: session.id, providerId: session.providerId, title: session.title, createdAt: session.createdAt,
            ...(designSlug && { designSlug }),
          });
          moveDraft(session.id);
          setSessionId(session.id);
          setProviderId(session.providerId);
          // Queue message — will be sent by effect when WS reports isConnected. It was
          // composed under the new-tab draft, which is what to clear once it goes.
          queuePendingSend({ content: fullContent, draftId: newChatDraftId(tabId), permissionMode: selectedPermission, images, imagePaths, mediaPaths, replyTo: selectedReply, turnRefs, taskRefs });
          return;
        } catch (e) {
          if (attempt !== firstSendAttempt.current) return;
          console.error("Failed to create session:", e);
          const msg = (e as Error)?.name === "TimeoutError"
            ? "The server did not answer in time."
            : `Could not start the chat: ${(e as Error)?.message || "unknown error"}.`;
          restoreUnsentMessage(encodeMessageBlocks(fullContent, { replyTo: selectedReply, turnRefs }), msg);
          return;
        }
      }
      // An edit of a queued message that still holds it replaces it; otherwise the text is a new message.
      const replacesQueued = queuedEdit.consumeForSend();
      sendMessage(fullContent, { permissionMode, ...(sendNow && { sendNow }), ...(replacesQueued && { replacesQueued }), replyTo: selectedReply ?? undefined, ...(turnRefs && { turnRefs }), ...(taskRefs && { taskRefs }), ...(images.length > 0 && { images }), ...(imagePaths.length > 0 && { imagePaths }), ...(mediaPaths.length > 0 && { mediaPaths }) });
      // Only now: the message is on (or queued for) a live session's socket.
      clearDraft();
    },
    [sessionId, providerId, projectName, sendMessage, permissionMode, metadata, queuePendingSend, restoreUnsentMessage, clearDraft, forgetLoadedDraft, designSlug, assistant, moveDraft, preparation, ensureAccountClaim, tabId, permissionReplaceable, specStart, queuedEdit.consumeForSend],
  );

  // Read through a ref so handleInputSend keeps a stable identity — it is passed to
  // the memoized MessageInput, and slashItems changes once the picker list loads.
  const slashItemsRef = useRef(slashItems);
  slashItemsRef.current = slashItems;

  const sideQuestion = useSideQuestion(projectName, sessionId);
  /** Ask on the side about a selected excerpt: a `/btw` draft, only into an empty box. */
  const handleAskSide = useCallback((text: string) => {
    if (composerDraftRef.current.text.trim()) {
      toast.info("Send or clear your message first, then ask on the side");
      return;
    }
    setRestore({ text: sideQuestionDraft(text), nonce: Date.now(), replace: true });
  }, []);

  /**
   * Stable wrapper for MessageInput onSend — drops the prefill and delegates.
   *
   * The draft is NOT deleted here. The composer has already emptied itself, so the
   * saved draft is the only other copy of the text until the send actually happens;
   * each send path deletes it at the moment the message reaches a socket, and puts
   * the text back when it cannot. Only the save still waiting on its debounce is
   * dropped, or it would land under whichever session the tab is on a second later.
   */
  const handleInputSend = useCallback(
    (content: string, attachments: ChatAttachment[], opts?: { sendNow?: boolean }) => {
      const selectedReply = replyToRef.current;
      const selectedRefs = turnRefsRef.current.length ? [...turnRefsRef.current] : null;
      const selectedTasks = taskChipsRef.current.length ? [...taskChipsRef.current] : null;
      // `/btw`: a side question to the live Claude process, never a message of the chat.
      const side = sideQuestionOf(content);
      if (side !== null) {
        if (!side) { toast.error("Ask something after /btw"); return false; }
        if (!sessionId || providerId !== "claude") { toast.error("/btw needs a Claude chat that has already started"); return false; }
        if (selectedReply || selectedRefs || selectedTasks || attachments.length > 0) {
          toast.error("A side question takes only text: remove the reply, chips and attachments first");
          return false;
        }
        clearDraft();
        void sideQuestion.ask(side);
        return;
      }
      // Client-handled built-ins act on the UI, so they must not reach the SDK.
      const slash = content.trim().match(/^\/(\S+)(?:\s+([\s\S]+))?$/);
      if (slash) {
        const item = slashItemsRef.current.find(
          (i) => i.handler === "client" && (i.name === slash[1] || i.aliases?.includes(slash[1]!)),
        );
        // This local action must also work before the lazily loaded picker
        // catalog arrives (for example, paste /clear and immediately submit).
        const builtin = item || slash[1] === "clear" || slashItemsRef.current.some((i) => i.handler === "ppm" && i.name === slash[1]);
        if (selectedReply && builtin) {
          toast.error("Cancel reply before running this command");
          return false;
        }
        // A built-in never reaches the AI, so the turns it references would go nowhere.
        if (selectedRefs && builtin) {
          toast.error("Remove the referenced turns before running this command");
          return false;
        }
        if (selectedTasks && builtin) {
          toast.error("Remove the task before running this command");
          return false;
        }
        if (slash[1] === "clear" || item?.name === "clear") {
          voiceDraftRef.current = null;
          clearDraft();
          handleNewSession(slash[2]?.trim(), sessionId ?? undefined);
          return;
        }
      }

      setForkDraft(undefined);
      // Save synchronously in this browser tab before the composer clears. A
      // recovery reload can happen before either the POST or draft debounce ends.
      // The voice is in `content` now (its marker and transcript), so the draft keeps none apart.
      voiceDraftRef.current = null;
      saveDraft(content, attachments.filter((a) => a.serverPath).map((a) => ({ name: a.name, path: a.serverPath! })), { replyTo: selectedReply, turnRefs: selectedRefs, voice: null });
      cancelPendingSave();
      replyToRef.current = null;
      setReplySelection({ owner: replyOwner, reply: null });
      replaceTurnChips(null);
      composerDraftRef.current = { owner: replyOwner, text: "", observed: true };
      // The task chips go with this message and leave the composer, so a reload does not bring them back.
      rememberSentTaskChips(selectedTasks);
      if (selectedTasks && tabId) setTaskChips(tabId, []);
      const selectedTaskIds = selectedTasks?.map((c) => c.taskId) ?? null;
      if (editFork && sessionId && projectName) {
        const anchor = editFork.anchorMsgId;
        setEditFork(null);
        void handleEditSend(buildMessageWithAttachments(content, attachments), anchor, selectedReply, selectedRefs, selectedTaskIds);
        return;
      }
      void handleSend(content, attachments, selectedReply, selectedRefs, selectedTaskIds, !!opts?.sendNow);
    },
    [handleSend, clearDraft, saveDraft, cancelPendingSave, editFork, sessionId, projectName, handleEditSend, handleNewSession, replyOwner, turnRefsRef, replaceTurnChips, tabId, rememberSentTaskChips, providerId, sideQuestion.ask],
  );

  // Past user messages for the composer's ArrowUp/Down recall. Read through a ref
  // so the getter identity stays stable — `messages` changes on every stream chunk,
  // and a fresh array each time would break MessageInput's memo().
  const messagesRef = useRef(messages);
  messagesRef.current = messages;
  const getUserHistory = useCallback(
    () =>
      messagesRef.current
        .filter((m) => m.role === "user" && m.content.trim())
        // A recalled voice message comes back as its words: the recording cannot be re-sent.
        .map((m) => voicePlainText(m.content)),
    [],
  );

  /** Draft auto-save callback — called by MessageInput on content change */
  const handleContentChange = useCallback(
    (content: string, attachments?: DraftAttachment[]) => {
      composerDraftRef.current = { owner: replyOwner, text: content, observed: true, attachments };
      saveDraft(content, attachments, draftBlocks());
      touchPrewarm();
    },
    [saveDraft, touchPrewarm, replyOwner, draftBlocks],
  );

  /**
   * The composer's voice message changed (its upload landed, the transcript came, an edit, ×).
   * Saved with the composer's text as it stands, through the same debounced save as typing.
   */
  const handleVoiceDraftChange = useCallback((voice: StoredVoiceDraft | null) => {
    voiceDraftRef.current = voice;
    const current = composerDraftRef.current;
    const live = current.owner === replyOwner;
    const text = live && current.observed ? current.text : loadedDraftRef.current?.content ?? (live ? current.text : "");
    const attachments = live && current.attachments ? current.attachments : loadedDraftRef.current?.attachments;
    saveDraft(text, attachments, draftBlocks());
  }, [saveDraft, replyOwner, draftBlocks]);

  /** Stable callback for slash items loaded — prevents MessageInput memo break */
  const handleSlashItemsLoaded = useCallback(
    (items: SlashItem[], recentNames?: string[]) => {
      setSlashItems(items);
      if (recentNames) setSlashRecentNames(recentNames);
    },
    [],
  );

  // --- Slash picker handlers ---
  const handleSlashStateChange = useCallback((visible: boolean, filter: string) => {
    setShowSlashPicker(visible);
    setSlashFilter(filter);
  }, []);

  const handleSlashSelect = useCallback((item: SlashItem) => {
    setSlashSelected(item);
    setShowSlashPicker(false);
    setSlashFilter("");
    setTimeout(() => setSlashSelected(null), 50);
    // Record usage for recents (fire-and-forget)
    if (projectName) {
      api.post(`${projectUrl(projectName)}/chat/slash-recents`, { name: item.name, type: item.type }).catch(() => {});
      // Optimistic update: add to front of recents
      setSlashRecentNames((prev) => [item.name, ...prev.filter((n) => n !== item.name)].slice(0, 5));
    }
  }, [projectName]);

  const handleSlashClose = useCallback(() => {
    setShowSlashPicker(false);
    setSlashFilter("");
  }, []);

  // Stable callback: clear external paths once consumed (avoids inline lambda breaking MessageInput memo)
  const handleContextsConsumed = useCallback(() => {
    if (tabId) patchTabMetadata(tabId, { pendingContexts: undefined });
  }, [tabId]);
  const handleExternalPathsConsumed = useCallback(() => setExternalPaths(null), []);

  // --- Disambiguation picker handler (OS drag resolve with multiple matches) ---
  const handleDisambiguate = useCallback((matches: FileNode[]) => {
    setDisambiguateItems(matches);
  }, []);

  const handleDisambiguateSelect = useCallback((item: FileNode) => {
    setExternalPaths([item.path]);
    setDisambiguateItems(null);
  }, []);

  // --- File picker handlers ---
  // An open @-picker keeps the file index current, like the palette — see `openIndexReader`.
  // The Assistant has no file index: its project has no files to mention.
  useEffect(() => {
    if (showFilePicker && projectName && !assistant) return useFileStore.getState().openIndexReader(projectName);
  }, [showFilePicker, projectName, assistant]);
  // A project too long to send is searched on the server as the @-query changes.
  const indexRemote = useFileStore((s) => s.indexRemote);
  const remoteFileItems = useRemoteFileSearch(projectName, fileFilter, { enabled: showFilePicker && indexRemote && !assistant, kind: "all" });

  const handleFileStateChange = useCallback((visible: boolean, filter: string) => {
    setShowFilePicker(visible);
    setFileFilter(filter);
  }, []);

  const handleFileSelect = useCallback((item: FileNode) => {
    setFileSelected(item);
    setShowFilePicker(false);
    setFileFilter("");
    setTimeout(() => setFileSelected(null), 50);
  }, []);

  const handleFileClose = useCallback(() => {
    setShowFilePicker(false);
    setFileFilter("");
  }, []);

  // --- Drag-and-drop on entire chat area ---
  const handleDragEnter = useCallback((e: DragEvent) => {
    e.preventDefault();
    dragCounterRef.current++;
    if (e.dataTransfer.types.includes("application/x-ppm-path") || e.dataTransfer.types.includes("Files")) {
      setIsDragging(true);
    }
  }, []);

  const handleDragLeave = useCallback((e: DragEvent) => {
    e.preventDefault();
    dragCounterRef.current--;
    if (dragCounterRef.current === 0) {
      setIsDragging(false);
    }
  }, []);

  const handleDragOver = useCallback((e: DragEvent) => {
    e.preventDefault();
  }, []);

  const handleDrop = useCallback((e: DragEvent) => {
    e.preventDefault();
    dragCounterRef.current = 0;
    setIsDragging(false);

    // Check for internal file tree drag (custom MIME) first
    const ppmPath = e.dataTransfer.getData("application/x-ppm-path");
    if (ppmPath) {
      setExternalPaths([ppmPath]);
      return;
    }

    const files = Array.from(e.dataTransfer.files);
    if (files.length > 0) {
      setExternalFiles(files);
      // Reset after a tick so the effect fires even with same files
      setTimeout(() => setExternalFiles(null), 100);
    }
  }, []);

  // Memoized: the composer is memoized, and the chip reads its state from the context.
  const workflowChip = useMemo(() => (designSlug || minimalMode ? undefined : <SpecWorkflowChip />), [designSlug, minimalMode]);
  const workflowMenu = useMemo(
    () => (designSlug || minimalMode ? undefined : (close: () => void) => <SpecWorkflowMenuSection onDone={close} />),
    [designSlug, minimalMode],
  );
  specTitleRef.current = sessionTitle ?? "";
  const specPane = specBinding && !specGone && specPaneOpen ? (
    // Beside the chat only when the tab is wide enough for both; a narrower tab (a tablet held
    // upright, a split panel) puts it above the chat, which keeps the composer full width.
    <div className={isMobileLayout
      ? "absolute inset-0 z-30 flex flex-col bg-panel"
      : "order-first flex h-[45%] w-full shrink-0 flex-col border-b border-border @3xl/spec:order-none @3xl/spec:h-full @3xl/spec:w-[44%] @3xl/spec:min-w-[340px] @3xl/spec:max-w-[760px] @3xl/spec:border-b-0 @3xl/spec:border-l"}>
      <SpecPane projectName={projectName} slug={specBinding.slug} state={specState} onClose={() => setSpecPaneOpen(false)} />
    </div>
  ) : null;

  return (
    <AgentSessionProvider value={agentSessionIdentity}>
    <ChatTabIdContext.Provider value={tabId}>
    <AssistantContentContext.Provider value={assistant}>
    <SpecWorkflowContext.Provider value={specWorkflow}>
    <div className="@container/spec h-full min-h-0">
    <div className="relative flex h-full min-h-0 flex-col @3xl/spec:flex-row">
    <div
      ref={chatRootRef}
      data-onboarding="chat"
      // `@container/chat`: the bars and the composer compact on the chat's own width, which a
      // design window's chat column or a split panel decides — not on the viewport.
      className="@container/chat flex flex-col h-full relative min-w-0 min-h-0 flex-1"
      onDragEnter={handleDragEnter}
      onDragLeave={handleDragLeave}
      onDragOver={handleDragOver}
      onDrop={handleDrop}
    >
      {/* Drag overlay */}
      {isDragging && (
        <div className="absolute inset-0 z-50 flex items-center justify-center bg-background/80 backdrop-blur-sm border-2 border-dashed border-primary rounded-lg pointer-events-none">
          <div className="flex flex-col items-center gap-2 text-primary">
            <Upload className="size-8" />
            <span className="text-sm font-medium">Drop files to attach</span>
          </div>
        </div>
      )}

      {/* Edit-fork overlay — covers the chat while the new version forks + connects */}
      {editForking && (
        <div className="absolute inset-0 z-50 flex items-center justify-center bg-background/70 backdrop-blur-sm">
          <div className="flex items-center gap-2 text-sm text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />
            <span>Creating edited version…</span>
          </div>
        </div>
      )}

      {/* A manager chat a phone opened from the Assistant: the way back to it. */}
      {tabId && <AssistantBackBar tabId={tabId} metadata={metadata} />}

      {/* The task(s) this chat works on, and their quick view. */}
      {!assistant && sessionId && <ChatTaskStrip sessionId={sessionId} projectName={projectName || null} />}

      {/* Background commands running for this session */}
      <BackgroundCommandBar shells={backgroundShells} onKill={killBackgroundShell} />

      {/* Messages */}
      {firstSendPending ? (
        <div className="flex-1 overflow-y-auto p-4">
          {firstSendPreview && <UserBubble content={firstSendPreview.content} timestamp={firstSendPreview.timestamp} projectName={projectName} />}
          <div role="status" className="flex items-center gap-2 pt-3 text-sm text-text-secondary">
            <Loader2 className="size-4 animate-spin" />
            <span>Starting conversation...</span>
          </div>
        </div>
      ) : <AsyncQuestionContext.Provider value={{ messages: renderedMessages, queued: queuedMessages, onSend: isConnected ? (content) => sendMessage(content, { permissionMode, sendNow: true }) : undefined }}><SessionChangesContext.Provider value={sessionChangesValue}><AiApprovedMarksContext.Provider value={aiApprovedMarks}><ShellBackgroundContext.Provider value={providerId === "claude" && isConnected ? backgroundTool : null}><MessageList
        messages={renderedMessages}
        onExpandCompact={expandCompact}
        isCompactExpanded={isCompactExpanded}
        hasOlderHistory={hasOlderHistory}
        onLoadOlderHistory={loadOlderHistory}
        userOrdinalOffset={userOrdinalOffset}
        historyPredecessorId={historyPredecessorId}
        messagesLoading={messagesLoading}
        keepStaleWhileLoading={staleSwap}
        pendingApproval={pendingApproval}
        onApprovalResponse={respondToApproval}
        isStreaming={isStreaming}
        phase={phase}
        connectingElapsed={connectingElapsed}
        statusMessage={statusMessage}
        compactStatus={compactStatus}
        promptCache={promptCache}
        projectName={projectName}
        onFork={!isStreaming ? handleFork : undefined}
        onEdit={!isStreaming ? handleEdit : undefined}
        onReply={sessionId && !draftLoading && !editForking ? handleReply : undefined}
        onAskSide={sessionId && providerId === "claude" && !draftLoading && !editForking ? handleAskSide : undefined}
        findSignal={findSignal}
        editingMsgId={editFork?.ownMsgId}
        sessionId={sessionId ?? undefined}
        providerId={providerId}
        onNavigateVersion={handleSwitchVersion}
        versionMap={versionMap}
        onSelectSession={handleSelectSession}
        onDismissMessage={dismissMessage}
        onClearErrors={clearErrors}
        bashPartialOutput={bashPartialOutput}
        timeline={timeline}
      /></ShellBackgroundContext.Provider></AiApprovedMarksContext.Provider></SessionChangesContext.Provider></AsyncQuestionContext.Provider>}

      {/* A manager chat's own reports still waiting on the user in the PPM Assistant */}
      {!assistant && <ManagerChatWaitingCards sessionId={sessionId} />}

      {/* Requests only PPM can allow (a script schedule) that hold nothing: the chat went on. The
          PPM Assistant's own proposals wait here too, in its window on a desktop and its tab on a phone. */}
      <DeferredApprovalsBar sessionId={sessionId} />

      {/* Why the last turn ended, when an error ended it */}
      <TurnStopBar
        stop={phase === "idle" ? turnStop : null}
        onContinue={() => sendMessage(CONTINUE_AFTER_STOP, { permissionMode })}
        onNewChat={() => handleNewSession()}
        onOpenAccounts={() => openSettings("accounts")}
        onOpenRecoverySettings={() => openSettings("ai-provider")}
      />

      {/* How the last turn went, when the scorecard graded it rough or failed (ppm/154) */}
      {!assistant && (
        <RunOutcomeLine outcome={phase === "idle" && !stopCoversRun(turnStop, runOutcome) ? runOutcome : null} />
      )}
      {/* What PPM suggested or learned from this chat (ppm/154 phase D3) */}
      {!assistant && <LessonsLine sessionId={sessionId} projectName={projectName} idle={phase === "idle"} />}
      <NextStepBox box={shownNextStep} onReply={sendNextStepReply} />

      {/* MCP servers this session cannot use until someone signs in (a project-scoped flow) */}
      {!assistant && <McpSignInBar key={sessionId ?? "draft"} needsAuth={mcpNeedsAuth} notices={mcpSignInNotices} projectName={projectName || undefined} />}

      {/* The footer: one context row — what runs beside this chat (agents and linked sessions),
          what it changed, its schedules, the connection when it has trouble; usage, History and ··· on the right — then the composer.
          No rules between them. The row is the popovers' anchor, so it is `relative`. */}
      <div className="shrink-0 px-2 pb-1.5 md:px-3 md:pb-3" data-chat-footer="">
        <div className="relative flex min-w-0 items-center gap-2 px-0.5 py-2 max-md:py-1.5" data-chat-context-row="">
          {/* The left chips scroll sideways when they do not fit (touchpad, Shift+wheel, a finger),
              with no scrollbar; the side that still hides chips fades (`footer-chips` in
              globals.css). The right cluster is outside it and stays put. Padded so the chips'
              focus rings and widened touch areas (10px past a 26px phone chip, see footer-chip.ts)
              are not cut by the clip. */}
          <div
            ref={footerChipsRef}
            data-footer-chips=""
            className="footer-chips scrollbar-none -my-2.5 flex min-w-0 items-center gap-1.5 overflow-x-auto overflow-y-hidden overscroll-x-contain py-2.5 @max-[420px]/chat:gap-1 max-md:gap-1"
          >
            {isMobile && shownSuggestion && (
              <ComposerSuggestionChip text={shownSuggestion.text} onUse={takeSuggestionFromChip} onTurnedOff={hideSuggestionAfterTurnOff} />
            )}
            {contextChip}
            {tasksSummary && <ManagerTasksChip summary={tasksSummary} />}
            <ActivityChip
              yieldNarrow={!!tasksSummary}
              projectName={projectName}
              agentProviderId={agentSessionIdentity.providerId}
              sessionId={sessionId}
              messages={messages}
              teamName={primaryTeam}
              teamMembers={teamMembers}
              liveTasks={liveTasks}
              onStopTask={stopBackgroundTask}
            />
            {!minimalMode && !assistant && (
              <WorktreeChip
                worktree={worktree}
                canChoose={providerId === "claude" && !designSlug && !messagesLoading && messages.length === 0}
                wanted={worktreeWanted}
                onWantedChange={setWorktreeWanted}
              />
            )}
            {!minimalMode && !assistant && <SessionChangesChip
              yieldNarrow={!!tasksSummary}
              files={sessionChanges.files}
              loaded={sessionChanges.loaded}
              loading={sessionChanges.loading}
              unloadedCount={sessionChanges.unloadedCount}
              projectName={projectName}
              providerId={providerId}
              onOpen={sessionChanges.refresh}
              onRefresh={sessionChanges.refresh}
              onSetReviewed={sessionChanges.setReviewed}
              onReview={openReview}
            />}
            {!minimalMode && !assistant && <SessionSchedulesChip sessionId={sessionId} />}
            <ConnectionChip stage={connectionStage} onRetry={retryConnection} />
          </div>
          <ChatFooterTools
            tabId={tabId}
            projectName={projectName}
            usageInfo={usageInfo}
            usageLoading={usageLoading}
            lastFetchedAt={lastFetchedAt}
            onRefreshUsage={refreshUsage}
            sessionId={sessionId}
            providerId={providerId}
            pickedAccountLabel={servingAccount?.label ?? (claimMatchesProvider ? pickedAccountLabel : null)}
            pickedAccountId={servingAccount?.id ?? (claimMatchesProvider ? pickedAccountId ?? null : null)}
            onSelectAccount={!preparation.pending && !firstSendPending ? handleSelectAccount : undefined}
            openUsageSignal={openUsageSignal}
            onFind={() => setFindSignal((n) => n + 1)}
            onSelectSession={handleSelectSession}
            historyFilter={historyFilter}
            isConnected={isConnected}
            onReload={reloadChat}
            connectionTrouble={connectionStage !== "hidden"}
            teamActivity={teamActivity}
            teamMessages={teamMessages}
            onTeamOpen={markTeamRead}
            canBeAgent={!designSlug && !assistant}
            contextPct={contextWindowPct}
            onCompact={isConnected && phase === "idle" ? () => sendMessage("/compact", { permissionMode }) : undefined}
            model={shownModel}
          />
        </div>

        {/* Pickers (only one visible at a time): they float above the composer, over the context
            row, from this zero-height box — the composer's own width, sitting right on top of it. */}
        <div className="relative" data-composer-pickers="">
          <SlashCommandPicker
            items={slashItems}
            filter={slashFilter}
            onSelect={handleSlashSelect}
            onClose={handleSlashClose}
            visible={showSlashPicker}
            recentNames={slashRecentNames}
            projectName={projectName}
          />
          <FilePicker
            items={indexRemote ? remoteFileItems : fileItems}
            filter={fileFilter}
            onSelect={handleFileSelect}
            onClose={handleFileClose}
            visible={showFilePicker}
          />
          {disambiguateItems && (
            <FilePicker
              items={disambiguateItems}
              filter=""
              onSelect={handleDisambiguateSelect}
              onClose={() => setDisambiguateItems(null)}
              visible={true}
            />
          )}
        </div>

        {/* Editing indicator — makes the armed edit state visible + cancellable */}
        {editFork && (
          <div className="flex items-center justify-between gap-2 px-3 py-1.5 text-xs text-muted-foreground border-t border-border bg-muted/40">
            <span>Editing message — your next send replaces it</span>
            <button
              type="button"
              onClick={handleCancelEdit}
              className="flex items-center gap-1 rounded px-2 py-1 min-h-[28px] hover:bg-accent hover:text-accent-foreground transition-colors"
              title="Cancel edit (send as a new message instead)"
            >
              <X className="h-3.5 w-3.5" />
              Cancel
            </button>
          </div>
        )}

        {sideQuestion.state && (
          <SideQuestionPanel state={sideQuestion.state} projectName={projectName} onClose={sideQuestion.close} />
        )}
        <QueuedMessagesStack
          messages={queuedMessages}
          projectName={projectName}
          onSendNow={sendQueuedNow}
          onEdit={beginQueuedEdit}
          onRemove={removeQueued}
        />
        <QueuedEditBanner
          status={queuedEdit.status}
          imagesKept={queuedMessages.find((m) => m.id === queuedEdit.link?.id)?.imageCount ?? 0}
          onCancel={cancelQueuedEditAndClear}
          onDismiss={queuedEdit.dismiss}
          onEditAgain={queuedEdit.editAgain}
        />

        {composerOverride}
        {/* Input is available immediately; network preparation never gates typing. `contents`
            keeps the box out of the layout unless a host's override hides it. */}
        <div className={composerOverride ? "hidden" : "contents"}>
          <MessageInput
            topBanner={(
              <UsageLimitBanner
                usageInfo={usageInfo}
                providerId={providerId}
                model={shownModel}
                pickedAccountId={servingAccount?.id ?? (claimMatchesProvider ? pickedAccountId ?? null : null)}
                onViewUsage={() => setOpenUsageSignal((n) => n + 1)}
                onSwitchAccount={!preparation.pending && !firstSendPending ? handleSelectAccount : undefined}
              />
            )}
            draftReady={!draftLoading}
            configurationPending={preparation.pending}
            tabId={tabId}
            onSend={handleInputSend}
            onSendNow={queuedMessages.length ? sendQueuedNow : undefined}
            replyTo={replyTo}
            onCancelReply={handleCancelReply}
            replyChangeSignal={replyChangeSignal + turnChips.changeSignal}
            turnChips={turnChips.chips}
            onTurnLinksPasted={turnChips.addLinks}
            onRecallTurnRefs={replaceTurnChips}
            onRemoveTurnChip={turnChips.remove}
            turnChipsBlockedReason={turnChips.blockedReason}
            taskChips={taskChips}
            onRemoveTaskChip={removeTaskChip}
            disabled={firstSendPending}
            isStreaming={isStreaming}
            onCancel={cancelStreaming}
            autoFocus={!(metadata?.sessionId) || !!forkDraft}
            initialValue={forkDraft ?? (!firstSendPending && !editForking ? draft?.content : undefined)}
            initialAttachments={!firstSendPending && !editForking ? draft?.attachments : undefined}
            initialVoice={!firstSendPending && !editForking ? draft?.voice ?? null : undefined}
            onVoiceDraftChange={handleVoiceDraftChange}
            clearSignal={clearInputSignal}
            restore={restore}
            projectName={projectName}
            onSlashStateChange={handleSlashStateChange}
            onSlashItemsLoaded={handleSlashItemsLoaded}
            slashSelected={slashSelected}
            onFileStateChange={handleFileStateChange}
            onFileItemsLoaded={setFileItems}
            fileSelected={fileSelected}
            pendingContexts={metadata?.pendingContexts as Array<{ text: string; label?: string }> | undefined}
            onContextsConsumed={handleContextsConsumed}
            externalFiles={externalFiles}
            externalPaths={externalPaths}
            onExternalPathsConsumed={handleExternalPathsConsumed}
            onDisambiguate={handleDisambiguate}
            onContentChange={handleContentChange}
            getUserHistory={getUserHistory}
            permissionMode={chipPermissionMode}
            boundPermissionMode={boundPermissionMode}
            onModeChange={!preparation?.pending && !firstSendPending && !assistant ? handleModeChange : undefined}
            permissionLocked={assistant}
            fileMentions={!assistant}
            providerId={preparation?.providerId ?? providerId}
            sessionId={sessionId ?? undefined}
            // A design chat's provider was chosen among those that carry design instructions,
            // and an Assistant chat's by the Assistant's own "New" buttons; the composer's
            // picker offers every provider, so it is not offered for either.
            onProviderChange={!sessionId && !designSlug && !assistant && !preparation?.pending && !firstSendPending ? handleProviderChange : undefined}
            model={shownModel}
            onModelChange={!preparation?.pending && !firstSendPending ? setModel : undefined}
            effort={shownEffort}
            effortStatus={effortStatus}
            onEffortChange={setEffort}
            thinking={thinking}
            onThinkingChange={setThinking}
            promptCache={promptCache}
            offline={connectionStage !== "hidden"}
            idlePlaceholder={phase === "idle" && turnStop && isSessionMissingStop(turnStop) ? "Message to start fresh…" : undefined}
            onQuickReply={shownNextStep ? () => sendNextStepReply(shownNextStep.replies[0]!) : undefined}
            suggestion={shownSuggestion}
            onSuggestionUsed={handleSuggestionUsed}
            onSuggestionDismissed={handleSuggestionDismissed}
            onEmptyChange={setComposerEmpty}
            workflowSlot={workflowChip}
            modeMenuFooter={workflowMenu}
          />
        </div>
      </div>
    </div>
    {specPane}
    </div>
    </div>
    </SpecWorkflowContext.Provider>
    </AssistantContentContext.Provider>
    </ChatTabIdContext.Provider>
    </AgentSessionProvider>
  );
}
