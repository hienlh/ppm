/**
 * What "install voice replies" downloads: the sherpa-onnx C API library for this platform (with
 * the ONNX Runtime it links against) and one speech model. Every file is pinned by release and by
 * SHA-256, because this code downloads native libraries onto the user's machine.
 *
 * The library archives are the `-lib` builds: only the shared libraries, none of the release's
 * executables (the CLI reads its text in the ANSI code page on Windows and is never used). Their
 * hashes are GitHub's own asset digests, re-checked by downloading the win-x64, linux-x64 and
 * macOS archives once (03/12/2026). Pure, so the whole matrix is testable without the network.
 */

/** sherpa-onnx release the libraries come from. `sherpa-onnx-struct-layout.ts` is written for it. */
export const SHERPA_VERSION = "2.0.3";
const LIB_BASE = `https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_VERSION}`;
const MODEL_BASE = "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models";

export interface TtsAsset {
  file: string;
  url: string;
  sha256: string;
  bytes: number;
  /** The folder the archive unpacks into. */
  root: string;
}

function libAsset(name: string, sha256: string, bytes: number): TtsAsset {
  const root = `sherpa-onnx-v${SHERPA_VERSION}-${name}`;
  return { file: `${root}.tar.bz2`, url: `${LIB_BASE}/${root}.tar.bz2`, sha256, bytes, root };
}

const LIB_ASSETS: Record<string, TtsAsset> = {
  "win32-x64": libAsset("win-x64-shared-MD-Release-lib", "4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288", 7_853_340),
  "win32-arm64": libAsset("win-arm64-shared-MD-Release-lib", "c26d96b6a6e2f35bafb169ededc61a97529ba1e6bec6e0ba0a148ec36d64cf89", 7_505_799),
  "darwin-arm64": libAsset("osx-universal2-shared-lib", "852bacb8f69598e9fd8fa8d3ea9a0423c018e6b58940a88a940b8ca4ab0f2505", 19_337_885),
  "darwin-x64": libAsset("osx-universal2-shared-lib", "852bacb8f69598e9fd8fa8d3ea9a0423c018e6b58940a88a940b8ca4ab0f2505", 19_337_885),
  "linux-x64": libAsset("linux-x64-shared-lib", "898e710a00ae0ed64e82d8696f65e40969e18c65e664b41fa80c52c4d865bd33", 10_072_252),
  "linux-arm64": libAsset("linux-aarch64-shared-cpu-lib", "e67c22b1d06a20cd5e1577d14be2d80d9be7cf555dc0732b9af3dbc37843a5dc", 12_796_603),
};

/** The library archive for a platform, or null where sherpa-onnx publishes none. */
export function ttsLibAsset(platform: NodeJS.Platform = process.platform, arch: string = process.arch): TtsAsset | null {
  return LIB_ASSETS[`${platform}-${arch}`] ?? null;
}

export interface TtsVoice {
  sid: number;
  /** As Supertone names its preset styles. */
  name: string;
  gender: "female" | "male";
}

export interface TtsModel {
  id: string;
  label: string;
  asset: TtsAsset;
  /** Where it lives under `<ppm dir>/tts/models/`. */
  dir: string;
  license: { id: string; name: string; url: string };
  voices: readonly TtsVoice[];
}

/**
 * Supertonic 3's ten preset styles. The order in `voice.bin` was told apart by pitch (median F0
 * 154-188 Hz for sid 0-4, 86-120 Hz for 5-9, measured 02/12/2026), which matches Supertone's own
 * F1-F5 / M1-M5 naming.
 */
const SUPERTONIC_VOICES: readonly TtsVoice[] = [
  ...[1, 2, 3, 4, 5].map((n, i) => ({ sid: i, name: `F${n}`, gender: "female" as const })),
  ...[1, 2, 3, 4, 5].map((n, i) => ({ sid: i + 5, name: `M${n}`, gender: "male" as const })),
];

export const SUPERTONIC_3: TtsModel = {
  id: "supertonic-3",
  label: "Supertonic 3",
  asset: {
    file: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2",
    url: `${MODEL_BASE}/sherpa-onnx-supertonic-3-tts-int8-2026-05-11.tar.bz2`,
    sha256: "82fa96f91c4ef8abaae3a14a3f4153facf88bed821d1f7331cec2700f432c427",
    bytes: 128_774_318,
    root: "sherpa-onnx-supertonic-3-tts-int8-2026-05-11",
  },
  dir: "supertonic-3",
  license: {
    id: "openrail-m-2022-08-18",
    name: "BigScience OpenRAIL-M",
    url: "https://huggingface.co/Supertone/supertonic-3/blob/main/LICENSE",
  },
  voices: SUPERTONIC_VOICES,
};

export const TTS_MODELS: readonly TtsModel[] = [SUPERTONIC_3];
export const DEFAULT_TTS_MODEL_ID = SUPERTONIC_3.id;

export function ttsModelById(id: string): TtsModel | null {
  return TTS_MODELS.find((m) => m.id === id) ?? null;
}

/**
 * The model's use restrictions (OpenRAIL-M Attachment A), shown before the download. Section 4(a)
 * asks that they bind whoever uses the model, so the install requires an explicit agreement.
 */
export const OPENRAIL_M_RESTRICTIONS: readonly string[] = [
  "Break any law or regulation",
  "Exploit or harm minors",
  "Create or spread false information meant to harm others",
  "Create or spread personal information that could harm someone",
  "Publish machine-generated content without saying it is machine-generated",
  "Defame, disparage or harass others",
  "Impersonate someone without their consent (deepfakes)",
  "Make fully automated decisions that affect people's legal rights",
  "Discriminate against people or groups",
  "Exploit the vulnerabilities of a group to change their behaviour harmfully",
  "Give medical advice or interpret medical results",
  "Generate information for law enforcement, the justice system, immigration or asylum",
];
