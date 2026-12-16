# VieNeu-TTS fixtures (ppm/177)

- `vieneu_tokenizer.json` and `vieneu_config_fp32.json` are `onnx_update/tokenizer.json` and `onnx_update/config.json` of
  [pnnbao-ump/VieNeu-TTS-v3-Turbo](https://huggingface.co/pnnbao-ump/VieNeu-TTS-v3-Turbo) at revision
  `b5daee790bf7f94da74232259b4d8388dd2b80a7`, unchanged. Apache-2.0 (the repository's `LICENSE` and `NOTICE`).
- `vieneu_golden.json` is what the Python reference (vieneu 3.8.7, sea-g2p 0.11.0, tokenizers 0.22.2) answers, written
  by `gen_vieneu_golden.py`; the versions and model revisions are inside it under `generator`.
