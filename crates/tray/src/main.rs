//! `loupe-tray`: Windows system tray front door for Loupe.
//!
//! Built with the Windows GUI subsystem so starting it never opens or keeps a
//! console window.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use loupe_core::product::Environment;
use loupe_tray::{TRAY_BIN_USAGE, TrayCommand, parse_args};
use std::io::{self, Write};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = Environment::current();
    match parse_args(&args, &env) {
        Ok(TrayCommand::Version) => {
            let _ = writeln!(io::stdout().lock(), "loupe {}", env!("CARGO_PKG_VERSION"));
        }
        Ok(TrayCommand::Help) => {
            let _ = io::stdout().lock().write_all(TRAY_BIN_USAGE.as_bytes());
        }
        Ok(TrayCommand::Run(config)) => {
            #[cfg(windows)]
            {
                if let Err(err) = loupe_tray::windows::run(config) {
                    let _ = writeln!(io::stderr().lock(), "loupe-tray: {err}");
                    std::process::exit(1);
                }
            }
            #[cfg(not(windows))]
            {
                let _ = config;
                let _ = writeln!(
                    io::stderr().lock(),
                    "loupe-tray: the system tray watcher is only available on Windows"
                );
                std::process::exit(1);
            }
        }
        Err(message) => {
            let _ = write!(io::stderr().lock(), "{message}\n\n{TRAY_BIN_USAGE}");
            std::process::exit(2);
        }
    }
}
