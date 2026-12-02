/**
 * The WebCodecs codec string (`avc1.PPCCLL`) for a console host stream, read from the SPS inside
 * a key frame. The service sends SPS/PPS with every key frame and no separate config message, so
 * the viewer has to find it in the access unit itself rather than guess a profile — a guess that
 * does not match the encoder makes `VideoDecoder.configure()` refuse.
 */
import { avc1CodecString } from "../../../services/remote-desktop/avc1-codec-string";

const NAL_TYPE_SPS = 7;

/** The NAL units of one Annex-B access unit, start codes removed. */
export function annexBNalUnits(au: Uint8Array): Uint8Array[] {
  const starts: { at: number; len: number }[] = [];
  for (let i = 0; i + 2 < au.length; i++) {
    if (au[i] === 0 && au[i + 1] === 0) {
      if (au[i + 2] === 1) { starts.push({ at: i, len: 3 }); i += 2; }
      else if (au[i + 2] === 0 && au[i + 3] === 1) { starts.push({ at: i, len: 4 }); i += 3; }
    }
  }
  return starts.map((s, k) => au.subarray(s.at + s.len, k + 1 < starts.length ? starts[k + 1]!.at : au.length));
}

export function codecFromAccessUnit(au: Uint8Array): string | null {
  const sps = annexBNalUnits(au).find((nal) => nal.length > 0 && (nal[0]! & 0x1f) === NAL_TYPE_SPS);
  return sps ? avc1CodecString(sps) : null;
}
