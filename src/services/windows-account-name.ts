/**
 * The signed-in Windows account as Windows names it (`MACHINE\user` or `DOMAIN\user`), read from
 * this process's token with `GetUserNameExW(NameSamCompatible)`.
 *
 * The environment cannot be trusted for this. Over SSH on a machine in a workgroup, `USERDOMAIN`
 * holds the workgroup name ("WORKGROUP") rather than the computer name, so a task principal built
 * from it names an account that does not exist. The token belongs to the real account however the
 * session was opened, so this answer is the same at the console and over SSH.
 *
 * `undefined` off Windows and whenever the call fails; nothing here throws.
 */

/** `EXTENDED_NAME_FORMAT.NameSamCompatible`: `DOMAIN\user`, the domain being the computer for a local account. */
const NAME_SAM_COMPATIBLE = 2;
/** Characters; a SAM-compatible name is at most 15 (NetBIOS) + 1 + 256. */
const BUFFER_CHARS = 512;

export async function readWindowsAccountName(): Promise<string | undefined> {
  if (process.platform !== "win32") return undefined;
  try {
    const { dlopen, FFIType, ptr } = await import("bun:ffi");
    const lib = dlopen("secur32.dll", {
      GetUserNameExW: { args: [FFIType.i32, FFIType.ptr, FFIType.ptr], returns: FFIType.u8 },
    });
    try {
      const buf = new Uint16Array(BUFFER_CHARS);
      const size = new Uint32Array([BUFFER_CHARS]);
      if (!lib.symbols.GetUserNameExW(NAME_SAM_COMPATIBLE, ptr(buf), ptr(size))) return undefined;
      // On success `size` is the length without the terminating null.
      const name = new TextDecoder("utf-16le").decode(buf.subarray(0, size[0]));
      return name.includes("\\") ? name : undefined;
    } finally {
      lib.close();
    }
  } catch {
    return undefined;
  }
}
