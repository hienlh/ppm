# ppm/177: the Python reference's answers for ppm-rs's VieNeu engine to match (plan 261216 §3).
# Run by hand in the reference venv (vieneu 3.8.7, sea-g2p 0.11.0, tokenizers 0.22.2), never from cargo:
#   HF_HUB_OFFLINE=1 <venv>/bin/python -I tests/fixtures/tts/gen_vieneu_golden.py \
#     tests/fixtures/tts/vieneu_golden.json <VieNeu-TTS-v3-Turbo snapshot> <MOSS-Audio-Tokenizer-Nano-ONNX snapshot> <voices_v3_turbo.json>
# argv: out.json  vieneu_snapshot_dir  moss_snapshot_dir  voices_json
# Greedy (temperature 0) so the frames are deterministic; repetition penalty 1.2 / window 64 as production.
import sys, json, math
import numpy as np
out_path, vd_root, cd = sys.argv[1], sys.argv[2], sys.argv[3]
from vieneu._v3_turbo_engine.onnx_runtime_lite import OnnxV3LiteEngine
from vieneu._v3_turbo_engine.rep_history import RepetitionHistory, DEFAULT_REP_WINDOW
from vieneu_utils.phonemize_text import phonemize_text_with_emotions
from vieneu_utils.core_utils import strip_encoder_pad_frame, max_expected_frames

TEXT = "Xin chào anh, em đã deploy xong bản mới."
TOKENIZER_CASES = [
    TEXT,
    "Lỗi nằm ở hàm parseConfig, em sửa xong rồi chạy lại cargo test.",
    "Một hai ba, 09:30, OK!",
]
voices = json.load(open(sys.argv[4], encoding="utf-8"))
name = voices["default_voice"]
preset = voices["presets"][name]
speaker_emb = np.asarray(preset["speaker_emb"], np.float32)
ref_codes = strip_encoder_pad_frame(np.asarray(preset["codes"], np.int64))

from importlib.metadata import version
import onnxruntime
result = {"generator": {"vieneu": version("vieneu"), "sea-g2p": version("sea-g2p"), "tokenizers": version("tokenizers"),
                        "onnxruntime": onnxruntime.__version__, "numpy": np.__version__,
                        "vieneu_revision": vd_root.rstrip("/").rsplit("/", 1)[-1], "moss_revision": cd.rstrip("/").rsplit("/", 1)[-1]},
          "text": TEXT, "voice": name, "ref_frames": int(ref_codes.shape[0]), "tokenizer": [], "variants": {}}
phonemes = phonemize_text_with_emotions(TEXT)
result["phonemes"] = phonemes
result["max_expected_frames"] = int(max_expected_frames(phonemes))

for sub in ["onnx_update", "onnx_int8"]:
    e = OnnxV3LiteEngine(onnx_dir=f"{vd_root}/{sub}", codec_dir=cd, threads=4)
    if sub == "onnx_update":
        for t in TOKENIZER_CASES:
            ph = phonemize_text_with_emotions(t)
            result["tokenizer"].append({"phonemes": ph, "ids": e.tokenizer.encode(ph, add_special_tokens=False).ids})
    anchor = e._speaker_anchor(speaker_emb)
    rows = e._build_rows(phonemes, ref_codes, e._resolve_style_id())
    emb = e._embed_rows(rows, anchor)
    pre = e.sess_pre.run(None, {"inputs_embeds": emb})
    L = e.L
    past_k = [pre[1 + i] for i in range(L)]
    past_v = [pre[1 + L + i] for i in range(L)]
    h = pre[0][:, -1]
    Tprompt = emb.shape[1]
    hist = RepetitionHistory(e.n_vq, DEFAULT_REP_WINDOW)
    frames, eos_at = [], None
    cap = min(300, result["max_expected_frames"])
    for t in range(cap):
        codes, eos = e._acoustic_frame(h, 0.0, 25, 0.95, 1.2, hist)
        frames.append([int(c) for c in codes])
        if eos:
            eos_at = t
            break
        slot = np.full((1, 1, e.n_vq + 1), e.audio_pad, dtype=np.int64)
        slot[:, :, 0] = e.sgs
        slot[0, 0, 1:] = codes
        se = e._embed_rows(slot[0], anchor)
        feed = {"inputs_embeds": se, "position_ids": np.array([[Tprompt + t]], np.int64)}
        for i in range(L):
            feed[f"past_k_{i}"] = past_k[i]
            feed[f"past_v_{i}"] = past_v[i]
        out = e.sess_dec.run(None, feed)
        h = out[0][:, 0]
        past_k = [out[1 + i] for i in range(L)]
        past_v = [out[1 + L + i] for i in range(L)]
    wav = e._decode_codes(np.asarray(frames, np.int64))
    result["variants"][sub] = {
        "rows": [int(rows.shape[0]), int(rows.shape[1])],
        "anchor_head": [float(x) for x in anchor[:8]],
        "embed_row0_head": [float(x) for x in emb[0, 0, :8]],
        "embed_last_head": [float(x) for x in emb[0, -1, :8]],
        "prefill_h_head": [float(x) for x in pre[0][0, -1, :8]],
        "frames": frames,
        "eos_at": eos_at,
        "wav_len": int(wav.shape[0]),
        "wav_rms": float(np.sqrt(np.mean(wav.astype(np.float64) ** 2))) if wav.size else 0.0,
        "wav_head": [float(x) for x in wav[:8]],
    }
    # Every 480th sample (10 ms): checks the Rust codec on these same frames, independent of generation.
    result["variants"][sub]["wav_every_480"] = [float(x) for x in wav[::480]]

json.dump(result, open(out_path, "w", encoding="utf-8"), ensure_ascii=False)
print(json.dumps({k: (v if k != "variants" else {s: {a: b for a, b in d.items() if a != "frames"} | {"n_frames": len(d["frames"])} for s, d in v.items()}) for k, v in result.items() if k != "tokenizer"}, ensure_ascii=False))
