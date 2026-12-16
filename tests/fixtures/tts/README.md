# VieNeu-TTS fixtures (ppm/177)

- `vieneu_tokenizer.json` and `vieneu_config_fp32.json` are `onnx_update/tokenizer.json` and `onnx_update/config.json` of
  [pnnbao-ump/VieNeu-TTS-v3-Turbo](https://huggingface.co/pnnbao-ump/VieNeu-TTS-v3-Turbo) at revision
  `b5daee790bf7f94da74232259b4d8388dd2b80a7`, unchanged. Apache-2.0 (the repository's `LICENSE` and `NOTICE`).
- `vieneu_golden.json` is what the Python reference (vieneu 3.8.7, sea-g2p 0.11.0, tokenizers 0.22.2) answers, written
  by `gen_vieneu_golden.py`; the versions and model revisions are inside it under `generator`.
- `vieneu_text_golden.json` is the reference's text pipeline (sentences, normalised sentences, chunks, pauses, phonemes,
  syllables, frame caps; the packing stage at other ceilings; the audio join helpers on formula signals), written by
  `gen_vieneu_text_golden.py` from the six p177 sentences, the 552-character paragraph and the edge cases listed in it.
  Recognised emotion cues are removed before the reference runs, as ppm-rs does. Everything but the normaliser and the
  G2P is checked on every `cargo test`; those two need the dictionary:
  `PPM_RS_TTS_ASSETS=<folder with sea_g2p.bin> cargo test -p ppm-server vieneu::text -- --ignored`.
