/**
 * Whether the PC is showing a screen the old Remote Desktop path cannot capture: the secure
 * desktop of a UAC prompt, the lock or sign-in screen, or the Ctrl+Alt+Del screen. Windows puts
 * all of these on the `Winlogon` desktop, which only SYSTEM may open.
 *
 * PPM runs at the user's integrity on the `Default` desktop, so while such a screen is up gdigrab
 * answers `Failed to capture image (error 5)` and a new ffmpeg cannot even open its output
 * (`Output file does not contain any stream`). Measured on HIEN-PC on 06/12: a UAC prompt killed
 * the capture and a reconnect during the prompt failed at once; the same viewer captured again a
 * few minutes later. This module is what tells that case apart from a broken capture, so the
 * session can wait for the screen to close instead of ending with ffmpeg's words.
 *
 * `OpenInputDesktop` is refused for the Winlogon desktop and succeeds for `Default`; the name is
 * read back to be sure. `bun:ffi` is loaded lazily and only on win32.
 */

export type InputDesktopState = "default" | "secure" | "unknown";

/** Pure decision from what the two calls returned. Refused means a desktop the user may not
 *  open, which on an interactive window station is the Winlogon desktop. */
export function classifyInputDesktop(opened: boolean, name: string | null): InputDesktopState {
  if (!opened) return "secure";
  if (name === null) return "unknown";
  return name.toLowerCase() === "default" ? "default" : "secure";
}

/** `DESKTOP_READOBJECTS`: the least access that still says whether the desktop can be opened. */
const DESKTOP_READOBJECTS = 0x0001;
/** `GetUserObjectInformationW` index for the object's name. */
const UOI_NAME = 2;

function openApis() {
  const ffi = require("bun:ffi") as typeof import("bun:ffi");
  const { FFIType: T } = ffi;
  const user32 = ffi.dlopen("user32.dll", {
    OpenInputDesktop: { args: [T.u32, T.bool, T.u32], returns: T.ptr },
    GetUserObjectInformationW: { args: [T.ptr, T.i32, T.ptr, T.u32, T.ptr], returns: T.i32 },
    CloseDesktop: { args: [T.ptr], returns: T.i32 },
  });
  return { ffi, user32: user32.symbols };
}

let apis: ReturnType<typeof openApis> | null | undefined;
function loadApis() {
  if (apis === undefined) {
    try { apis = process.platform === "win32" ? openApis() : null; } catch { apis = null; }
  }
  return apis;
}

/** The input desktop right now; `unknown` off Windows or when the calls are not available. */
export function readInputDesktop(): InputDesktopState {
  const api = loadApis();
  if (!api) return "unknown";
  const { ffi, user32 } = api;
  try {
    const handle = user32.OpenInputDesktop(0, false, DESKTOP_READOBJECTS);
    if (!handle) return classifyInputDesktop(false, null);
    try {
      const buf = new Uint16Array(128);
      const needed = new Uint32Array(1);
      const ok = user32.GetUserObjectInformationW(handle, UOI_NAME, ffi.ptr(buf), buf.byteLength, ffi.ptr(needed));
      if (!ok) return classifyInputDesktop(true, null);
      const end = buf.indexOf(0);
      const name = String.fromCharCode(...buf.subarray(0, end === -1 ? buf.length : end));
      return classifyInputDesktop(true, name);
    } finally {
      user32.CloseDesktop(handle);
    }
  } catch {
    return "unknown";
  }
}
