import { useLayoutEffect, useRef, type ReactNode } from "react";
import { parkProject } from "./park-element";

/** One mounted project; only the active one is on screen. */
export function ProjectSlot({ active, children }: { active: boolean; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (ref.current) parkProject(ref.current, !active);
  }, [active]);
  return (
    <div ref={ref} className="flex-1 overflow-hidden pb-12 md:pb-0">
      {children}
    </div>
  );
}
