# Writes tests/fixtures/tts/korva/in: a KorvaTTS-shaped folder small enough to commit, with numbers chosen to catch a
# conversion that rounds differently from numpy (ties, subnormals, -0, integers, exponents, digits past a double).
import os
import sys

root = sys.argv[1]
os.makedirs(f"{root}/onnx", exist_ok=True)
os.makedirs(f"{root}/voice_styles", exist_ok=True)

# The character table: -1 for unmapped, then ids, as the real one.
table = [-1, -1, 0, 1, -1, 2, 2147483647, -2147483648, 3, 65535, -1, 4]
open(f"{root}/onnx/unicode_indexer.json", "w").write("[" + ", ".join(str(n) for n in table) + "]")
open(f"{root}/onnx/tts.json", "w").write('{"tts_version": "fixture"}')
for m in ["duration_predictor", "text_encoder", "vector_estimator", "vocoder"]:
    open(f"{root}/onnx/{m}.onnx", "wb").write(b"not a graph")

AWKWARD = [
    "1.000000059604644775390625",  # halfway between 1 and the next float: ties to even, 1
    "1.0000001788139343",  # halfway between 1+2^-23 and 1+2^-22: ties to even, up
    "0.1", "-0.0", "3", "-7", "1e-45", "7e-46", "1e-46", "3.4028235e38", "-3.4028234663852886e38",
    "2.5e-38", "1E-300", "0.30000000000000004", "-1.17549435e-38", "123456789.123456789",
    "0.019300512969493866", "-0.030905945226550102", "6.103515625e-05", "1.401298464324817e-45",
]


def nested(values, dims):
    """`values` as nested arrays of shape `dims`, written as JSON text with the literals kept."""
    if len(dims) == 1:
        return "[" + ",".join(values) + "]"
    step = len(values) // dims[0]
    return "[" + ",".join(nested(values[i * step:(i + 1) * step], dims[1:]) for i in range(dims[0])) + "]"


def take(n, offset):
    return [AWKWARD[(offset + i) % len(AWKWARD)] for i in range(n)]


# Three voices, named so that the order of their names is not the order they were written in. One has a leading dim of
# 2: the converter keeps only the first slice, as `reshape(dims)[0]` does.
voices = {"zeta": (1, 0), "alpha": (2, 5), "mid": (1, 11)}
for name, (lead, offset) in voices.items():
    ttl_dims, dp_dims = [lead, 2, 3], [lead, 2, 2]
    ttl = take(lead * 6, offset)
    dp = take(lead * 4, offset + 7)
    open(f"{root}/voice_styles/{name}.json", "w").write(
        '{"style_ttl": {"data": %s, "dims": %s, "type": "float32"}, "style_dp": {"data": %s, "dims": %s, "type": "float32"}}'
        % (nested(ttl, ttl_dims), ttl_dims, nested(dp, dp_dims), dp_dims)
    )
print("ok")
