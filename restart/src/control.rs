use anyhow::Result;
use freefall_client_core::safety::{Decision, InputArbiter, UserEventKind};
use freefall_windows::win::monitor::Monitor;
use std::cell::RefCell;

// Hook lifetime matches one authorized task. The controller and the ACP
// polling loop run on the same thread. Raw keys never leave the hook.
thread_local! {
    static ACTIVE:RefCell<Option<(Monitor,InputArbiter)>>=const{RefCell::new(None)};
}
pub struct Takeover;
impl Takeover {
    pub fn start() -> Result<Self> {
        let monitor = Monitor::start().map_err(anyhow::Error::msg)?;
        ACTIVE.with(|cell| *cell.borrow_mut() = Some((monitor, InputArbiter::new())));
        Ok(Self)
    }
}
impl Drop for Takeover {
    fn drop(&mut self) {
        ACTIVE.with(|cell| {
            cell.borrow_mut().take();
        });
    }
}
pub fn check() -> Result<()> {
    ACTIVE.with(|cell| {
        if let Some((monitor, arbiter)) = cell.borrow_mut().as_mut() {
            for event in monitor.drain() {
                if matches!(event.kind, UserEventKind::KeyDown { escape: false })
                    && crate::desktop::held(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F8)
                {
                    continue;
                }
                match arbiter.observe(event, true) {
                    Decision::Ignore => {}
                    Decision::Interrupt => anyhow::bail!("User took control"),
                    Decision::KillAll => anyhow::bail!("Cancelled"),
                }
            }
        }
        Ok(())
    })
}
#[derive(Debug)]
pub struct ReservedKey;
impl std::fmt::Display for ReservedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The approval key is reserved for the user")
    }
}
impl std::error::Error for ReservedKey {}
