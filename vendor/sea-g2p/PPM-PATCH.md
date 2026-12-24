# Vendored sea-g2p 0.11.0 (ppm/177)

VieNeu-TTS turns Vietnamese (and English inside it) into phonemes with sea-g2p's normaliser and G2P engine. ppm-rs
calls the same two stages the C API does (`Normalizer::new("vi", Some(dict))`, `G2PEngine::new(dict)`), so its
phonemes are the reference's.

## Provenance and license

- Upstream: https://github.com/pnnbao97/sea-g2p at `b98ca19a1365662d70b06bf4e85dd97256629f65` (tag `v0.11.0`).
- License: Apache-2.0, unchanged; `LICENSE` is upstream's.
- Vendored: `src/` byte for byte, `LICENSE`, `README.md`. Left out: the Python package, the 63 MB dictionary
  (`sea_g2p.bin`, which ppm-rs downloads as the `sea-g2p-dict` component, pinned by SHA-256), scripts, the Thai and
  Indonesian data tools, tests and `Cargo.lock`.
- Reproduce: `diff -r <checkout>/src vendor/sea-g2p/src` prints nothing.

## Changes

Only `Cargo.toml` differs, every change marked `PPM-PATCH`:

- `crate-type` is `rlib` only (upstream adds `cdylib` for the wheel).
- PyO3 and `pyo3-build-config` are gone and nothing is on by default. `python` and `capi` stay declared as empty
  features so the `#[cfg]` blocks that name them still compile out silently; neither is enabled.
- `license` is stated.

## Versions beside ppm-server's

`regex`, `once_cell`, `rayon` and `unicode-normalization` resolve to the versions ppm-server already uses. `memmap2` 0.9
is new. `fancy-regex` stays at upstream's 0.13 (with `bit-set` 0.5), a second copy beside the 0.14 `tokenizers` pulls in:
moving it would be a source change to vendored code for no behaviour ppm-rs needs.
