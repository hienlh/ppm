/** A key written as a key cap. Only drawn where there is a keyboard to press it (`md` and up). */
export function Kbd({ children, className = "" }: { children: string; className?: string }) {
  return <kbd className={`inline-grid h-[18px] min-w-[18px] place-items-center rounded-[5px] border border-b-2 border-border bg-panel-2 px-1 font-mono text-[10px] font-semibold leading-none text-text-secondary ${className}`}>{children}</kbd>;
}
