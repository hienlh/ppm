/** Floating-window body for the agent team chart (desktop). */
import type { WindowContentProps } from "@/components/floating-window/window-content-registry";
import { OrgChartApp } from "./org-chart-app";

export default function OrgChartWindowContent(_props: WindowContentProps) {
  return <OrgChartApp mode="window" />;
}
