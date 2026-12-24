mod dwm_probe;
mod host;
mod layout;
mod platform;
mod render;
mod taskbar;
mod video_probe;
mod watchdog;

use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    let has_flag = |name: &str| arguments.iter().any(|argument| argument == name);
    let value_of = |name: &str| {
        let position = arguments.iter().position(|argument| argument == name)?;
        arguments.get(position + 1).map(String::as_str)
    };
    if let Some(process_id) = value_of("--watch").and_then(|value| value.parse().ok()) {
        return match watchdog::run(process_id) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("BarLens watchdog stopped: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if !platform::is_per_monitor_v2() {
        eprintln!("BarLens must run as Per-Monitor V2 DPI aware; check app.manifest.");
        return ExitCode::FAILURE;
    }
    println!("BarLens {}", env!("CARGO_PKG_VERSION"));
    if has_flag("--version") {
        return ExitCode::SUCCESS;
    }
    let outcome = if has_flag("--probe-dwm") {
        dwm_probe::run()
    } else if has_flag("--probe-video") {
        video_probe::run(
            value_of("--probe-video").unwrap_or_default(),
            value_of("--browser").unwrap_or("brave"),
            has_flag("--mute"),
        )
    } else {
        host::run()
    };
    if let Err(error) = outcome {
        eprintln!("BarLens stopped: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
