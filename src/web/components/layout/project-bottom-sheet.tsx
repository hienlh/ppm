import { useState, useRef, useCallback, useMemo, useEffect } from "react";
import { X, Check, Plus, Settings, ChevronUp, ChevronDown, Pencil, Trash2, Palette, ArrowLeft, Image as ImageIcon, Search, ExternalLink, Copy, ShieldCheck, ClipboardList } from "@/lib/icons";
import { useShallow } from "zustand/react/shallow";
import { useProjectStore, resolveOrder, loadRecentTimes } from "@/stores/project-store";
import { useSettingsStore } from "@/stores/settings-store";
import { AddProjectForm } from "@/components/layout/add-project-form";
import { SORT_OPTIONS, applySort } from "@/components/layout/project-sort";
import { resolveProjectColor, PROJECT_PALETTE } from "@/lib/project-palette";
import { ProjectAvatar } from "@/components/layout/project-avatar";
import { buildUrl } from "@/hooks/use-url-sync";
import { formatRelativeDate } from "@/lib/format-date";
import { cn } from "@/lib/utils";
import { copyToClipboard } from "@/lib/clipboard";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { openSettings } from "@/components/settings/open-settings";
import { ProjectChatModeDialog } from "@/components/projects/project-chat-mode-dialog";
import { ProjectWorkNotesDialog } from "@/components/projects/project-work-notes-dialog";

interface ProjectBottomSheetProps {
  isOpen: boolean;
  onClose: () => void;
}

// Action sheet for long-press context menu
interface ActionSheetItem {
  label: string;
  icon: React.ElementType;
  onClick: () => void;
  destructive?: boolean;
}

export function ProjectBottomSheet({ isOpen, onClose }: ProjectBottomSheetProps) {
  const { projects, activeProject, setActiveProject, setProjectColor, setProjectImage, removeProjectImage, reorderProjects, renameProject, deleteProject, customOrder, sortMode, setProjectSortMode } = useProjectStore(useShallow((s) => ({ projects: s.projects, activeProject: s.activeProject, setActiveProject: s.setActiveProject, setProjectColor: s.setProjectColor, setProjectImage: s.setProjectImage, removeProjectImage: s.removeProjectImage, reorderProjects: s.reorderProjects, renameProject: s.renameProject, deleteProject: s.deleteProject, customOrder: s.customOrder, sortMode: s.projectSortMode, setProjectSortMode: s.setProjectSortMode })));
  const recentVersion = useProjectStore((s) => s.recentVersion);
  const refreshRecent = useProjectStore((s) => s.refreshRecent);
  // Another device may have opened a project since this page loaded: read the Recent times again.
  useEffect(() => { if (isOpen) void refreshRecent(); }, [isOpen, refreshRecent]);

  const version = useSettingsStore((s) => s.version);

  const ordered = resolveOrder(projects, customOrder);
  const allNames = ordered.map((p) => p.name);

  // View: "list" | "add"
  const [view, setView] = useState<"list" | "add">("list");

  // Search + sort + recent-open times (mirrors the desktop switcher)
  const [query, setQuery] = useState("");
  const recentTimes = useMemo(() => loadRecentTimes(), [isOpen, recentVersion]);
  const sorted = useMemo(() => applySort(projects, customOrder, sortMode), [projects, customOrder, sortMode, isOpen, recentVersion]);
  const q = query.trim().toLowerCase();
  const filtered = q
    ? sorted.filter((p) => p.name.toLowerCase().includes(q) || p.path.toLowerCase().includes(q))
    : sorted;
  // Reorder (Move Up/Down) only makes sense in Priority mode without a query
  const canReorder = sortMode === "priority" && !q;
  const openInNewTab = useCallback((name: string) => { window.open(buildUrl(name, null), "_blank", "noopener"); }, []);

  // Long-press state for action sheet
  const [actionTarget, setActionTarget] = useState<string | null>(null);
  const [chatModeTarget, setChatModeTarget] = useState<string | null>(null);
  const [workNotesTarget, setWorkNotesTarget] = useState<string | null>(null);
  const [actionColor, setActionColor] = useState("");
  const [colorPickerOpen, setColorPickerOpen] = useState(false);
  const longPressTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Rename inline state
  const [renameTarget, setRenameTarget] = useState<string | null>(null);
  const [renameValue, setRenameValue] = useState("");

  // Avatar image upload
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [imgTarget, setImgTarget] = useState<string | null>(null);

  async function onFilePicked(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    e.target.value = ""; // allow re-selecting the same file
    if (!file || !imgTarget) return;
    setActionTarget(null);
    try { await setProjectImage(imgTarget, file); }
    catch (err) { alert(err instanceof Error ? err.message : "Upload failed"); }
  }

  const startLongPress = useCallback((name: string) => {
    longPressTimer.current = setTimeout(() => setActionTarget(name), 400);
  }, []);

  const cancelLongPress = useCallback(() => {
    if (longPressTimer.current) { clearTimeout(longPressTimer.current); longPressTimer.current = null; }
  }, []);

  function handleClose() {
    setView("list");
    onClose();
  }

  function handleSelectProject(name: string) {
    const project = projects.find((p) => p.name === name);
    if (project) { setActiveProject(project); handleClose(); }
  }

  function handleAddProject() {
    setView("add");
  }

  function handleSettings() {
    handleClose();
    // No viewport branch here: the hook routes to a window or a tab on its own.
    openSettings();
  }

  async function handleRename() {
    if (!renameTarget || !renameValue.trim() || renameValue === renameTarget) {
      setRenameTarget(null);
      return;
    }
    try { await renameProject(renameTarget, renameValue.trim()); } catch { /* ignore */ }
    setRenameTarget(null);
  }

  async function handleDelete(name: string) {
    setActionTarget(null);
    try { await deleteProject(name); } catch { /* ignore */ }
  }

  async function handleColorSave(name: string, color: string) {
    try {
      await setProjectColor(name, color);
      setColorPickerOpen(false);
      setActionTarget(null);
    } catch (e) {
      console.error("Failed to save color:", e);
    }
  }

  const actionProject = actionTarget ? ordered.find((p) => p.name === actionTarget) : null;
  const actionIdx = actionTarget ? ordered.findIndex((p) => p.name === actionTarget) : -1;

  const actionItems: ActionSheetItem[] = actionTarget ? [
    {
      label: "Open in New Tab",
      icon: ExternalLink,
      onClick: () => {
        openInNewTab(actionTarget);
        setActionTarget(null);
      },
    },
    {
      label: "Rename",
      icon: Pencil,
      onClick: () => {
        setRenameValue(actionTarget);
        setRenameTarget(actionTarget);
        setActionTarget(null);
      },
    },
    {
      label: "Change Color",
      icon: Palette,
      onClick: () => {
        const idx = ordered.findIndex((p) => p.name === actionTarget);
        const project = ordered[idx];
        setActionColor(resolveProjectColor(project?.color, idx));
        setColorPickerOpen(true);
      },
    },
    {
      label: "Change Image",
      icon: ImageIcon,
      onClick: () => {
        setImgTarget(actionTarget);
        fileInputRef.current?.click();
      },
    },
    ...(actionProject?.image ? [{
      label: "Remove Image",
      icon: Trash2,
      onClick: () => {
        removeProjectImage(actionTarget).catch(() => { /* ignore */ });
        setActionTarget(null);
      },
    }] : []),
    {
      label: "Permissions…",
      icon: ShieldCheck,
      onClick: () => {
        setChatModeTarget(actionTarget);
        setActionTarget(null);
      },
    },
    {
      label: "Work notes…",
      icon: ClipboardList,
      onClick: () => {
        setWorkNotesTarget(actionTarget);
        setActionTarget(null);
      },
    },
    {
      label: "Copy Path",
      icon: Copy,
      onClick: () => {
        if (actionProject) void copyToClipboard(actionProject.path);
        setActionTarget(null);
      },
    },
    ...(canReorder && actionIdx > 0 ? [{
      label: "Move Up",
      icon: ChevronUp,
      onClick: () => {
        const names = ordered.map((p) => p.name);
        const [moved] = names.splice(actionIdx, 1);
        names.splice(actionIdx - 1, 0, moved!);
        reorderProjects(names);
        setActionTarget(null);
      },
    }] : []),
    ...(canReorder && actionIdx < ordered.length - 1 ? [{
      label: "Move Down",
      icon: ChevronDown,
      onClick: () => {
        const names = ordered.map((p) => p.name);
        const [moved] = names.splice(actionIdx, 1);
        names.splice(actionIdx + 1, 0, moved!);
        reorderProjects(names);
        setActionTarget(null);
      },
    }] : []),
    {
      label: "Delete",
      icon: Trash2,
      destructive: true,
      onClick: () => handleDelete(actionTarget),
    },
  ] : [];

  return (
    <>
      <input ref={fileInputRef} type="file" accept="image/*" className="hidden" onChange={onFilePicked} />
      {/* Main project sheet */}
      <BottomSheet open={isOpen} onClose={handleClose} className="bg-background">
        {/* Header */}
        <div className="flex items-center justify-between px-4 py-2 border-b border-border">
          <div className="flex items-center gap-2">
            {view === "add" && (
              <button
                onClick={() => setView("list")}
                className="flex items-center justify-center size-7 rounded-md hover:bg-surface-elevated transition-colors"
              >
                <ArrowLeft className="size-4" />
              </button>
            )}
            <span className="text-sm font-semibold">{view === "add" ? "Add Project" : "Projects"}</span>
          </div>
          <button
            onClick={handleClose}
            className="flex items-center justify-center size-7 rounded-md hover:bg-surface-elevated transition-colors"
          >
            <X className="size-4" />
          </button>
        </div>

        {/* Add project form */}
        {view === "add" && (
          <div className="px-4 py-4">
            <AddProjectForm
              onSuccess={() => { setView("list"); onClose(); }}
              onCancel={() => setView("list")}
              footerClassName="pt-2"
            />
          </div>
        )}

        {/* Search + sort (list view only) */}
        {view !== "add" && (
          <>
            <div className="flex items-center gap-2 px-4 py-2 border-b border-border">
              <Search className="size-4 text-text-subtle shrink-0" />
              <input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="Search projects…"
                className="flex-1 bg-transparent text-sm text-foreground placeholder:text-text-subtle focus:outline-none"
              />
            </div>
            <div className="flex items-center gap-1 px-2 py-2 border-b border-border">
              {SORT_OPTIONS.map(({ mode, label, Icon }) => (
                <button
                  key={mode}
                  onClick={() => setProjectSortMode(mode)}
                  className={cn(
                    "flex items-center justify-center gap-1 flex-1 px-2 py-1.5 rounded-md text-xs font-medium transition-colors",
                    sortMode === mode ? "bg-primary/[0.12] text-primary" : "text-text-subtle active:bg-surface-elevated",
                  )}
                >
                  <Icon className="size-3.5" /> {label}
                </button>
              ))}
            </div>
          </>
        )}

        {/* Project list */}
        <div className={view === "add" ? "hidden" : "max-h-[60vh] overflow-y-auto"}>
          {filtered.map((project) => {
            const idx = ordered.findIndex((o) => o.name === project.name);
            const color = resolveProjectColor(project.color, idx);
            const isActive = activeProject?.name === project.name;
            const isRenaming = renameTarget === project.name;
            const openedAt = recentTimes[project.name];

            return (
              <div
                key={project.name}
                className={cn(
                  "flex items-center gap-3 px-4 py-3 transition-colors active:bg-surface-elevated",
                  isActive && "bg-accent/10",
                )}
                onClick={() => !isRenaming && handleSelectProject(project.name)}
                onTouchStart={() => startLongPress(project.name)}
                onTouchEnd={cancelLongPress}
                onTouchMove={cancelLongPress}
                // A scroll fires `touchcancel` and then delivers no further
                // move/end, so the timer has to be disarmed here too.
                onTouchCancel={cancelLongPress}
              >
                <ProjectAvatar name={project.name} color={color} image={project.image} size={40} allNames={allNames} />

                <div className="flex-1 min-w-0">
                  {isRenaming ? (
                    <input
                      type="text"
                      value={renameValue}
                      onChange={(e) => setRenameValue(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") handleRename();
                        if (e.key === "Escape") setRenameTarget(null);
                      }}
                      onBlur={handleRename}
                      onClick={(e) => e.stopPropagation()}
                      className="w-full bg-transparent border-b border-primary text-sm outline-none"
                      autoFocus
                    />
                  ) : (
                    <p className="text-sm font-medium truncate">{project.name}</p>
                  )}
                  <p className="text-xs text-text-subtle truncate">{project.path}</p>
                </div>

                {openedAt && !isActive && (
                  <span className="shrink-0 text-[10px] text-text-subtle whitespace-nowrap">
                    {formatRelativeDate(new Date(openedAt).toISOString())}
                  </span>
                )}
                {isActive && <Check className="size-4 text-primary shrink-0" />}
              </div>
            );
          })}
          {filtered.length === 0 && (
            <div className="px-4 py-6 text-center text-sm text-text-subtle">No projects found</div>
          )}
        </div>

        {/* Footer actions */}
        <div className="border-t border-border">
          <button
            onClick={handleAddProject}
            className="w-full flex items-center gap-3 px-4 py-3 text-text-secondary hover:bg-surface-elevated transition-colors"
          >
            <Plus className="size-4 shrink-0" />
            <span className="text-sm">Add Project</span>
          </button>
        </div>
        <div className="flex items-center justify-between px-4 py-3 border-t border-border">
          <button
            onClick={handleSettings}
            className="flex items-center gap-2 text-text-secondary hover:text-foreground transition-colors"
          >
            <Settings className="size-4" />
            <span className="text-sm">Settings</span>
          </button>
          {version && <span className="text-xs text-text-subtle">v{version}</span>}
        </div>
      </BottomSheet>

      {/* Long-press action sheet */}
      <BottomSheet
        open={!!actionTarget && !colorPickerOpen}
        onClose={() => setActionTarget(null)}
        zIndex={60}
      >
        <div className="px-4 py-2 border-b border-border">
          <p className="text-xs font-medium text-text-secondary">{actionTarget}</p>
        </div>
        {actionItems.map((item) => {
          const Icon = item.icon;
          return (
            <button
              key={item.label}
              onClick={item.onClick}
              className={cn(
                "w-full flex items-center gap-3 px-4 py-3 text-sm transition-colors active:bg-surface-elevated",
                item.destructive ? "text-destructive" : "text-foreground",
              )}
            >
              <Icon className="size-4 shrink-0" />
              {item.label}
            </button>
          );
        })}
      </BottomSheet>

      {/* Color picker sheet */}
      <BottomSheet
        open={colorPickerOpen && !!actionTarget}
        onClose={() => { setColorPickerOpen(false); setActionTarget(null); }}
        zIndex={60}
        className="p-4 space-y-4"
      >
        <p className="text-sm font-medium">Change Color</p>
        <div className="flex flex-wrap gap-3">
          {PROJECT_PALETTE.map((c) => (
            <button
              key={c}
              type="button"
              onClick={() => setActionColor(c)}
              className={cn(
                "size-9 rounded-full border-2 transition-all",
                actionColor === c ? "border-primary scale-110" : "border-transparent",
              )}
              style={{ background: c }}
            />
          ))}
        </div>
        <div className="flex gap-2 pt-2">
          <button
            onClick={() => { setColorPickerOpen(false); setActionTarget(null); }}
            className="flex-1 py-2 text-sm text-text-secondary border border-border rounded-md"
          >Cancel</button>
          <button
            onClick={() => handleColorSave(actionTarget!, actionColor)}
            className="flex-1 py-2 text-sm bg-primary text-white rounded-md"
          >Save</button>
        </div>
      </BottomSheet>

      <ProjectChatModeDialog projectName={chatModeTarget} open={!!chatModeTarget} onClose={() => setChatModeTarget(null)} />
      <ProjectWorkNotesDialog projectName={workNotesTarget} open={!!workNotesTarget} onClose={() => setWorkNotesTarget(null)} />
    </>
  );
}
