# PostgreSQL / MySQL TLS contract fixtures

`tests/contracts/run-p9-db-tls.sh <postgres|mysql> <oracle|paired|check>` (`PPM_RS_BINARY`, `PPM_REFERENCE`; ports 8353 Rust / 8355 TS).

- **Servers**: per engine one disposable container that serves TLS and one that never offers it (`tls-containers.sh`, labelled
  and removed by recorded id, `127.0.0.1:2835x`, no volumes). `tls-control.py` swaps the TLS container's certificate between
  scenarios on request of the sandbox and confirms the swap with a handshake from the host. Throwaway keys and CAs come from
  `certs.sh` into a 700 directory that is never mounted; the sandbox sees certificates only.
- **Scenarios**: `good` (CA-signed, IP+localhost), `dnsonly`, `wronghost`, `expired` (re-signed to live a few seconds, then
  waited out: MySQL will not load an expired certificate), `clientauth` (EKU clientAuth only), `selfsigned` (CA:TRUE),
  `selfsigned-leaf` (CA:FALSE), `selfsigned-wronghost`, `selfsigned-expired`, `selfsigned-clientauth` (a certificate the SSL
  tab's CA file lists itself), and `off` (a server that never offers TLS).
- **Cells**: every scenario x trust (none, the signing CA, another CA, the certificate itself) x host (`127.0.0.1`, `localhost`)
  x mode (absent, disable, prefer, require, verify-ca, verify-full / MySQL's names), then every alias spelling and URL
  parameter name, unknown modes, and a missing / non-PEM CA file. Each cell runs `POST /api/db/test`, and when that connects,
  saves the connection and runs `SELECT 'tlsmark-<side>-<n>'`.
- **Encryption is read off the wire**: the host-side relay (`tls-relay.py`) records, per connection, the SSLRequest / ClientHello
  and whether the marker crossed in clear text. A TLS connection must never show its marker. Both sides' wire reports and
  answers must be equal. After a PostgreSQL `N` the TS client (postgres.js under Bun) still writes a ClientHello into the
  refused connection; what follows an `N` is not compared.
- **The model** in `harness.mjs` (`expected`) is the pinned TS semantics; `oracle` fails if the TS side ever disagrees with it
  (cells whose result depends on a library detail are recorded, not asserted).
- `oracle` records `oracle/<engine>-tls.json` and lists differences in `oracle/<engine>-tls.pending.json` (empty today);
  `paired` fails on any; `check` compares the TS transcript with the committed golden.

## Where Rust and TS were found to differ, and what was done (2026-12-01)

1. A self-signed certificate handed over as its own CA (`openssl req -x509` makes CA:TRUE): TS connects, rustls refused it
   (`CaUsedAsEndEntity`). Now a presented certificate byte-equal to one in the CA file is trusted, and only that: validity
   dates, `verify-full` host name and the handshake signature are still checked (`tls.rs`, `check_trusted_leaf`).
2. MySQL `VERIFY_CA` checked the host name (mysql_async's skip never fires with rustls 0.23). MySQL now uses the same
   verifier as PostgreSQL, through `vendor/mysql_async` (`PPM-PATCH.md`), which also applies the SSL tab's client certificate.
3. Failure texts and codes now follow Node's (`unable to verify the first certificate`, `self signed certificate`,
   `certificate has expired`, `Hostname/IP does not match certificate's altnames: …`, `Code: …`, the hints, `no such file on
   the PPM host`, the BoringSSL text for a file without PEM).
4. Not enforced on purpose: the extended key usage of a certificate trusted by being listed (`selfsigned-clientauth`): TS
   connects with it. A CA-*signed* certificate with the wrong purpose is refused by both (`clientauth`).

Mutation checks (each makes `paired` fail): anchor equality off, expiry check off, host check off, MySQL chain-only mode
checking the host again.
