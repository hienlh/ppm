# Console Host owner management

Console Host has one explicitly delegated PPM owner. This grants management of **all existing
and future passkeys on all doors** of that service. It is not per-credential ownership or a
physical-device inventory. A synced passkey can exist on several devices; removing it revokes
every copy. Unknown backup eligibility remains unknown.

## Provisioning (required on the install card)

1. The PPM owner signs in to PPM with authentication enabled. Retrieve
   `GET /api/console-host/owner-public-key` using that authenticated PPM connection. The response
   contains only a public key and the exact `provisioningCommand`; never copy the login token
   into a chat or shell command.
2. **A Windows administrator runs this in an elevated Windows terminal**, using the installed
   Console Host executable and the public key from step 1:

   ```powershell
   ppm-console-host.exe bind-ppm-owner <publicKey> --all-passkeys
   ```

   This explicitly delegates every existing and future Console Host passkey to that PPM owner.
   It replaces an earlier owner binding. There is no automatic adoption.
3. To revoke delegation, the administrator runs:

   ```powershell
   ppm-console-host.exe clear-ppm-owner
   ```

The binding is persisted beside the passkeys in the protected native credential store. The
private management key is derived with a separate domain from PPM's already-held login token;
it is never written separately or exposed through HTTP/MCP. Changing PPM's password/token
changes that key. Management then fails closed until the administrator repeats provisioning.
Existing viewer passkeys continue working; reprovisioning does not enrol a viewer.

## Enforcement

- Native `owner_management.rs`, under the gatekeeper: bounded 30-second challenges, one
  attempt each; P-256 signature binds nonce, service identity, operation and opaque passkey
  selector. Admin pipe alone can provision or clear. The ordinary control pipe can transport
  signed requests but a Windows login alone grants no management authority.
- Rust `ops/console_host_passkeys.rs`: derives/signs only with PPM authentication enabled,
  retains the named-pipe server identity check, allowlists returned metadata. HTTP list and
  public-key routes additionally require the owner bearer even if global auth is disabled.
  There is no raw HTTP removal endpoint.
- Assistant `remote_desktop_passkeys.rs`: list is read-only; removal builds its card from
  current service metadata, always asks, rejects automatic approval, revalidates the owner and
  passkey details after approval, then removes. Revocation persists before success and ends
  the credential's current session and resume tickets.
- `settings_get` documents `remote_desktop.passkeys` (`owner-read-only`),
  `remote_desktop.passkey_remove` (`always-card`), and `remote_desktop.owner_binding`
  (`administrator-only`). `settings_set` refuses these keys and points to the dedicated tool
  or administrator. Their protection cannot be weakened in settings.

No raw credential ID, public credential key, assertion, owner proof or login token appears in
the list, removal card or response. Passkey names are untrusted labels, not verified devices.

## Scratch validation

Native developer mode supports `--owner-public-key` and `--control-pipe` for isolated tests.
It rejects protected pipe names. Use fresh state, HOME and PPM_RS_HOME, synthetic screen only;
never point it at the installed service or a real credential store.
