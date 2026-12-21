use anyhow::{Result, ensure};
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
#[derive(Debug, PartialEq)]
pub enum Browser {
    Fullscreen,
    Clarify,
}
pub fn browser_request(text: &str) -> Option<Browser> {
    let words = text.to_ascii_lowercase().replace(['.', ',', '!', '?'], " ");
    let phrase = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut phrase = phrase.as_str();
    for prefix in [
        "please ",
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "please ",
    ] {
        phrase = phrase.strip_prefix(prefix).unwrap_or(phrase);
    }
    let phrase = phrase.strip_suffix(" please").unwrap_or(phrase);
    let phrase = phrase.strip_suffix(" mode").unwrap_or(phrase);
    let (clear, rest) = if let Some(rest) = phrase
        .strip_prefix("full screen ")
        .or_else(|| phrase.strip_prefix("fullscreen "))
    {
        (true, rest)
    } else if let Some(rest) = phrase.strip_prefix("full skin ") {
        (false, rest)
    } else if let Some(app) = phrase
        .strip_suffix(" full screen")
        .or_else(|| phrase.strip_suffix(" fullscreen"))
    {
        let app = app
            .strip_suffix(" into")
            .or_else(|| app.strip_suffix(" in"))
            .unwrap_or(app);
        (
            true,
            app.strip_prefix("make ")
                .or_else(|| app.strip_prefix("put "))
                .unwrap_or(app),
        )
    } else {
        return None;
    };
    match rest.strip_prefix("my ").unwrap_or(rest) {
        "chrome" | "google chrome" if clear => Some(Browser::Fullscreen),
        "microme" | "chrome" | "google chrome" | "home" | "crome" | "micro chrome" => {
            Some(Browser::Clarify)
        }
        _ => None,
    }
}

pub fn chrome_target(
    window: windows_sys::Win32::Foundation::HWND,
) -> Result<freefall_client_core::privacy::TargetBinding> {
    use anyhow::Context;
    use freefall_windows::win::probe;
    let pid = probe::pid_of(probe::hwnd(window as isize));
    let start_time = probe::start_time(pid).context("Chrome window closed")?;
    let path = probe::image_path(pid).context("Cannot verify Chrome process")?;
    ensure!(
        std::path::Path::new(&path)
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("chrome.exe")),
        "Chrome is not in focus. F11 was not sent."
    );
    Ok(freefall_client_core::privacy::TargetBinding { pid, start_time })
}

pub fn fullscreen(driver: &mut crate::driver::Mcp, visible: bool, execute: bool) -> Result<()> {
    use freefall_client_core::{backend::Input, plan::PlannedEvent, protocol::Mode};
    use freefall_windows::win::input::WinInput;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    driver.open_app("google chrome", false, execute)?;
    if !execute {
        println!("Would put Chrome in full screen");
        return Ok(());
    }
    let window = unsafe { GetForegroundWindow() };
    ensure!(!window.is_null(), "Cannot find Chrome");
    let binding = chrome_target(window)?;
    let fullscreen = || -> Result<bool> {
        unsafe {
            use windows_sys::Win32::Graphics::Gdi::*;
            ensure!(GetForegroundWindow() == window, "Window changed");
            let mut r = std::mem::zeroed();
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            ensure!(
                GetWindowRect(window, &mut r) != 0
                    && GetMonitorInfoW(
                        MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
                        &mut info
                    ) != 0,
                "Cannot read display bounds"
            );
            let m = info.rcMonitor;
            Ok((r.left, r.top, r.right, r.bottom) == (m.left, m.top, m.right, m.bottom))
        }
    };
    if visible {
        driver.indicate()?;
    }
    crate::check_stop()?;
    if !fullscreen()? {
        let keys = [
            PlannedEvent::KeyDown { key: "f11".into() },
            PlannedEvent::KeyUp { key: "f11".into() },
        ];
        WinInput::default()
            .post(&keys, Mode::Drive, Some(binding))
            .map_err(anyhow::Error::msg)?;
        for _ in 0..60 {
            crate::check_stop()?;
            std::thread::sleep(std::time::Duration::from_millis(35));
            if fullscreen()? {
                break;
            }
        }
    }
    ensure!(fullscreen()?, "Could not verify Chrome full screen");
    println!("Chrome is in full screen");
    Ok(())
}
#[test]
fn uncertain_speech_needs_an_answer() {
    assert_eq!(browser_request("Full skin my home"), Some(Browser::Clarify));
    assert_eq!(
        browser_request("Full screen microme."),
        Some(Browser::Clarify)
    );
    assert_eq!(
        browser_request("Full screen my Chrome"),
        Some(Browser::Fullscreen)
    );
    assert_eq!(
        browser_request("Make Google Chrome fullscreen"),
        Some(Browser::Fullscreen)
    );
    for phrase in [
        "can you full screen my Chrome",
        "Could you please put my Chrome in full screen mode?",
        "Would you make Google Chrome fullscreen please?",
    ] {
        assert_eq!(
            browser_request(phrase),
            Some(Browser::Fullscreen),
            "{phrase}"
        );
    }
    for phrase in [
        "Do not full screen my Chrome",
        "Can you not full screen my Chrome",
        "Can you exit full screen in Chrome",
    ] {
        assert_eq!(browser_request(phrase), None);
    }
}
