mod dwm_probe;
mod host;
mod layout;
mod platform;
mod render;
mod taskbar;

use std::process::ExitCode;

fn main() -> ExitCode {
    if !platform::is_per_monitor_v2() {
        eprintln!("BarLens must run as Per-Monitor V2 DPI aware; check app.manifest.");
        return ExitCode::FAILURE;
    }
    println!("BarLens {}", env!("CARGO_PKG_VERSION"));
    if std::env::args().any(|argument| argument == "--version") {
        return ExitCode::SUCCESS;
    }
    let outcome = if std::env::args().any(|argument| argument == "--probe-dwm") {
        dwm_probe::run()
    } else {
        host::run()
    };
    if let Err(error) = outcome {
        eprintln!("BarLens stopped: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
