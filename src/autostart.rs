//! Starts BarLens when the user signs in, from a copy that stays when the folder of this program
//! is cleaned or moved.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io, thread};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_NAME: PCWSTR = w!("BarLens");
/// The watchdog of an instance that just ended still uses the copy for a moment.
const COPY_ATTEMPTS: u32 = 10;
const COPY_INTERVAL: Duration = Duration::from_millis(500);

pub fn is_enabled() -> bool {
    // SAFETY: The names are static and nothing is written.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    };
    status == ERROR_SUCCESS
}

/// Copies this program on another thread before Windows gets to know the copy. Calls `on_failure`
/// there when that did not work.
pub fn enable(on_failure: impl FnOnce() + Send + 'static) {
    thread::spawn(move || {
        let outcome = install().and_then(|path| Ok(register(&path)?));
        if let Err(error) = outcome {
            eprintln!("cannot enable the automatic start: {error}");
            on_failure();
        }
    });
}

/// The copy stays, because it may be the one that runs right now.
pub fn disable() -> Result<()> {
    // SAFETY: The names are static.
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    status.ok()
}

/// Replaces the copy on another thread when this program is a different version.
pub fn update() {
    if !is_enabled() {
        return;
    }
    thread::spawn(|| {
        if let Err(error) = install() {
            eprintln!("cannot update the copy for the automatic start: {error}");
        }
    });
}

fn install() -> io::Result<PathBuf> {
    let folder = std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?;
    let target = PathBuf::from(folder).join(r"Programs\BarLens\barlens.exe");
    copy_program(&std::env::current_exe()?, &target)?;
    Ok(target)
}

fn copy_program(source: &Path, target: &Path) -> io::Result<()> {
    let program = fs::read(source)?;
    if fs::read(target).is_ok_and(|copy| copy == program) {
        return Ok(());
    }
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    // Written completely before it replaces the copy, so that there is always one that starts.
    let new = target.with_extension("new");
    fs::write(&new, program)?;
    let mut attempt = 1;
    loop {
        match fs::rename(&new, target) {
            Err(_) if attempt < COPY_ATTEMPTS => thread::sleep(COPY_INTERVAL),
            outcome => return outcome,
        }
        attempt += 1;
    }
}

/// Without quotes Windows could start another program when the path contains a space.
fn command_line(program: &Path) -> HSTRING {
    let mut quoted = std::ffi::OsString::from("\"");
    quoted.push(program);
    quoted.push("\"");
    HSTRING::from(quoted.as_os_str())
}

fn register(program: &Path) -> Result<()> {
    let command = command_line(program);
    // The text ends with a zero, which belongs to the value.
    let size = (command.len() + 1) * size_of::<u16>();
    // SAFETY: The pointer and the size describe `command` with its zero, which outlives the call.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_NAME,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            size as u32,
        )
    }
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths_with_spaces() {
        let command = command_line(Path::new(r"C:\Users\A B\barlens.exe"));
        assert_eq!(command, r#""C:\Users\A B\barlens.exe""#);
    }

    #[test]
    fn copies_a_new_version_over_the_old_one() {
        let folder = std::env::temp_dir().join(format!("barlens-test-{}", std::process::id()));
        let source = folder.join("source.exe");
        let target = folder.join(r"with space\barlens.exe");
        fs::create_dir_all(&folder).unwrap();
        for version in ["old", "new"] {
            fs::write(&source, version).unwrap();
            copy_program(&source, &target).unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), version);
        }
        // Nothing to do when it copies itself.
        copy_program(&target, &target).unwrap();
        assert!(!target.with_extension("new").exists());
        fs::remove_dir_all(&folder).unwrap();
    }
}
