# ppm/177: the Python reference's answers for ppm-rs's VieNeu language model and codec to match (plan 261216 §3.3–3.4).
# Run by hand in a reference venv (vieneu 3.8.7, sea-g2p 0.11.0, tokenizers 0.22.2), never from cargo, from cwd /tmp:
#   HF_HUB_OFFLINE=1 <venv>/bin/python -I tests/fixtures/tts/gen_vieneu_golden.py <out.json> <arrays dir> \
#     <VieNeu-TTS-v3-Turbo snapshot> <MOSS-Audio-Tokenizer-Nano-ONNX snapshot> <voices_v3_turbo.json> <six sentences, one per line>
# Run it once per ONNX Runtime: the venv with onnxruntime 1.32 writes vieneu_golden.json, a copy pinned to 1.28.0 (the
# nearest PyPI release to the 1.28.2 sherpa-onnx ships) writes vieneu_golden_ort128.json.
#
# The JSON holds the small answers (phonemes, ids, greedy frames) and, for each whole array (prompt embeddings, the
# backbone's hidden state before every frame, the codec's PCM for the reference's own frames), its file name, shape and
# SHA-256. The arrays themselves (.npy, ~30 MB) go to <arrays dir>, which is not committed: the test is told where it
# is with PPM_RS_TTS_GOLDEN_ARRAYS and checks every hash before comparing.
#
# Greedy (temperature 0) so the frames are deterministic; repetition penalty 1.2 / window 64 as production. Each
# sentence goes through the text pipeline production uses (one chunk each), so the phonemes are the chunk's.
import sys, json, hashlib, os
import numpy as np
out_path, arrays_dir, vd_root, cd, voices_path, sentences_path = sys.argv[1:7]
THREADS = 4
from vieneu._v3_turbo_engine.onnx_runtime_lite import OnnxV3LiteEngine
from vieneu._v3_turbo_engine.rep_history import RepetitionHistory, DEFAULT_REP_WINDOW
from vieneu_utils.phonemize_text import phonemize_text_with_emotions, normalize_to_chunks_v3_with_gaps
from vieneu_utils.core_utils import strip_encoder_pad_frame, max_expected_frames
from importlib.metadata import version
import onnxruntime

SENTENCES = [l.strip() for l in open(sentences_path, encoding="utf-8") if l.strip()]
assert len(SENTENCES) == 6
TOKENIZER_CASES = ["Xin chào anh, em đã deploy xong bản mới.", "Lỗi nằm ở hàm parseConfig, em sửa xong rồi chạy lại cargo test.", "Một hai ba, 09:30, OK!"]
label = "ort" + onnxruntime.__version__.replace(".", "")
os.makedirs(arrays_dir, exist_ok=True)

voices = json.load(open(voices_path, encoding="utf-8"))
name = voices["default_voice"]
preset = voices["presets"][name]
speaker_emb = np.asarray(preset["speaker_emb"], np.float32)
ref_codes = strip_encoder_pad_frame(np.asarray(preset["codes"], np.int64))


def save(key, arr):
    arr = np.ascontiguousarray(arr)
    fname = f"{label}-{key}.npy"
    path = os.path.join(arrays_dir, fname)
    np.save(path, arr)
    return {"file": fname, "shape": list(arr.shape), "dtype": str(arr.dtype), "sha256": hashlib.sha256(open(path, "rb").read()).hexdigest()}


chunks = []
for s in SENTENCES:
    cs, gaps = normalize_to_chunks_v3_with_gaps(s)
    assert len(cs) == 1, (s, cs)
    chunks.append(cs[0])

result = {"generator": {"vieneu": version("vieneu"), "sea-g2p": version("sea-g2p"), "tokenizers": version("tokenizers"),
                        "onnxruntime": onnxruntime.__version__, "numpy": np.__version__, "threads": THREADS,
                        "vieneu_revision": vd_root.rstrip("/").rsplit("/", 1)[-1], "moss_revision": cd.rstrip("/").rsplit("/", 1)[-1]},
          "voice": name, "ref_frames": int(ref_codes.shape[0]), "tokenizer": [], "sentences": [], "variants": {}}
for s, c in zip(SENTENCES, chunks):
    ph = phonemize_text_with_emotions(c)
    result["sentences"].append({"text": s, "chunk": c, "phonemes": ph, "max_frames": int(max_expected_frames(ph))})

for sub in ["onnx_update", "onnx_int8"]:
    e = OnnxV3LiteEngine(onnx_dir=f"{vd_root}/{sub}", codec_dir=cd, threads=THREADS)
    if sub == "onnx_update":
        for t in TOKENIZER_CASES:
            ph = phonemize_text_with_emotions(t)
            result["tokenizer"].append({"phonemes": ph, "ids": e.tokenizer.encode(ph, add_special_tokens=False).ids})
    anchor = e._speaker_anchor(speaker_emb)
    out_sentences = []
    for i, sent in enumerate(result["sentences"]):
        ph = sent["phonemes"]
        ids = e.tokenizer.encode(ph, add_special_tokens=False).ids
        if sub == "onnx_update":
            sent["ids"] = ids
        assert sent["ids"] == ids
        rows = e._build_rows(ph, ref_codes, e._resolve_style_id())
        emb = e._embed_rows(rows, anchor)
        pre = e.sess_pre.run(None, {"inputs_embeds": emb})
        L = e.L
        past_k = [pre[1 + j] for j in range(L)]
        past_v = [pre[1 + L + j] for j in range(L)]
        h = pre[0][:, -1]
        Tprompt = emb.shape[1]
        hist = RepetitionHistory(e.n_vq, DEFAULT_REP_WINDOW)
        frames, hiddens = [], []
        cap = min(300, sent["max_frames"])
        for t in range(cap):
            hiddens.append(h[0].astype(np.float32))
            codes, eos = e._acoustic_frame(h, 0.0, 25, 0.95, 1.2, hist)
            frames.append([int(c) for c in codes])
            if eos:
                break
            slot = np.full((1, 1, e.n_vq + 1), e.audio_pad, dtype=np.int64)
            slot[:, :, 0] = e.sgs
            slot[0, 0, 1:] = codes
            se = e._embed_rows(slot[0], anchor)
            feed = {"inputs_embeds": se, "position_ids": np.array([[Tprompt + t]], np.int64)}
            for j in range(L):
                feed[f"past_k_{j}"] = past_k[j]
                feed[f"past_v_{j}"] = past_v[j]
            out = e.sess_dec.run(None, feed)
            h = out[0][:, 0]
            past_k = [out[1 + j] for j in range(L)]
            past_v = [out[1 + L + j] for j in range(L)]
        wav = e._decode_codes(np.asarray(frames, np.int64)).astype(np.float32)
        key = f"{sub}-s{i}"
        out_sentences.append({
            "rows": [int(rows.shape[0]), int(rows.shape[1])],
            "embeds": save(f"{key}-embeds", emb[0].astype(np.float32)),
            "hidden": save(f"{key}-hidden", np.stack(hiddens)),
            "frames": frames,
            "pcm": save(f"{key}-pcm", wav),
        })
        print(f"{label} {sub} s{i}: {len(frames)} frames (cap {cap}), {wav.shape[0]} samples", file=sys.stderr)
    result["variants"][sub] = {"anchor": [float(x) for x in anchor], "sentences": out_sentences}

json.dump(result, open(out_path, "w", encoding="utf-8"), ensure_ascii=False)
