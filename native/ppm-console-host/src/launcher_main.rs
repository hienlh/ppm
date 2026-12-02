//! `ppm-console-host-launcher.exe`: what the Service Control Manager runs for PPMConsoleHost once
//! the install uses versioned cores (`core\<version>\`). It only starts the current core and goes
//! back to the previous one when a new core does not come up (security design D15).

#[cfg(windows)]
fn main() {
    let code = match std::env::args().nth(1).as_deref() {
        Some("service") => match ppm_console_host::windows::launcher::dispatch() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}\n`service` is only run by the Service Control Manager.");
                1
            }
        },
        _ => {
            eprintln!("usage: ppm-console-host-launcher service (run by the Service Control Manager only)");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the console host is Windows-only");
    std::process::exit(2);
}
