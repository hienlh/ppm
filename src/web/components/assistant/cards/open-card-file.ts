/**
 * Opening a file from a report card (`payload.files`): a read-only viewer tab (`type: "card-file"`)
 * that reads the file by its id from `/api/card-files/<id>`, the same route Download uses. It never
 * goes through the editor or the file doors (`/api/fs/*`): the route names one copy PPM registered,
 * answers only GET, and takes an id PPM made, never a path.
 *
 * A plain function so a card's button and a `/card-file/<id>` address (the link on a Telegram card)
 * both reach it. Opening the same file again focuses its tab.
 */
import { usePanelStore } from "@/stores/panel-store";

export interface OpenCardFileInput {
  id: string;
  /** The file's name for the tab's title while it loads; the viewer reads the real one by id. */
  name?: string;
}

/** The tab's id, or "" when nothing opened. */
export async function openCardFile({ id, name }: OpenCardFileInput): Promise<string> {
  return usePanelStore.getState().openTab({
    type: "card-file",
    title: name ?? "File",
    projectId: null,
    closable: true,
    metadata: { fileId: id },
  }) ?? "";
}
