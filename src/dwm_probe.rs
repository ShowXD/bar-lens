//! `--probe-dwm`: checks which destination windows DWM thumbnails accept and how they behave.
//! It is a measuring tool, not the Overlay Host, and it ends by itself.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, E_FAIL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, DC_BRUSH, FillRect, GetDC, GetPixel, GetStockObject, HBRUSH, ReleaseDC,
    SetDCBrushColor, TextOutW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_STYLE, GetClientRect, GetWindowRect,
    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_MINIMIZE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SetParent, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NULL, WNDCLASSW, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::host::Window;
use crate::layout::{self, Rect};
use crate::taskbar;

const PROBE_CLASS: PCWSTR = w!("BarLensProbe");
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const SETTLE_TIME: Duration = Duration::from_millis(500);
const SAMPLE_COUNT: u32 = 10;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(80);
const SOURCE_WIDTH: i32 = 336;
const SOURCE_HEIGHT: i32 = 219;
const STILL_COLOR: COLORREF = rgb(0, 0, 255);

const fn rgb(red: u32, green: u32, blue: u32) -> COLORREF {
    COLORREF(red | green << 8 | blue << 16)
}

pub struct Thumbnail(isize);

impl Thumbnail {
    pub fn register(destination: HWND, source: HWND) -> Result<Self> {
        // SAFETY: Both handles are passed by value and validated by DWM.
        unsafe { DwmRegisterThumbnail(destination, source) }.map(Self)
    }

    /// Fills `destination` with `source_area`, or with the whole client area when it is `None`.
    pub fn show(&self, destination: RECT, source_area: Option<RECT>) -> Result<()> {
        let mut properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: destination,
            opacity: u8::MAX,
            fVisible: true.into(),
            fSourceClientAreaOnly: true.into(),
            ..Default::default()
        };
        if let Some(area) = source_area {
            properties.dwFlags |= DWM_TNP_RECTSOURCE;
            properties.rcSource = area;
        }
        // SAFETY: The thumbnail is registered and `properties` outlives the call.
        unsafe { DwmUpdateThumbnailProperties(self.0, &properties) }
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        // SAFETY: The thumbnail was registered by this process and is released once.
        if let Err(error) = unsafe { DwmUnregisterThumbnail(self.0) } {
            eprintln!("cannot unregister the thumbnail: {error}");
        }
    }
}

/// The left half changes color every frame; the right half stays blue and shows the frame number.
struct Source {
    window: Option<Window>,
    frame: u32,
    next_frame: Instant,
}

impl Source {
    fn paint(&mut self) {
        let Some(window) = &self.window else { return };
        if Instant::now() < self.next_frame {
            return;
        }
        self.next_frame = Instant::now() + FRAME_INTERVAL;
        self.frame += 1;
        let label: Vec<u16> = self.frame.to_string().encode_utf16().collect();
        let mut area = RECT::default();
        // SAFETY: The window belongs to this thread and the device context is released below.
        unsafe {
            if GetClientRect(window.0, &mut area).is_err() {
                return;
            }
            let middle = area.right / 2;
            let context = GetDC(Some(window.0));
            let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
            SetDCBrushColor(context, rgb(255, self.frame * 8 % 256, 0));
            FillRect(
                context,
                &RECT {
                    right: middle,
                    ..area
                },
                brush,
            );
            SetDCBrushColor(context, STILL_COLOR);
            FillRect(
                context,
                &RECT {
                    left: middle,
                    ..area
                },
                brush,
            );
            let _ = TextOutW(context, middle + 8, 8, &label);
            ReleaseDC(Some(window.0), context);
        }
    }

    /// Dispatches messages and keeps painting, as a real source would.
    fn run_for(&mut self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            let mut message = MSG::default();
            // SAFETY: `message` is a valid output pointer and is only used after it was filled.
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            self.paint();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Describes what the screen shows in the left and right half of `area`.
    fn observe(&mut self, area: Rect) -> String {
        self.run_for(SETTLE_TIME);
        let mut halves = [Vec::new(), Vec::new()];
        for _ in 0..SAMPLE_COUNT {
            self.run_for(SAMPLE_INTERVAL);
            // SAFETY: The screen device context is released before leaving the block.
            unsafe {
                let screen = GetDC(None);
                for (quarter, colors) in [1, 3].into_iter().zip(&mut halves) {
                    let x = area.left + area.width() * quarter / 4;
                    colors.push(GetPixel(screen, x, area.top + area.height() * 3 / 4));
                }
                ReleaseDC(None, screen);
            }
        }
        let [left, right] = halves.map(|colors| describe(&colors));
        format!("left: {left}, right: {right}")
    }
}

fn describe(samples: &[COLORREF]) -> String {
    let changes = samples.windows(2).filter(|pair| pair[0] != pair[1]).count();
    if changes > 0 {
        return format!("updating ({changes}/{} samples)", samples.len() - 1);
    }
    match samples.first() {
        Some(&STILL_COLOR) => "still blue".into(),
        Some(&COLORREF(0)) => "black".into(),
        Some(color) => format!("still #{:06X} (BGR)", color.0),
        None => "no samples".into(),
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Forwards the unmodified arguments received from the system.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

pub fn create_window(
    class: PCWSTR,
    extended_style: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    area: Rect,
    owner: Option<HWND>,
) -> Result<Window> {
    // SAFETY: The class is registered and `owner` is validated by the system.
    unsafe {
        let window = Window(CreateWindowExW(
            extended_style,
            class,
            w!("BarLens DWM probe"),
            style,
            area.left,
            area.top,
            area.width(),
            area.height(),
            owner,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?);
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

fn create_source() -> Result<Source> {
    let area = Rect {
        left: 200,
        top: 200,
        right: 200 + SOURCE_WIDTH,
        bottom: 200 + SOURCE_HEIGHT,
    };
    Ok(Source {
        window: Some(create_window(
            PROBE_CLASS,
            WS_EX_NOACTIVATE,
            WS_OVERLAPPEDWINDOW,
            area,
            None,
        )?),
        frame: 0,
        next_frame: Instant::now(),
    })
}

pub fn client_area(window: HWND) -> Result<RECT> {
    let mut area = RECT::default();
    // SAFETY: `area` is a valid output pointer.
    unsafe { GetClientRect(window, &mut area) }?;
    Ok(area)
}

fn report(destination: &str, case: &str, outcome: Result<String>) {
    let (code, observation) = match outcome {
        Ok(observation) => ("S_OK".into(), observation),
        Err(error) => (format!("0x{:08X}", error.code().0), "-".into()),
    };
    println!("| {destination} | {case} | {code} | {observation} |");
}

fn probe_taskbar_child(taskbar: HWND, area: Rect) -> Result<String> {
    let mut source = create_source()?;
    let window = create_window(
        PROBE_CLASS,
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        WS_POPUP,
        area,
        None,
    )?;
    let mut bounds = RECT::default();
    // SAFETY: The window belongs to this thread; WS_CHILD must be set before SetParent.
    unsafe {
        GetWindowRect(taskbar, &mut bounds)?;
        SetWindowLongPtrW(window.0, GWL_STYLE, WS_CHILD.0 as isize);
        SetParent(window.0, Some(taskbar))?;
        SetWindowPos(
            window.0,
            None,
            area.left - bounds.left,
            area.top - bounds.top,
            area.width(),
            area.height(),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
    }
    // Mounting fails with the same code as DWM, so its success is reported separately.
    report("taskbar child", "mounted", Ok("-".into()));
    let source_window = source.window.as_ref().map_or(HWND::default(), |w| w.0);
    let thumbnail = Thumbnail::register(window.0, source_window)?;
    thumbnail.show(client_area(window.0)?, None)?;
    Ok(source.observe(area))
}

fn probe_popup(
    name: &str,
    extended: WINDOW_EX_STYLE,
    owner: Option<HWND>,
    area: Rect,
) -> Result<()> {
    let mut source = create_source()?;
    let source_window = source.window.as_ref().map_or(HWND::default(), |w| w.0);
    let extended = extended | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let window = create_window(PROBE_CLASS, extended, WS_POPUP, area, owner)?;
    let whole = client_area(window.0)?;
    let thumbnail = match Thumbnail::register(window.0, source_window) {
        Ok(thumbnail) => thumbnail,
        Err(error) => {
            report(name, "register", Err(error));
            return Ok(());
        }
    };
    let check = |case: &str, source: &mut Source, source_area: Option<RECT>| {
        let shown = thumbnail.show(whole, source_area);
        report(name, case, shown.map(|()| source.observe(area)));
    };

    check("whole source", &mut source, None);

    let client = client_area(source_window)?;
    let right_half = RECT {
        left: client.right / 2,
        ..client
    };
    check(
        "cropped to the still right half",
        &mut source,
        Some(right_half),
    );
    check("crop reset", &mut source, Some(client));

    let cover_area = Rect {
        left: 180,
        top: 180,
        right: 220 + SOURCE_WIDTH,
        bottom: 220 + SOURCE_HEIGHT,
    };
    let cover = create_window(
        PROBE_CLASS,
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        WS_POPUP,
        cover_area,
        None,
    )?;
    check("source covered", &mut source, None);
    drop(cover);

    // SAFETY: The source window belongs to this thread.
    unsafe {
        SetWindowPos(
            source_window,
            None,
            0,
            0,
            SOURCE_WIDTH * 2,
            SOURCE_HEIGHT * 2,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
        )?;
    }
    check("source resized, crop unchanged", &mut source, None);
    let client = client_area(source_window)?;
    check("source resized, crop updated", &mut source, Some(client));

    // SAFETY: As above. The return value is the previous visibility.
    let _ = unsafe { ShowWindow(source_window, SW_MINIMIZE) };
    check("source minimized", &mut source, None);
    // SAFETY: As above.
    let _ = unsafe { ShowWindow(source_window, SW_SHOWNOACTIVATE) };
    check("source restored", &mut source, None);

    source.window = None;
    report(
        name,
        "source closed, before update",
        Ok(source.observe(area)),
    );
    check("source closed, after update", &mut source, None);
    Ok(())
}

/// Returns the taskbar and the screen area for a 16:9 picture on it. Blocks while measuring.
pub fn taskbar_area() -> Result<(HWND, Rect)> {
    // The probe waits for the measurement, so the monitor needs no window to notify.
    let monitor = taskbar::monitor(HWND::default(), WM_NULL);
    let taskbar = monitor
        .changes
        .recv_timeout(Duration::from_secs(5))
        .ok()
        .flatten()
        .ok_or_else(|| Error::new(E_FAIL, "the taskbar could not be measured"))?;
    let place = layout::place_widget(&taskbar.geometry)
        .ok_or_else(|| Error::new(E_FAIL, "no room on the taskbar"))?;
    let taskbar = HWND(taskbar.window as *mut _);
    let mut bounds = RECT::default();
    // SAFETY: `bounds` is a valid output pointer.
    unsafe { GetWindowRect(taskbar, &mut bounds) }?;
    let width = place.height() * 16 / 9;
    let area = Rect {
        left: bounds.left + place.right - width.min(place.width()),
        top: bounds.top,
        right: bounds.left + place.right,
        bottom: bounds.top + place.height(),
    };
    Ok((taskbar, area))
}

pub fn run() -> Result<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        // SAFETY: Both calls take constants and return handles that need no cleanup.
        hInstance: unsafe { GetModuleHandleW(None)? }.into(),
        hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
        lpszClassName: PROBE_CLASS,
        ..Default::default()
    };
    // SAFETY: The class name is static and the procedure matches the required signature.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Error::from_thread());
    }

    let (taskbar, area) = taskbar_area()?;
    println!("| Destination | Case | HRESULT | Observed |");
    println!("| --- | --- | --- | --- |");
    report(
        "taskbar child",
        "whole source",
        probe_taskbar_child(taskbar, area),
    );
    probe_popup(
        "popup owned by the taskbar",
        WINDOW_EX_STYLE(0),
        Some(taskbar),
        area,
    )?;
    probe_popup("topmost popup", WS_EX_TOPMOST, None, area)
}
