# Console Host on the Windows test VM

Stand-ins for the Console Host service on its real, protected pipe names
(`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-{control,relay}`), driving a cross-built
`ppm-server.exe` with a scratch `PPM_RS_HOME`. Creating those names needs an administrator, which the VM's SSH shell is.

- Control pipe (ppm/89 G2): `standin.ps1`, `drive.ps1` (status, off, the CLI, copied files, `PUT /files`, restart then
  `shutdown /a`), run through `run.ps1`.
- Relay pipe (ppm/89 G3): `relay-standin.ps1` (echo, or close after one record), `relay-holder.ps1` (holds the only
  instance so the next connect finds the pipe busy), `relay-client.ts` (a viewer), `drive-relay.ps1`, run through
  `run-relay.ps1`.

Copy everything with the exe and `read-token.ts` to `C:\Users\ppm\p89g2\` and run
`powershell -NoProfile -ExecutionPolicy Bypass -File C:\Users\ppm\p89g2\run.ps1` (or `run-relay.ps1`) over SSH. The
`run*.ps1` wrappers put bun on `PATH`: the SSH session has none, and a `$env:` written in the ssh command line is expanded
by the VM's PowerShell login shell before the inner one sees it. `drive.ps1` keeps its UTF-8 BOM (Windows PowerShell 5.1
reads a file without one in the ANSI code page, and it holds Vietnamese names).

The exe: `LOCKED_CARGO_TARGET=x86_64-pc-windows-gnu LOCKED_CARGO_ORDINARY=1 scripts/locked-cargo-12g.sh build <dir>` with
`CARGO_PROFILE_DEV_DEBUG=0` (more debug info runs out of the 12 GB scope). With no debug info the binary names no build
directory, so `locked-cargo-12g.sh` refuses it after a successful build ("does not record <checkout> as its build
directory"): take `x86_64-pc-windows-gnu/debug/ppm-server.exe` from the target directory once the log shows
`Compiling ppm-server (<this checkout>)`, and strip it (`x86_64-w64-mingw32-strip`) before copying.
