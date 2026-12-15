# ppm/314: synced passkeys and clearer enrolment

## Finding

There is no per-device passkey enrolment requirement. A credential is bound to a Console Host machine,
door (`direct`, `relay`, or `tunnel`), RP ID and exact origin. A new browser can authenticate using its
synced passkey without a local pin: the passkey userHandle must identify the service's signed machine key.
Tailscale permits another untagged node belonging to the same owner. Node identity restricts resume
tickets, not a fresh passkey sign-in.

The installed Windows binary reproduced a verifier bug on an isolated synthetic service: a synced
credential whose counter changes from nonzero to zero is rejected. BE/BS with zero throughout works,
as does the same direct origin framed in PPM. Changing the signed origin/port is rejected as intended.
The same tests pass with the patched Windows binary, preserving origin and door checks.

**The exact check that rejected the user's Mac remains unconfirmed.** SYSTEM service logs were not
readable without admin; available relay logs only showed encrypted byte counts and closure. No real
credential store, database, live screen or OS input was accessed. No origin allowlist was broadened on
an unproven hypothesis.

## Changes

- Synced credentials (BE) accept zero and non-monotonic counters. Device-bound credentials retain the
  advancing-counter check. BS without BE and changes to known BE are rejected; signatures, challenges,
  UV/UP, RP ID, origin, framing and door checks remain mandatory.
- Stored `backupEligible: boolean | absent` records eligibility. Legacy absence is learned only after a
  valid signed assertion under the gatekeeper lock. This is not owner/device metadata; later Assistant
  management still needs owner-scoped authorization, and revoking a synced credential revokes all copies.
- Fixed public error codes explain unknown/wrong passkey, wrong door/origin/RP, counter, signature,
  verification, challenge, backup flags, invalid response or invalid code. No untrusted assertion data is
  included. Old service `auth-failed` is described honestly as lacking a reason.
- Every door offers an existing synced passkey first, including browsers with no pin. Errors offer
  **Enrol this device** immediately, opening the existing one-time-code form.
- `enroll-code-request{path?: direct|relay}` requests the current door. Missing path retains legacy relay
  behavior. An authenticated direct session can explicitly issue a direct code without admin, within the
  existing three-code/session cap. Relay still needs a fresh passkey scan and cannot issue direct codes;
  tunnel cannot issue codes. Responses label the actual door, including with an older service. Direct QR
  links open the direct address with the code in the fragment. No automatic enrolment was added.

## Workaround before shipping

On the Mac, open the exact working direct address top-level and explicitly select the same Remote
Desktop passkey in 1Password. A separately created credential or different address/port will not match.
If the existing service still refuses it, the current **Add a device** code is relay-only: use that code
in PPM's **Remote Desktop through PPM**, even when the code was issued from a direct session. Do not
enter an old relay code at `:8444`. The patch enables direct invitations without administrator access.

## Validation

- Mac: complete native `cargo test --lib --tests`: **284 tests passed**; Windows GNU Console Host cross-build passed.
- Windows: software ES256 authenticator against the new binary in isolated developer mode, synthetic
  screen and HTTP/WS only: **26 checks passed**. Covers BE/BS zero, nonzero-to-zero, new browser/no pin,
  direct/top-level/framed, relay, wrong origin, unknown credential, signature/challenge/flags failures,
  cross-door rejection, direct code redemption, enrolment after rejection and relay privilege boundary.
- Mac: **14 UI unit tests passed**, including each error reason and optional request-path validation.
- Windows Chrome scratch page: **24 error screens/actions and 8 enrolment/invitation layouts passed**,
  desktop 1280×900 and phone viewport 390×844; 12 screenshots. This is responsive-layout coverage,
  not Safari/iPhone hardware or a real 1Password extension test.
- Full TypeScript check passed; `cargo test -p ppm-server -- provider_lint`: **28 tests passed**, including repo scan.
- Native `cargo clippy --lib --tests` passed with existing warnings (argument counts, enum size and test/style suggestions).
- `git diff --check` passed. No push, merge, install or live-service mutation.

## Delivery

Viewer: `fix/ppm314-passkey` from release base `2f12b96c4`, implementation `f85504d83`.
Native: `fix/ppm314-passkey-native` from main `2f33397f9`, tip `c2c0f5417`.

Ship the native service and viewer changes together for the complete fix. The release base does not
contain the native crate implementation: the release integrator must bring the companion native change
through its native packaging path, not assume the viewer commit updates the installed SYSTEM service.
Rebuild the standalone Console Host UI as well as PPM's viewer; the native binary build alone does not
replace a signed UI release. Old viewers retain relay invitation semantics; new viewers label old-service
responses correctly. No change to Assistant tools is included.

Screenshots (all synthetic data):

- [Desktop error](ppm314/desktop-error.png), [phone error](ppm314/phone-error.png)
- [Desktop enrolment](ppm314/desktop-use-code.png), [phone enrolment](ppm314/phone-use-code.png)
- [Desktop direct invitation](ppm314/desktop-direct-invite.png), [phone direct invitation](ppm314/phone-direct-invite.png)

WebAuthn reference: [backup eligibility, backup state and assertion verification](https://www.w3.org/TR/webauthn-3/).

Unresolved: which verifier check failed in the user's actual Mac attempt; real password-manager/browser
confirmation after the approved release ships.
