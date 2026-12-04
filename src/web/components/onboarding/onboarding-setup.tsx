import { useRef } from "react";
import { Sparkles, Code, MessageSquare } from "@/lib/icons";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { useOnboardingStore } from "@/stores/onboarding-store";
import type { OnboardingGoal } from "@/lib/onboarding/onboarding-types";

const goals: Array<{ id: OnboardingGoal; title: string; body: string; icon: typeof Sparkles }> = [
  { id: "ai", title: "Work with AI", body: "Ask about a project and find your conversation again.", icon: MessageSquare },
  { id: "explore", title: "Explore a project", body: "Open a file and search through your project.", icon: Sparkles },
  { id: "developer", title: "Use development tools", body: "Find the terminal, Git changes and run instructions.", icon: Code },
];

/**
 * The tour's one question: what to try first. It used to ask how familiar the user was first, but
 * that only picked between three wordings of the same steps, so the steps now always use the
 * fullest one (`chooseGoal` sets it).
 */
export function OnboardingSetup({ projectName }: { projectName?: string }) {
  const store = useOnboardingStore();
  const opener = useRef(document.activeElement as HTMLElement | null);
  return <Dialog open onOpenChange={(open) => { if (!open) store.dismiss(); }}>
    <DialogContent onCloseAutoFocus={(event) => {
      event.preventDefault();
      const target = opener.current?.isConnected ? opener.current : document.querySelector<HTMLElement>('aside[aria-label="PPM guided tour"] button');
      target?.focus();
    }} className="max-h-[90dvh] overflow-y-auto sm:max-w-[520px] p-5 sm:p-7">
      <div className="grid gap-4">
      <div className="text-xs font-medium tracking-widest uppercase text-primary">Your first steps</div>
      <DialogTitle className="text-2xl leading-tight">What would you like to do first?</DialogTitle>
      <DialogDescription>Every path is available to you. Start with something useful.</DialogDescription>
      <div className="grid gap-3 mt-1">
        {goals.map(({ id, title, body, icon: Icon }) =>
          <button key={id} onClick={() => { store.chooseGoal(id); store.start(projectName); }} className="flex items-start gap-4 rounded-lg border border-border bg-surface p-4 text-left hover:border-primary focus-visible:outline-2 focus-visible:outline-primary">
            <Icon className="size-5 shrink-0 text-primary mt-0.5" /><span><span className="block font-medium text-sm">{title}{id === "ai" && <span className="ml-2 text-xs text-primary">Suggested</span>}</span><span className="block mt-1 text-sm text-text-secondary">{body}</span></span>
          </button>)}
      </div>
      <div className="flex items-center justify-end">
        <Button variant="ghost" className={`${TEXT_BUTTON} text-text-secondary`} onClick={store.dismiss}>I'll explore on my own</Button>
      </div>
      </div>
    </DialogContent>
  </Dialog>;
}
