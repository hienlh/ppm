import { usePanelStore } from "@/stores/panel-store";
import { useProjectStore } from "@/stores/project-store";

/**
 * Brings up a registered project's workspace, the way a notification for it does. A tab tagged
 * with a project is only shown in that project's layout (`visibleTabs`), so anything opening one
 * from elsewhere (an AI chat's tool, a report card's file) switches first. A project this browser
 * does not know, or none, leaves the workspace as it is.
 */
export function showProjectWorkspace(projectName: string | null | undefined): void {
  if (!projectName || usePanelStore.getState().currentProject === projectName) return;
  const project = useProjectStore.getState().projects.find((p) => p.name === projectName);
  if (!project) return;
  useProjectStore.getState().setActiveProject(project);
  // Right away rather than on the app's effect, so the tab lands in this project's layout.
  usePanelStore.getState().switchProject(projectName);
}
