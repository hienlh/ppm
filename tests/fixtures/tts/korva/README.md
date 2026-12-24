# KorvaTTS conversion fixture (ppm/177)

- `in/`: a folder laid out as the KorvaTTS repository is (`onnx/`, `voice_styles/`), small enough to commit, with numbers
  chosen to catch a conversion that rounds differently from numpy. Written by `make_fixture.py in`.
- `out/`: what the Python converter the phase-1 measurements used (`korva_to_sherpa.py`, numpy 2) wrote from `in/`.
  Only the two converted files are kept; the script also copies the graphs and `tts.json` unchanged.

`speech::tts::korva`'s test converts `in/` and compares with `out/` byte for byte. The same comparison on the real
download runs when `PPM_RS_KORVA_SNAPSHOT` and `PPM_RS_KORVA_PYTHON_OUT` are set.

The Python converter, for reference:

```python
np.asarray(json.load(open(f"{src}/onnx/unicode_indexer.json")), dtype=np.int32).tofile(f"{dst}/unicode_indexer.bin")
names = sorted(f[:-5] for f in os.listdir(f"{src}/voice_styles") if f.endswith(".json"))
ttl, dp = [], []
for n in names:
    v = json.load(open(f"{src}/voice_styles/{n}.json"))
    ttl.append(np.asarray(v["style_ttl"]["data"], dtype=np.float32).reshape(v["style_ttl"]["dims"])[0])
    dp.append(np.asarray(v["style_dp"]["data"], dtype=np.float32).reshape(v["style_dp"]["dims"])[0])
ttl, dp = np.stack(ttl), np.stack(dp)
with open(f"{dst}/voice.bin", "wb") as f:
    np.asarray(list(ttl.shape) + list(dp.shape), dtype=np.int64).tofile(f); ttl.tofile(f); dp.tofile(f)
```
