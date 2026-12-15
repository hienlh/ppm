import type { ElementType } from "react";
import type { FeatureBadgeId } from "@/lib/feature-badges";
import type { RailEntry } from "@/lib/rail/rail-model";
import type { RailCountTone } from "./nav-section-rail";

/** One rail item, wherever it is shown: on the rail, in More, or in Customize rail. */
export interface RailItem extends RailEntry {
  label: string;
  icon: ElementType;
  featureBadge?: FeatureBadgeId;
  /** Its section is the open one, or its window is shown. */
  active?: boolean;
  /** A count in the corner (panels): Tasks, Git (grey), Jira. */
  badge?: number;
  badgeTone?: RailCountTone;
  /** A count that waits on the user, drawn red: the Assistant's cards, the agent team. */
  alert?: number;
  /** A dot: unread chats (accent), or something that went wrong (error). */
  dot?: boolean;
  dotTone?: "accent" | "error";
  /** Opens it. `anchor` is the button it was opened from, for the ones that open a popover. */
  open: (anchor: DOMRect) => void;
}
