/**
 * The Antigravity pane's two dialogs, moved out of the pane unchanged: adding (or signing in again
 * to) a Google account with the pasted-code PKCE flow, and choosing the rotation strategy.
 */
import { ExternalLink, Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { cn } from "@/lib/utils";
import type { AntigravityLogin } from "./use-antigravity-login";
import type { AntigravityStrategy } from "./use-antigravity-accounts";

const STRATEGIES: { value: AntigravityStrategy; label: string; hint: string }[] = [
  { value: "round-robin", label: "Round-robin", hint: "Take the next account each time." },
  { value: "fill-first", label: "Fill-first", hint: "Stay on one account until it runs out." },
  { value: "lowest-usage", label: "Lowest usage", hint: "Pick whichever has the most left." },
];

export function AntigravitySignInDialog({ login: l }: { login: AntigravityLogin }) {
  return (
    <Dialog open={l.open} onOpenChange={(open) => { if (!open) l.close(); }}>
      <DialogContent className="sm:max-w-md max-h-[90dvh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle className="text-sm">{l.reloginAccount ? `Sign in again — ${l.reloginAccount.label}` : "Add Antigravity Account"}</DialogTitle>
          <DialogDescription className="text-xs leading-relaxed">
            {l.reloginAccount
              ? "Sign in with Google to refresh this account's OAuth credentials."
              : "Sign in with a Google account using Antigravity's OAuth PKCE flow. Each account is stored in its own isolated directory."}
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-3">
          {!l.reloginAccount && (
            <div className="space-y-1.5">
              <Label htmlFor="agy-label" className="text-xs">Label (optional)</Label>
              <Input id="agy-label" placeholder="e.g. Personal, Work, Shopee 2" value={l.label} onChange={(e) => l.setLabel(e.target.value)}
                disabled={l.loginStarting || l.submittingCode} className="text-xs" />
            </div>
          )}
          <div className="rounded-md border p-3 space-y-2.5">
            <p className="text-[11px] font-medium">Google OAuth Sign-In</p>
            {!l.loginFlow ? (
              <Button size="sm" className="w-full cursor-pointer gap-1.5" onClick={() => void l.startLogin()} disabled={l.loginStarting}>
                {l.loginStarting ? <><Loader2 className="size-4 animate-spin" /> Generating Google sign-in link...</> : <><ExternalLink className="size-4" /> Sign in with Google</>}
              </Button>
            ) : (
              <div className="space-y-2.5 text-xs">
                <div className="flex items-center justify-between gap-2">
                  <a href={l.loginFlow.authUrl} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1.5 font-medium text-primary hover:underline">
                    <ExternalLink className="size-3.5" /> Open Google Sign-In page
                  </a>
                  <button type="button" onClick={l.startOver} disabled={l.submittingCode} className="text-[11px] text-muted-foreground hover:text-foreground underline cursor-pointer">Start over</button>
                </div>
                <p className="text-muted-foreground leading-relaxed">
                  1. Open the link above and sign in with your Google account.
                  <br />
                  2. Copy the authorization code (or the full callback URL) shown after signing in and paste it below:
                </p>
                <div className="space-y-1.5">
                  <Label htmlFor="agy-auth-code" className="text-xs">Authorization Code or Callback URL</Label>
                  <Input id="agy-auth-code" type="text" autoComplete="off" spellCheck={false} placeholder="4/0A... or https://antigravity.google/oauth-callback?code=..."
                    value={l.authCode} onChange={(e) => l.setAuthCode(e.target.value)} disabled={l.submittingCode} className="text-xs font-mono" />
                </div>
                <Button size="sm" className="w-full cursor-pointer gap-1.5" onClick={() => void l.submitCode()} disabled={!l.authCode.trim() || l.submittingCode}>
                  {l.submittingCode && <Loader2 className="size-3.5 animate-spin" />}
                  Verify & Save Account
                </Button>
              </div>
            )}
          </div>
        </div>
        {l.dialogErr && <div role="alert" className="text-[11px] p-2 rounded bg-error/10 text-error">{l.dialogErr}</div>}
        <DialogFooter>
          <Button size="sm" variant="outline" className="text-xs cursor-pointer" onClick={l.close}>Cancel</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function AntigravityRotationDialog({ open, onOpenChange, strategy, onChange }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  strategy: AntigravityStrategy;
  onChange: (s: AntigravityStrategy) => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle className="text-sm">Antigravity Rotation</DialogTitle>
          <DialogDescription className="text-xs leading-relaxed">How a new chat chooses among your enabled Antigravity accounts.</DialogDescription>
        </DialogHeader>
        <div className="space-y-2">
          {STRATEGIES.map((s) => (
            <button key={s.value} type="button" onClick={() => onChange(s.value)} aria-current={strategy === s.value ? "true" : undefined}
              className={cn("w-full text-left rounded-md border px-3 py-2.5 cursor-pointer transition-colors",
                strategy === s.value ? "border-primary bg-primary/10" : "border-border hover:bg-accent/50 active:bg-accent")}>
              <p className="text-sm font-medium">{s.label}</p>
              <p className="text-xs text-muted-foreground">{s.hint}</p>
            </button>
          ))}
        </div>
        <DialogFooter>
          <Button size="sm" variant="outline" className="text-xs cursor-pointer" onClick={() => onOpenChange(false)}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
