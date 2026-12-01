# Local patch to mysql_async 0.37.1

`mysql_async` builds its rustls client config itself and offers no way to give it a certificate verifier, and its own
`skip_domain_validation` never fires with rustls 0.23 (it looks for the text `NotValidForName` in an error that now prints
`certificate not valid for name`). PPM needs one verifier for PostgreSQL and MySQL (a configured self-signed certificate
trusted by equality, chain-only mode, Node-style error texts), so `SslOpts` gains `with_rustls_config(Some(config))` and
`build_tls_connector` returns a connector over that config unchanged when it is set.

Every changed line is marked `PPM-PATCH` (`src/opts/mod.rs`, `src/io/tls/rustls_io.rs`). In `Cargo.toml` only the `[[test]]`
entries (files not vendored) are removed. Tests and READMEs are left out.

## Provenance and license

- Upstream: mysql_async 0.37.1 from crates.io (https://github.com/blackbeam/mysql_async), `.crate` sha256
  `40d11da0e2d9fad4640c9f9198ee431c6d68444568f83ef1f10f3367270071e4`.
- License: MIT OR Apache-2.0, unchanged; `LICENSE-MIT` and `LICENSE-APACHE` are kept.
- Reproduce the patch: `diff -ru ~/.cargo/registry/src/*/mysql_async-0.37.1/src vendor/mysql_async/src`.
- Remove this directory and the `[patch.crates-io]` entry once upstream accepts a custom rustls config.
