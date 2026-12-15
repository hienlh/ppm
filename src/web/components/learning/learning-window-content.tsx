/** Floating-window body for Learning (desktop). */
import type { WindowContentProps } from "@/components/floating-window/window-content-registry";
import { LearningApp } from "./learning-app";

export default function LearningWindowContent(_props: WindowContentProps) {
  return <LearningApp mode="window" />;
}
