# ppm/177: how far two correct runs of the Python reference drift apart, the yardstick for the parity test's limits.
# Run by hand in a reference venv, never from cargo, from cwd /tmp:
#   HF_HUB_OFFLINE=1 <venv>/bin/python -I tests/fixtures/tts/vieneu_forced_baseline.py <golden json of another runtime> \
#     <VieNeu snapshot> <MOSS snapshot> <voices_v3_turbo.json> <arrays dir>
# 2026-12-16, onnxruntime 1.28.0 fed vieneu_golden.json (1.32): fp32 9/6144 choices differ (margin <= 0.065), hidden
# <= 5.4e-7; int8 720/6352 (margin <= 0.371), hidden <= 1.0e-2; the end of speech never differs.
# Counts the code choices where this runtime's penalised argmax differs from the fed frame, with the margin.
# args: frames.json vieneu_snap moss_snap voices.json arrays_dir
# Also: the hidden state before every frame against the frames' own reference, and the size of the top logits.
import sys, json, math
import numpy as np
fj, vd_root, cd, voices_path, arrays_dir = sys.argv[1:6]
from vieneu._v3_turbo_engine.onnx_runtime_lite import OnnxV3LiteEngine
from vieneu._v3_turbo_engine.rep_history import RepetitionHistory, DEFAULT_REP_WINDOW
from vieneu_utils.core_utils import strip_encoder_pad_frame
import onnxruntime
ref = json.load(open(fj, encoding="utf-8"))
voices = json.load(open(voices_path, encoding="utf-8"))
preset = voices["presets"][voices["default_voice"]]
speaker_emb = np.asarray(preset["speaker_emb"], np.float32)
ref_codes = strip_encoder_pad_frame(np.asarray(preset["codes"], np.int64))
print("this ORT", onnxruntime.__version__, "frames from ORT", ref["generator"]["onnxruntime"])
for sub in ["onnx_update", "onnx_int8"]:
    e = OnnxV3LiteEngine(onnx_dir=f"{vd_root}/{sub}", codec_dir=cd, threads=4)
    anchor = e._speaker_anchor(speaker_emb)
    tot_miss = tot = 0
    for i, sent in enumerate(ref["sentences"]):
        frames = ref["variants"][sub]["sentences"][i]["frames"]
        rows = e._build_rows(sent["phonemes"], ref_codes, e._resolve_style_id())
        emb = e._embed_rows(rows, anchor)
        pre = e.sess_pre.run(None, {"inputs_embeds": emb})
        L = e.L
        pk = [pre[1 + j] for j in range(L)]; pv = [pre[1 + L + j] for j in range(L)]
        h = pre[0][:, -1]; T = emb.shape[1]
        hist = RepetitionHistory(e.n_vq, DEFAULT_REP_WINDOW)
        misses, eos_wrong = [], []
        ref_h = np.load(f"{arrays_dir}/" + ref["variants"][sub]["sentences"][i]["hidden"]["file"])
        herr = 0.0; tops = []
        for t, want in enumerate(frames):
            herr = max(herr, float(np.abs(h[0].astype(np.float32) - ref_h[t]).max()))
            orig = OnnxV3LiteEngine._sample
            state = {"ch": 0}
            def forced(self, logits, temperature, top_k, top_p, rep_pen, prev):
                ch = state["ch"]; state["ch"] += 1
                lg = logits.astype(np.float32).copy()
                if prev:
                    idx = np.fromiter(prev, dtype=np.int64, count=len(prev))
                    sel = lg[idx]; lg[idx] = np.where(sel < 0, sel * rep_pen, sel / rep_pen)
                ours = int(lg.argmax()); tops.append(float(lg[ours]))
                if ours != want[ch]:
                    misses.append((t, ch, ours, want[ch], float(lg[ours] - lg[want[ch]])))
                return want[ch]
            OnnxV3LiteEngine._sample = forced
            try:
                codes, eos = e._acoustic_frame(h, 0.0, 25, 0.95, 1.2, hist)
            finally:
                OnnxV3LiteEngine._sample = orig
            if eos != (t + 1 == len(frames)):
                eos_wrong.append(t)
            if t + 1 == len(frames):
                break
            slot = np.full((1, 1, e.n_vq + 1), e.audio_pad, dtype=np.int64)
            slot[:, :, 0] = e.sgs; slot[0, 0, 1:] = want
            feed = {"inputs_embeds": e._embed_rows(slot[0], anchor), "position_ids": np.array([[T + t]], np.int64)}
            for j in range(L):
                feed[f"past_k_{j}"] = pk[j]; feed[f"past_v_{j}"] = pv[j]
            out = e.sess_dec.run(None, feed)
            h = out[0][:, 0]; pk = [out[1 + j] for j in range(L)]; pv = [out[1 + L + j] for j in range(L)]
        n = len(frames) * e.n_vq
        tot_miss += len(misses); tot += n
        worst = max([m[4] for m in misses], default=0.0)
        print(f"{sub} s{i}: hidden {herr:.2e}, top logit median {np.median(tops):.1f}; {len(misses)}/{n} differ, largest margin {worst:.2e}, EOS wrong at {eos_wrong} {misses[:6]}", flush=True)
    print(f"{sub}: {tot_miss}/{tot} differ", flush=True)
