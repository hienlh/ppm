/** Stable service codes only. Older services cannot tell the viewer which check failed. */
export const PASSKEY_FAILURE_TEXT: Record<string, string> = {
  "auth-failed": "The machine rejected the sign-in, but this service version did not send the reason. Try the same passkey used on your other device, or use an enrolment code.",
  "auth-unknown-credential": "This passkey is not enrolled with this machine. Choose your existing Remote Desktop passkey, or enrol with a code.",
  "auth-wrong-path": "This passkey belongs to another Remote Desktop connection. Open the address where you enrolled it, or use a code for this connection.",
  "auth-origin": "This address or the page around it does not match where this passkey was enrolled. Open the original Remote Desktop address, including its port.",
  "auth-rp-id": "This passkey belongs to another website. Choose the passkey for this machine's address.",
  "auth-counter": "This device-bound passkey's security counter did not advance. Use another enrolled passkey, or enrol a new one with a code.",
  "auth-signature": "This passkey could not prove its identity. Choose your existing Remote Desktop passkey, or enrol a new one.",
  "auth-user-verification": "The passkey did not confirm it was you. Unlock your passkey manager or device, then try again.",
  "auth-challenge": "The sign-in request expired or belongs to another connection. Try again for a fresh request.",
  "auth-backup-flags": "The passkey's sync information is inconsistent. Try again from your passkey manager, or enrol a new passkey.",
  "auth-invalid-response": "The passkey response was incomplete or unsupported. Try another browser or enrol a new passkey.",
  "auth-invalid-code": "This code expired, was already used, or belongs to another connection. Get a new code for this address.",
};

export function isPasskeyFailure(reason: string | null): boolean {
  return !!reason && Object.hasOwn(PASSKEY_FAILURE_TEXT, reason);
}

export function enrolmentSteps(path: string): string {
  if (path === "direct") return "On an enrolled device, open this same Tailscale address and choose Add a device. Enter its Tailscale code here. If it offers only a code for PPM, use that code in PPM's Remote Desktop instead; the service needs an update for Tailscale codes.";
  if (path === "relay") return "On an enrolled device, open Remote Desktop through PPM and choose Add a device. Enter its code here.";
  return "Ask the machine owner for a one-time code for this tunnel address. Codes for Tailscale or PPM do not work here.";
}
