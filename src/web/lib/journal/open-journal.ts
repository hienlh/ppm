/**
 * Opens a project's journal (or All projects') as a tab, on a given day when one is named. One tab
 * per journal: opening it again focuses it and moves it to the day asked for.
 */
import { usePanelStore } from "@/stores/panel-store";
import { useJournalViewStore } from "@/stores/journal-view-store";
import { JOURNAL_ALL_PROJECTS } from "../../../shared/journal";

export function journalTabTitle(project: string): string {
  return project === JOURNAL_ALL_PROJECTS ? "Journal · All projects" : `Journal · ${project}`;
}

export function openJournal(target: { project: string; day?: string }): string {
  if (target.day) useJournalViewStore.getState().request(target.project, target.day);
  const store = usePanelStore.getState();
  return store.openTab({
    type: "journal",
    title: journalTabTitle(target.project),
    projectId: store.currentProject ?? (target.project === JOURNAL_ALL_PROJECTS ? null : target.project),
    closable: true,
    metadata: { journalProject: target.project },
  });
}
