mod control_bar;
mod dwm_probe;
mod follow;
mod host;
mod layout;
mod media;
mod overlay;
mod placement;
mod platform;
mod player;
mod preview;
mod render;
// The chart is going to use it. The attribute then has to go, or the build fails.
#[cfg_attr(not(test), expect(dead_code))]
mod sessions;
mod taskbar;
mod tray;
mod video;
mod watchdog;
mod youtube;

use std::process::ExitCode;

use crate::video::{VideoChoice, VideoRequest};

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
    } else if let Some(url) = value_of("--video") {
        host::run(Some(VideoRequest {
            choice: VideoChoice::Link(url.into()),
            browser: value_of("--browser").map(Into::into),
            is_muted: has_flag("--mute"),
        }))
    } else {
        host::run(None)
    };
    if let Err(error) = outcome {
        eprintln!("BarLens stopped: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
