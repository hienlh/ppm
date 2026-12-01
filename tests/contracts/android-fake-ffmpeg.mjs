#!/usr/bin/env bun
// Disposable fake ffmpeg for p10-android (and p10-remote-desktop) contract fixtures.
// Passes encoder probe for libx264 only (no GPU access) and emits valid H.264 Annex-B NALs.
const args = process.argv.slice(2);

// Encoder capability probe: `-f null -`
if (args.includes("null") && args[args.length - 1] === "-") {
  const cvIdx = args.indexOf("-c:v");
  const encoder = cvIdx >= 0 ? args[cvIdx + 1] : "";
  process.exit(encoder === "libx264" ? 0 : 1);
}

// H.264 rawvideo -> Annex-B pipe (`-f h264 pipe:1`)
// SPS: profile_idc=0x42, constraint=0xc0, level=0x1f => avc1.42c01f
const SPS = Buffer.from([0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x1f]);
const PPS = Buffer.from([0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x38, 0x80]);
// IDR slice with first_mb_in_slice=0 (bit7 of byte after NAL header = 1 -> 0x88)
const IDR = Buffer.from([0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x01, 0x02]);
// Non-IDR slice with first_mb_in_slice=0 (0x9a -> bit7=1) so AccessUnitAssembler flushes previous AU
const SLICE = Buffer.from([0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x03, 0x04]);

const KEY_AND_NEXT = Buffer.concat([SPS, PPS, IDR, SLICE, SLICE]);
const DELTA_AND_NEXT = Buffer.concat([SLICE, SLICE]);

function emitFrame() {
  try {
    process.stdout.write(KEY_AND_NEXT);
  } catch {
    process.exit(0);
  }
}

// Emit promptly once stdin delivers frame bytes (or for synthetic capture sources without stdin).
if (args.includes("pipe:0")) {
  const sIdx = args.indexOf("-s");
  const [w, h] = (sIdx >= 0 ? args[sIdx + 1] : "320x640").split("x").map(Number);
  const frameBytes = Math.max(1, (w || 320) * (h || 640) * 3);
  let buffered = 0;
  process.stdin.on("data", (chunk) => {
    buffered += chunk.length;
    while (buffered >= frameBytes) {
      buffered -= frameBytes;
      emitFrame();
    }
  });
  process.stdin.on("end", () => process.exit(0));
  process.stdin.on("error", () => process.exit(0));
} else {
  emitFrame();
  const timer = setInterval(emitFrame, 60);
  process.on("SIGTERM", () => { clearInterval(timer); process.exit(0); });
  process.on("SIGINT", () => { clearInterval(timer); process.exit(0); });
}
