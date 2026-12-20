//! `loupe-menubar`: macOS menu bar front door for Loupe (`Loupe.app`).
use loupe_core::product::Environment;
use loupe_menubar::{MENUBAR_BIN_USAGE, MenubarCommand, parse_args};
use std::io::{self, Write};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = Environment::current();
    match parse_args(&args, &env) {
        Ok(MenubarCommand::Version) => {
            let _ = writeln!(io::stdout().lock(), "loupe {}", env!("CARGO_PKG_VERSION"));
        }
        Ok(MenubarCommand::Help) => {
            let _ = io::stdout().lock().write_all(MENUBAR_BIN_USAGE.as_bytes());
        }
        Ok(MenubarCommand::Run(config)) => {
            #[cfg(target_os = "macos")]
            {
                if let Err(err) = loupe_menubar::macos::run(config) {
                    let _ = writeln!(io::stderr().lock(), "loupe-menubar: {err}");
                    std::process::exit(1);
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = config;
                let _ = writeln!(
                    io::stderr().lock(),
                    "loupe-menubar: the menu bar watcher is only available on macOS"
                );
                std::process::exit(1);
            }
        }
        Err(message) => {
            let _ = write!(io::stderr().lock(), "{message}\n\n{MENUBAR_BIN_USAGE}");
            std::process::exit(2);
        }
    }
}
