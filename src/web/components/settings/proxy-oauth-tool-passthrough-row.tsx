import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";

/**
 * The API Proxy switch for tool requests on subscription accounts. Off, such a request is refused with this
 * switch named; on, it goes straight to Anthropic on the account, so the proxy key's holder gets that account's
 * raw API (its tools run on the caller's machine, never on this one).
 */
export function ProxyOauthToolPassthroughRow({
  checked,
  disabled,
  onChange,
}: {
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <div className="flex items-center justify-between gap-3" data-settings-field="proxy.oauth_tool_passthrough">
      <div className="space-y-0.5">
        <Label className="text-xs">Pass tool requests through on subscription accounts</Label>
        <p className="text-[11px] text-muted-foreground">
          Lets Claude Code and other tool-running clients use a subscription account through the proxy key: its
          requests go straight to Anthropic as sent, which is raw use of that account by anyone holding the key.
          Anthropic's terms may not allow this use of a subscription.
        </p>
      </div>
      <Switch checked={checked} onCheckedChange={onChange} disabled={disabled} />
    </div>
  );
}
