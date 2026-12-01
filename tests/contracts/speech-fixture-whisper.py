#!/usr/bin/python3
"""Fixture whisper-cli for paired p10-speech contract tests."""
import os
import pathlib
import sys
import time

argv = sys.argv[1:]
if "--help" in argv:
    pause = pathlib.Path("/scratch/whisper-slow-help")
    if pause.exists():
        with pathlib.Path("/scratch/whisper-help-entered").open("a") as f:
            f.write("entered\n")
        for _ in range(250):
            if not pause.exists():
                break
            time.sleep(0.02)
    print("usage: whisper-cli [options]\n  --carry-initial-prompt  always prepend initial prompt", flush=True)
    sys.exit(0)

exe_dir = pathlib.Path(__file__).resolve().parent
has_cuda = (exe_dir / "libggml-cuda.so").exists() or (exe_dir / "ggml-cuda.dll").exists()

no_prints = "-np" in argv
no_gpu = "-ng" in argv

def arg_val(flag, default=""):
    if flag in argv:
        i = argv.index(flag)
        if i + 1 < len(argv):
            return argv[i + 1]
    return default

lang = arg_val("-l", "vi")
wav_path = arg_val("-f", "")
prompt = arg_val("--prompt", "")
carry = "--carry-initial-prompt" in argv

# Probe run: whisper-gpu-state calls whisper-cli WITHOUT -np to read backend from stderr.
if not no_prints:
    if has_cuda and not no_gpu:
        sys.stderr.write("whisper_backend_init_gpu: using CUDA0 backend\nDevice 0: Fake RTX 4090, compute capability 8.9\n")
    else:
        sys.stderr.write("whisper_backend_init_gpu: no GPU found\n")
    sys.stderr.flush()
    sys.exit(0)

payload = b""
if wav_path and os.path.isfile(wav_path):
    raw = pathlib.Path(wav_path).read_bytes()
    payload = raw[44:] if len(raw) > 44 else raw

marker = payload.decode("utf-8", errors="ignore")

if "GPU_FAIL_ONCE" in marker:
    if not no_gpu:
        sys.stderr.write("ggml_cuda_op: CUDA out of memory\n")
        sys.stderr.flush()
        sys.exit(1)
    print("recovered on cpu", flush=True)
    sys.exit(0)

if "HARD_FAIL" in marker:
    sys.stderr.write("corrupt wav input\n")
    sys.stderr.flush()
    sys.exit(1)

if "HALLUCINATE" in marker:
    print("[BLANK_AUDIO]")
    print(".")
    print("Hãy subscribe cho kênh Ghiền Mì Gõ Để không bỏ lỡ những video hấp dẫn")
    print("(nhạc)")
    print("hello real speech")
    sys.exit(0)

if "PROMPT_ECHO" in marker:
    print(prompt, flush=True)
    sys.exit(0)

if "HAIKU_TIDY" in marker:
    print("fix hồ nô router", flush=True)
    sys.exit(0)

if "HAIKU_LEARN_TERM" in marker:
    print("deploy BPMX now", flush=True)
    sys.exit(0)

if "HAIKU_SECRET" in marker:
    print("token sk-123456789012345678901234 BPMY", flush=True)
    sys.exit(0)

if "HAIKU_REWRITE" in marker:
    print("short raw line", flush=True)
    sys.exit(0)

if "HINTS_CHECK" in marker:
    print(f"heard lang={lang} carry={'yes' if carry else 'no'} prompt={prompt}", flush=True)
    sys.exit(0)

print(f"transcribed lang={lang} nogpu={'yes' if no_gpu else 'no'}", flush=True)
sys.exit(0)
