#!/usr/bin/python3
"""Fixture ffmpeg for paired p10-speech contract tests."""
import pathlib
import struct
import sys

argv = sys.argv[1:]
in_path = None
if "-i" in argv:
    idx = argv.index("-i")
    if idx + 1 < len(argv):
        in_path = argv[idx + 1]
out_path = argv[-1] if argv else None

if not in_path or not out_path:
    sys.stderr.write("missing input or output\n")
    sys.exit(1)

data = pathlib.Path(in_path).read_bytes()
if b"BAD_AUDIO" in data:
    sys.stderr.write("Invalid data found when processing input\n")
    sys.exit(1)

# Emit a valid 1-second 16kHz mono PCM WAV carrying the input tag inside the data chunk.
rate = 16000
body = data + b"\x00" * max(0, rate * 2 - len(data))
if len(body) % 2 == 1:
    body += b"\x00"
header = (
    b"RIFF"
    + struct.pack("<I", 36 + len(body))
    + b"WAVE"
    + b"fmt "
    + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16)
    + b"data"
    + struct.pack("<I", len(body))
)
pathlib.Path(out_path).write_bytes(header + body)
sys.exit(0)
