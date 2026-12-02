//! Ctrl+Alt+Del through `SendSAS`, called by the service itself (Windows only honours it from a
//! service, and only when the `SoftwareSASGeneration` policy allows services). The spike never
//! sets that policy at run time: `set-sas-policy.ps1` does, on its own approval card, and
//! `uninstall.ps1` puts the old value back. Without the policy the call is a silent no-op.
//!
//! `sas.dll` is loaded from System32 only, never from the search path.

use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type SendSasFn = unsafe extern "system" fn(as_user: i32);

pub fn send_ctrl_alt_del() -> Result<(), String> {
    unsafe {
        let module = LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|e| format!("load sas.dll: {e}"))?;
        let proc_addr = GetProcAddress(module, s!("SendSAS")).ok_or("SendSAS not found in sas.dll")?;
        let send: SendSasFn = std::mem::transmute(proc_addr);
        // FALSE: the caller is a service, not an application acting for the user.
        send(0);
    }
    Ok(())
}
