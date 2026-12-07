
if (-not ('PpmWts' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class PpmWts {
  [StructLayout(LayoutKind.Sequential)]
  public struct SessionInfo { public int SessionId; public IntPtr WinStationName; public int State; }
  [DllImport("wtsapi32.dll", SetLastError = true)]
  static extern bool WTSEnumerateSessionsW(IntPtr server, int reserved, int version, out IntPtr info, out int count);
  [DllImport("wtsapi32.dll", SetLastError = true)]
  static extern bool WTSQuerySessionInformationW(IntPtr server, int session, int infoClass, out IntPtr buffer, out int bytes);
  [DllImport("wtsapi32.dll")]
  static extern void WTSFreeMemory(IntPtr memory);
  [DllImport("kernel32.dll")]
  static extern int WTSGetActiveConsoleSessionId();
  /** The session at the PC's own screen when someone is signed in to it, else -1 (the sign-in
   *  screen, or no console session at all: the API answers 0xFFFFFFFF). */
  public static int ConsoleUserSession() {
    int id = WTSGetActiveConsoleSessionId();
    if (id < 0) return -1;
    return string.IsNullOrEmpty(Query(id, 5)) ? -1 : id;
  }
  static string Query(int session, int infoClass) {
    IntPtr buffer; int bytes;
    if (!WTSQuerySessionInformationW(IntPtr.Zero, session, infoClass, out buffer, out bytes)) return null;
    try { return Marshal.PtrToStringUni(buffer); } finally { WTSFreeMemory(buffer); }
  }
  public static List<object[]> Sessions() {
    var result = new List<object[]>();
    IntPtr info; int count;
    if (!WTSEnumerateSessionsW(IntPtr.Zero, 0, 1, out info, out count)) throw new System.ComponentModel.Win32Exception();
    try {
      int size = Marshal.SizeOf(typeof(SessionInfo));
      for (int i = 0; i < count; i++) {
        var s = (SessionInfo)Marshal.PtrToStructure(new IntPtr(info.ToInt64() + i * size), typeof(SessionInfo));
        result.Add(new object[] { s.SessionId, s.State, Query(s.SessionId, 7), Query(s.SessionId, 5) });
      }
    } finally { WTSFreeMemory(info); }
    return result;
  }
}
'@
}

function Get-UserSessions {
  $mine = @()
  foreach ($s in [PpmWts]::Sessions()) {
    $domain = [string]$s[2]; $user = [string]$s[3]
    if ([string]::IsNullOrEmpty($user)) { continue }
    try {
      $sid = (New-Object Security.Principal.NTAccount($domain, $user)).Translate([Security.Principal.SecurityIdentifier]).Value
    } catch { continue }
    if ($sid -eq $UserSid) { $mine += [pscustomobject]@{ Id = [int]$s[0]; State = [int]$s[1] } }
  }
  return ,$mine
}
