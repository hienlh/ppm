# VieNeu-TTS fixtures (ppm/177)

- `vieneu_tokenizer.json` and `vieneu_config_fp32.json` are `onnx_update/tokenizer.json` and `onnx_update/config.json` of
  [pnnbao-ump/VieNeu-TTS-v3-Turbo](https://huggingface.co/pnnbao-ump/VieNeu-TTS-v3-Turbo) at revision
  `b5daee790bf7f94da74232259b4d8388dd2b80a7`, unchanged. Apache-2.0 (the repository's `LICENSE` and `NOTICE`).
- `vieneu_golden.json` (ONNX Runtime 1.32) and `vieneu_golden_ort128.json` (1.28.0, nearest to the 1.28.2 sherpa-onnx
  ships) are the Python reference's model answers for the six p177 sentences (vieneu 3.8.7, sea-g2p 0.11.0, tokenizers
  0.22.2), written by `gen_vieneu_golden.py`; versions, threads and model revisions are under `generator`. The whole
  arrays they name (prompt embeddings, hidden state before every frame, PCM; ~40 MB of `.npy`) are not committed: the
  generator writes them to a folder the test is given as `PPM_RS_TTS_GOLDEN_ARRAYS`, and each is checked by SHA-256.
  ONNX Runtime 1.28 refuses external data reached through a symlink, so run the generator on a dereferenced copy of
  the Hugging Face snapshots (`cp -rL`), not on the cache itself.
- `vieneu_forced_baseline.py` runs the reference under one runtime fed the other runtime's frames: how far two correct
  runs drift apart, which is what the parity test's limits (`FP32`, `INT8` in `vieneu/parity.rs`) are measured from.
- `vieneu_text_golden.json` is the reference's text pipeline (sentences, normalised sentences, chunks, pauses, phonemes,
  syllables, frame caps; the packing stage at other ceilings; the audio join helpers on formula signals), written by
  `gen_vieneu_text_golden.py` from the six p177 sentences, the 552-character paragraph and the edge cases listed in it.
  Recognised emotion cues are removed before the reference runs, as ppm-rs does. Everything but the normaliser and the
  G2P is checked on every `cargo test`; those two need the dictionary:
  `PPM_RS_TTS_ASSETS=<folder with sea_g2p.bin> cargo test -p ppm-server vieneu::text -- --ignored`.
