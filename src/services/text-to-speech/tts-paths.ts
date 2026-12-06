/**
 * Where voice replies keep their engine and models: `<ppm dir>/tts/`. `lib/` holds the sherpa-onnx
 * C API library and ONNX Runtime, `models/<id>/` one folder per installed model, `tmp/` the WAVs
 * and archives that exist only for the length of one job.
 */
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { sherpaLibraryName } from "./sherpa-onnx-ffi.ts";
import { SUPERTONIC_MODEL_FILES } from "./tts-synth-protocol.ts";

export const ttsDir = () => resolve(getPpmDir(), "tts");
export const ttsLibDir = () => resolve(ttsDir(), "lib");
export const ttsModelsDir = () => resolve(ttsDir(), "models");
export const ttsTmpDir = () => resolve(ttsDir(), "tmp");
export const ttsModelDir = (dir: string) => resolve(ttsModelsDir(), dir);
/** The license the user agreed to before the model was downloaded (OpenRAIL-M 4(a)). */
export const ttsLicenseFile = () => resolve(ttsDir(), "license-accepted.json");

export function libraryInstalled(libDir: string = ttsLibDir()): boolean {
  return existsSync(join(libDir, sherpaLibraryName()));
}

export function supertonicInstalled(modelDir: string): boolean {
  return Object.values(SUPERTONIC_MODEL_FILES).every((f) => existsSync(join(modelDir, f)));
}
