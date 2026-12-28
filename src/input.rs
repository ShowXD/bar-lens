//! A small window in which the user enters one line of text.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW,
    ES_AUTOHSCROLL, ES_PASSWORD, EndDialog, GetDlgItemTextW, GetWindowLongPtrW, ICON_BIG,
    ICON_SMALL, IDCANCEL, IDOK, MB_ICONWARNING, MB_OK, MessageBoxW, SM_CXICON, SM_CXSMICON,
    SendMessageW, SetDlgItemTextW, SetForegroundWindow, SetWindowLongPtrW, WINDOW_LONG_PTR_INDEX,
    WM_COMMAND, WM_INITDIALOG, WM_SETICON, WS_BORDER, WS_CAPTION, WS_CHILD, WS_DISABLED,
    WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{Error, HSTRING};

use crate::platform::AppIcon;

const EDIT_ID: i32 = 100;
const REMOVE_ID: i32 = 101;
/// Longer texts are cut.
pub const MAXIMUM_LENGTH: usize = 512;

pub struct Form {
    pub title: &'static str,
    pub hint: &'static str,
    pub text: String,
    pub is_secret: bool,
    /// The text of the button that removes what is stored, and whether there is something.
    pub removal: Option<(&'static str, bool)>,
    /// Stores the text, or removes it for `None`. An error is shown and leaves the window open.
    pub submit: fn(Option<&str>) -> Result<(), String>,
}

/// What the procedure of the dialog needs.
struct Dialog {
    form: Form,
    /// With what `WM_SETICON` calls them. The window does not own its icons.
    icons: Vec<(u32, AppIcon)>,
}

/// Shows the form on a thread of its own, and calls `on_change` there after a change. Does nothing
/// while `is_open` says that the window is already there.
pub fn show(
    is_open: &'static AtomicBool,
    form: fn() -> Form,
    on_change: impl FnOnce() + Send + 'static,
) {
    if is_open.swap(true, Ordering::Relaxed) {
        return;
    }
    thread::spawn(move || {
        let form = form();
        let template = Template::new(&form);
        let icons = [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)];
        let icons = icons.into_iter().filter_map(|(kind, metric)| {
            let icon = AppIcon::load(metric);
            icon.inspect_err(|error| eprintln!("cannot load the window icon: {error}"))
                .ok()
                .map(|icon| (kind, icon))
        });
        let dialog = Dialog {
            icons: icons.collect(),
            form,
        };
        // SAFETY: The template is complete and aligned. It and `dialog` outlive the call.
        let result = unsafe {
            DialogBoxIndirectParamW(
                GetModuleHandleW(None).ok().map(Into::into),
                template.0.as_ptr().cast::<DLGTEMPLATE>(),
                None,
                Some(dialog_procedure),
                LPARAM(&raw const dialog as isize),
            )
        };
        if result == -1 {
            eprintln!("cannot show an input window: {}", Error::from_thread());
        }
        is_open.store(false, Ordering::Relaxed);
        if result == 1 {
            on_change();
        }
    });
}

/// A dialog in the format of `DLGTEMPLATE`, which wants an alignment of four bytes.
struct Template(Vec<u32>);

impl Template {
    fn new(form: &Form) -> Self {
        const BUTTON: u16 = 0x80;
        const EDIT: u16 = 0x81;
        const STATIC: u16 = 0x82;
        let child = (WS_CHILD | WS_VISIBLE).0;
        let button = child | WS_TABSTOP.0;
        let mut entering = button | WS_BORDER.0 | ES_AUTOHSCROLL as u32;
        if form.is_secret {
            entering |= ES_PASSWORD as u32;
        }
        let mut items = vec![
            (STATIC, child, [8, 8, 224, 20], -1, form.hint),
            (EDIT, entering, [8, 32, 224, 13], EDIT_ID, ""),
        ];
        if let Some((text, is_possible)) = form.removal {
            let disabled = if is_possible { 0 } else { WS_DISABLED.0 };
            items.push((BUTTON, button | disabled, [8, 54, 50, 14], REMOVE_ID, text));
        }
        items.extend([
            (
                BUTTON,
                button | BS_DEFPUSHBUTTON as u32,
                [128, 54, 50, 14],
                IDOK.0,
                "儲存",
            ),
            (BUTTON, button, [182, 54, 50, 14], IDCANCEL.0, "取消"),
        ]);
        let mut units = Vec::new();
        let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE).0
            | (DS_SETFONT | DS_MODALFRAME | DS_CENTER) as u32;
        push_number(&mut units, style);
        push_number(&mut units, WS_EX_TOPMOST.0);
        units.extend([items.len() as u16, 0, 0, 240, 76]);
        // Neither a menu nor a class of its own.
        units.extend([0, 0]);
        push_text(&mut units, form.title);
        units.push(9);
        push_text(&mut units, "Microsoft JhengHei UI");
        for (class, style, area, id, text) in items {
            if units.len() % 2 == 1 {
                units.push(0);
            }
            push_number(&mut units, style);
            push_number(&mut units, 0);
            units.extend(area);
            units.extend([id as u16, 0xffff, class]);
            push_text(&mut units, text);
            units.push(0);
        }
        Self(
            units
                .chunks(2)
                .map(|pair| u32::from(pair[0]) | u32::from(*pair.get(1).unwrap_or(&0)) << 16)
                .collect(),
        )
    }
}

fn push_number(units: &mut Vec<u16>, number: u32) {
    units.extend([number as u16, (number >> 16) as u16]);
}

fn push_text(units: &mut Vec<u16>, text: &str) {
    units.extend(text.encode_utf16());
    units.push(0);
}

/// Ends the dialog with 1 when something changed.
unsafe extern "system" fn dialog_procedure(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    // `DWLP_USER`, which the bindings lack: behind the result and the procedure of the dialog.
    const DIALOG: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(2 * size_of::<isize>() as i32);
    if message == WM_INITDIALOG {
        // SAFETY: The window belongs to this thread, and `lparam` is the `Dialog` given by `show`,
        // which outlives the dialog.
        unsafe {
            SetWindowLongPtrW(dialog, DIALOG, lparam.0);
            let Dialog { form, icons } = &*(lparam.0 as *const Dialog);
            for (kind, icon) in icons {
                let kind = WPARAM(*kind as usize);
                SendMessageW(
                    dialog,
                    WM_SETICON,
                    Some(kind),
                    Some(LPARAM(icon.0.0 as isize)),
                );
            }
            if let Err(error) = SetDlgItemTextW(dialog, EDIT_ID, &HSTRING::from(&form.text)) {
                eprintln!("cannot fill the input window: {error}");
            }
            let _ = SetForegroundWindow(dialog);
        }
        // Windows sets the focus to the first field.
        return 1;
    }
    if message != WM_COMMAND {
        return 0;
    }
    // SAFETY: Commands also arrive before the initialization, when there is nothing yet.
    // Afterwards it is the one that `show` keeps until the dialog ends.
    let shown = unsafe { (GetWindowLongPtrW(dialog, DIALOG) as *const Dialog).as_ref() };
    let Some(Dialog { form, .. }) = shown else {
        return 0;
    };
    let outcome = match wparam.0 as u16 as i32 {
        id if id == IDOK.0 => {
            let mut text = [0u16; MAXIMUM_LENGTH + 2];
            // SAFETY: The window belongs to this thread.
            let length = unsafe { GetDlgItemTextW(dialog, EDIT_ID, &mut text) } as usize;
            (form.submit)(Some(&String::from_utf16_lossy(&text[..length])))
        }
        REMOVE_ID => (form.submit)(None),
        id if id == IDCANCEL.0 => {
            end(dialog, 0);
            return 1;
        }
        _ => return 0,
    };
    match outcome {
        Ok(()) => end(dialog, 1),
        Err(text) => {
            // SAFETY: The strings outlive the call.
            unsafe {
                MessageBoxW(
                    Some(dialog),
                    &HSTRING::from(text),
                    &HSTRING::from(form.title),
                    MB_OK | MB_ICONWARNING,
                )
            };
        }
    }
    1
}

fn end(dialog: HWND, result: isize) {
    // SAFETY: Called from the procedure of the dialog.
    if let Err(error) = unsafe { EndDialog(dialog, result) } {
        eprintln!("cannot close an input window: {error}");
    }
}
