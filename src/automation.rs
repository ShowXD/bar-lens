//! Access to UI Automation, which asks other programs and therefore may block.

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
use windows::core::Result;

/// Keeps COM initialized on a worker thread that owns no windows.
pub struct ComApartment(());

impl ComApartment {
    pub fn enter() -> Result<Self> {
        // SAFETY: Balanced by Drop. Every caller is a thread that has not used COM before.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self(()))
    }

    /// Callers drop it before the apartment.
    pub fn automation(&self) -> Result<IUIAutomation> {
        // SAFETY: `self` shows that COM is initialized on this thread.
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: Only constructed after CoInitializeEx succeeded on this thread.
        unsafe { CoUninitialize() };
    }
}
