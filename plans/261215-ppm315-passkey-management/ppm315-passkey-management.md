# ppm/315 — Owner-managed Remote Desktop passkeys

Implemented and validated. Both branches are rebased and ready for the manager's merge review.

## Scope and enforcement

- Native `gatekeeper.rs` / `owner_management.rs` owns one persisted PPM owner public key. Only the elevated admin pipe can bind or clear it. Existing and future passkeys on every door are covered explicitly; nothing is auto-adopted.
- The ordinary Windows control pipe transports a 30-second, single-attempt P-256 challenge. The signature binds service identity, nonce, operation and opaque selector. A Windows login alone grants no list/remove access. No bearer token crosses the pipe.
- Rust `ops/console_host_passkeys.rs` derives the signing key with a separate domain from the existing high-entropy PPM login token. Token rotation changes the key; management fails closed until admin reprovisioning. No additional private-key file or bearer fallback was introduced.
- Rust owner-authenticated GET routes expose the provisioning public key and safe passkey list. Assistant MCP authenticates its existing session token; list returns only safe metadata. Remove always waits for the existing approval broker, rejects auto-approval, and rechecks owner and passkey details before revoking.
- The card identifies the passkey and door and warns that synced-passkey removal revokes every copy on every device. Active access and resume tickets are revoked after removal is persisted.
- `settings_get` records `remote_desktop.passkeys` as `owner-read-only`, `remote_desktop.passkey_remove` as `always-card`, and `remote_desktop.owner_binding` as `administrator-only`. `settings_set` refuses all three.

This is a passkey inventory, not a physical-device inventory. Names are untrusted labels. `synced` reflects known backup eligibility; unknown legacy state stays unknown. Actual synced devices/copies cannot be enumerated.

## Validation

- Mac native unit/integration suite: **287 passed**; native Windows GNU cross-build passed.
- Mac native Clippy passed with existing warnings.
- Windows synthetic Console Host and software ES256 authenticator: **12 checks passed**, including no proof, wrong key, replay, control-pipe binding refusal, safe metadata, revocation and rejected reuse.
- Mac Rust targeted tests: **5 passed**; existing Assistant settings tests: **74 passed**. `provider_lint`: **28 passed**, including repo scan.
- Mac Rust Windows GNU cross-build passed with `console-host-test-pipes` solely for the scratch harness. This test build must not be installed.
- Full TypeScript check passed; actual ApprovalCard fixture Vite build passed.
- Windows Chrome Assistant harness: **9 checks passed**. Real Rust HTTP/MCP, real native signed challenges, software passkey and actual ApprovalCard component. Both Assistant list/remove run through MCP. No/wrong HTTP authentication and no MCP authentication are refused; Full mode retains the passkey while the mandatory card waits; browser Allow removes it and ends the active viewer. No browser page errors.
- [Desktop removal card](removal-card-desktop.png), [phone-sized removal card](removal-card-phone.png), [safe card event](removal-card.json), [browser results](results.json).

The model boundary is deterministic and invokes the actual tools; no external AI credentials are used. The screenshot harness renders the real component with the real broker event and sends its answer to the real Assistant WebSocket. It does not boot the entire PPM navigation shell. Initial harness runs exposed missing scratch cwd and a Windows `.mjs` launch mismatch; creating the isolated cwd and a `.cmd` launcher fixed the fixture. No production code change was needed.

No separate Windows-account logon was tested, as agreed with the manager. No accounts or OS setup were changed. No real credentials/service, live database, screen capture or native OS input was used. Synthetic service/PPM homes and browser profiles are under `D:\ppm-wt\ppm315-artifacts`; test processes are stopped by exact owned PID. Browser coverage is Windows Chrome, including a phone-sized viewport, not phone hardware.

Root performed the review; no subagents were used after the manager prohibited them. Reviewed admin/control separation, challenge replay/expiry and rotation, response allowlists, mandatory card in Full mode, and persistence before revocation success.

## Delivery and administrator install card

- Native branch: `feat/ppm315-passkey-management-native`, tip **31f2cb6aa**, rebased onto `origin/main` **fa32fa352**.
- Rust/viewer branch: `feat/ppm315-passkey-management`, rebased onto `origin/release/0.28.0-beta.2` **ffd8b7f1f**.
- Rebase changed no native, Rust or frontend source relative to the tested implementation.
- Native executable: `D:\ppm-wt\ppm315-artifacts\ppm-console-host.exe`.
- Native executable SHA-256: `729423e8c010ba7122ff3ff59b6f6d01def16d99d6b1248a1e04d71f3cf6ff97`.

The authorized installer must first deploy the normal Rust PPM build containing this change through the project's normal install workflow. **Do not install the scratch test-pipes server executable.** Retrieve the public key from owner-authenticated `GET /api/console-host/owner-public-key`. Never copy the PPM login token into chat or an install command.

Then **a Windows administrator**, in **elevated 64-bit PowerShell**, runs these in order. The first command updates the native companion; the second explicitly delegates all current/future passkeys to that PPM owner:

```powershell
powershell.exe -ExecutionPolicy Bypass -File "D:\ppm-wt\ppm315-native\native\ppm-console-host\packaging\windows\update.ps1" -Source "D:\ppm-wt\ppm315-artifacts" -Sha256 "729423e8c010ba7122ff3ff59b6f6d01def16d99d6b1248a1e04d71f3cf6ff97"
& "$env:ProgramFiles\PPM Console Host\ppm-console-host.exe" bind-ppm-owner '<publicKey returned by owner-public-key>' --all-passkeys
```

For the combined ppm/314 update, append `-Ui '<approved ppm/314 viewer package directory>'` to the first command once the merge/install chat has finalized that package. That directory and public key are deliberate install-time inputs; this task never reads real owner credentials or provisions the live service. The binding command must follow a successful native update.

Changing the PPM password/token requires repeating the binding command. To revoke delegation, the administrator runs `& "$env:ProgramFiles\PPM Console Host\ppm-console-host.exe" clear-ppm-owner`.

No merge, push or install performed.

Unresolved: the merge/install chat must supply the finalized ppm/314 UI package directory and the owner's public key at install time. No implementation blocker remains.
