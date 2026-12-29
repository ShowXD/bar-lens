//! Reads the tabs of the user's browsers. Addresses and titles are private: never log or store them.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationSelectionItemPattern,
    IUIAutomationValuePattern, PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
    UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_SelectionItemPatternId,
    UIA_TabItemControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW;
use windows::core::{BSTR, Result};

use crate::automation::ComApartment;
use crate::browser::WINDOW_CLASS;
use crate::window::{self, class_name, extended_style, is_visible};
use crate::youtube;

/// The class names of the tabs in Chrome, Edge and Brave. Pages contain other tabs.
const TAB_CLASSES: [&str; 3] = ["Tab", "EdgeTab", "BraveTab"];

pub struct ActiveTab {
    pub title: String,
    pub address: String,
}

/// The windows of the user's browsers.
fn browser_windows() -> Result<impl Iterator<Item = HWND>> {
    Ok(window::all()?.into_iter().filter(|window| {
        // BarLens turns its own browser window into a tool window.
        is_visible(*window)
            && class_name(*window) == WINDOW_CLASS
            && !extended_style(*window).contains(WS_EX_TOOLWINDOW)
    }))
}

/// The text in the address bar. Windows of other programs have none, which is an error here.
fn address(automation: &IUIAutomation, window: HWND) -> Result<String> {
    // SAFETY: `automation` belongs to this thread. A stale window makes the call fail.
    unsafe {
        let is_address_bar = automation.CreatePropertyConditionEx(
            UIA_ClassNamePropertyId,
            &VARIANT::from(BSTR::from("OmniboxView")),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let address = automation
            .ElementFromHandle(window)?
            .FindFirst(TreeScope_Descendants, &is_address_bar)?
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?
            .CurrentValue()?;
        Ok(String::from_utf16_lossy(&address))
    }
}

/// The active tab of every browser window. Other tabs do not show their address anywhere.
pub fn active(automation: &IUIAutomation) -> Result<Vec<ActiveTab>> {
    let mut tabs = Vec::new();
    for window in browser_windows()? {
        if let Ok(address) = address(automation, window) {
            let title = window::title(window);
            tabs.push(ActiveTab { title, address });
        }
    }
    Ok(tabs)
}

/// Identifies a tab as long as it stays in its window.
pub type TabId = Vec<i32>;

pub struct Tab {
    window: HWND,
    element: IUIAutomationElement,
}

impl Tab {
    /// Also contains what the browser says about the tab, such as its memory usage.
    pub fn name(&self) -> Result<String> {
        // SAFETY: The element belongs to this thread. It reports an error once the tab is gone.
        unsafe { self.element.CurrentName() }.map(|name| String::from_utf16_lossy(&name))
    }

    pub fn id(&self) -> Result<TabId> {
        // SAFETY: Windows returns an array of 32-bit integers with one dimension, which is locked
        // while it is read and destroyed once.
        unsafe {
            let array = self.element.GetRuntimeId()?;
            let mut numbers = std::ptr::null_mut();
            let id = SafeArrayGetUBound(array, 1).and_then(|last| {
                SafeArrayAccessData(array, &mut numbers)?;
                let id = std::slice::from_raw_parts(numbers.cast::<i32>(), last as usize + 1);
                let id = id.to_vec();
                SafeArrayUnaccessData(array)?;
                Ok(id)
            });
            SafeArrayDestroy(array)?;
            id
        }
    }

    fn selection(&self) -> Result<IUIAutomationSelectionItemPattern> {
        // SAFETY: As above.
        unsafe { self.element.GetCurrentPatternAs(UIA_SelectionItemPatternId) }
    }

    pub fn is_active(&self) -> bool {
        // SAFETY: As above.
        self.selection()
            .and_then(|selection| unsafe { selection.CurrentIsSelected() })
            .is_ok_and(|is_selected| is_selected.as_bool())
    }

    /// Brings the tab to the front of its window.
    pub fn activate(&self) -> Result<()> {
        // SAFETY: As above.
        unsafe { self.selection()?.Select() }
    }

    /// The video in the tab. `None` while the tab is in the background.
    pub fn video(&self, automation: &IUIAutomation) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let address = address(automation, self.window).ok()?;
        youtube::video_id(&address).map(Into::into)
    }
}

/// Every tab of the user's browsers.
pub fn all(automation: &IUIAutomation) -> Result<Vec<Tab>> {
    // SAFETY: `automation` belongs to this thread.
    let is_tab = unsafe {
        automation.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TabItemControlTypeId.0),
        )
    }?;
    let mut tabs = Vec::new();
    for window in browser_windows()? {
        // SAFETY: As above. A window that closes meanwhile makes the calls fail.
        let found = unsafe {
            automation
                .ElementFromHandle(window)
                .and_then(|root| root.FindAll(TreeScope_Descendants, &is_tab))
        };
        let Ok(found) = found else { continue };
        // SAFETY: As above.
        unsafe {
            for index in 0..found.Length()? {
                let element = found.GetElement(index)?;
                let class = element.CurrentClassName().unwrap_or_default();
                let class = String::from_utf16_lossy(&class);
                if TAB_CLASSES.contains(&&*class) {
                    tabs.push(Tab { window, element });
                }
            }
        }
    }
    Ok(tabs)
}

/// The YouTube tabs of the user's browsers with the titles of their videos. Blocks, so the UI
/// thread must not call it.
pub fn youtube_tabs() -> Result<Vec<(TabId, String)>> {
    let apartment = ComApartment::enter()?;
    let automation = apartment.automation()?;
    let found = all(&automation)?.into_iter().filter_map(|tab| {
        let title = youtube::video_title(&tab.name().ok()?)?.to_owned();
        Some((tab.id().ok()?, title))
    });
    Ok(found.collect())
}
