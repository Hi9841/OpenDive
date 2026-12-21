use crate::driver::Mcp;
use anyhow::{Result, bail, ensure};
use std::{
    mem::zeroed,
    ptr::null_mut,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
pub fn held(k: u16) -> bool {
    unsafe { GetAsyncKeyState(k as i32) < 0 }
}
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: i32,
    pub height: i32,
    window: HWND,
    binding: freefall_client_core::privacy::TargetBinding,
    rect: RECT,
}
fn bounds() -> Result<(HWND, RECT)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut r = zeroed();
        ensure!(
            !hwnd.is_null() && GetWindowRect(hwnd, &mut r) != 0,
            "No foreground window"
        );
        r.left = r.left.max(0);
        r.top = r.top.max(0);
        r.right = r.right.min(GetSystemMetrics(SM_CXSCREEN));
        r.bottom = r.bottom.min(GetSystemMetrics(SM_CYSCREEN));
        ensure!(
            r.right > r.left && r.bottom > r.top,
            "Move the window to the primary display"
        );
        Ok((hwnd, r))
    }
}
impl Frame {
    pub fn capture() -> Result<Self> {
        let (window, rect) = bounds()?;
        use freefall_windows::win::probe;
        let pid = probe::pid_of(probe::hwnd(window as isize));
        let binding = freefall_client_core::privacy::TargetBinding {
            pid,
            start_time: probe::start_time(pid)
                .ok_or_else(|| anyhow::anyhow!("Cannot identify target process"))?,
        };
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let width = w.min(1280);
        let height = (h * width / w).max(1);
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        unsafe {
            let dc = GetDC(null_mut());
            let mem = CreateCompatibleDC(dc);
            let bitmap = CreateCompatibleBitmap(dc, width, height);
            let old = SelectObject(mem, bitmap);
            SetStretchBltMode(mem, HALFTONE);
            let copied = StretchBlt(
                mem, 0, 0, width, height, dc, rect.left, rect.top, w, h, SRCCOPY,
            );
            SelectObject(mem, old);
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let rows = GetDIBits(
                mem,
                bitmap,
                0,
                height as u32,
                pixels.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            DeleteObject(bitmap);
            DeleteDC(mem);
            ReleaseDC(null_mut(), dc);
            ensure!(copied != 0 && rows == height, "Screen capture failed");
        }
        let rgb: Vec<_> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 78).encode(
            &rgb,
            width as u32,
            height as u32,
            image::ExtendedColorType::Rgb8,
        )?;
        let frame = Self {
            jpeg,
            width,
            height,
            window,
            binding,
            rect,
        };
        frame.check()?;
        Ok(frame)
    }
    pub fn fullscreen(&self) -> bool {
        unsafe {
            let mut info: MONITORINFO = zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            let mut r = zeroed();
            if GetWindowRect(self.window, &mut r) == 0
                || GetMonitorInfoW(
                    MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                ) == 0
            {
                return false;
            }
            let m = info.rcMonitor;
            (r.left, r.top, r.right, r.bottom) == (m.left, m.top, m.right, m.bottom)
        }
    }
    pub fn same_bounds(&self) -> bool {
        bounds().is_ok_and(|(hwnd, r)| {
            let f = self.rect;
            hwnd == self.window
                && (r.left, r.top, r.right, r.bottom) == (f.left, f.top, f.right, f.bottom)
        })
    }
    pub fn check(&self) -> Result<()> {
        crate::check_stop()?;
        ensure!(self.same_bounds(), "Foreground window changed");
        Ok(())
    }
    pub fn run(&self, line: &str, driver: &mut Mcp, visible: bool, execute: bool) -> Result<bool> {
        self.check()?;
        use freefall_client_core::{
            backend::Input,
            lines::{self, Line},
            plan::{Mapping, plan},
            protocol::Mode,
        };
        use freefall_gate::{Action, Platform, Rules};
        use freefall_lines::{Parsed, commands::format_command, parse_line};
        use freefall_windows::win::input::WinInput;
        let right = line
            .strip_prefix("right ")
            .map(|tail| format!("click {tail} right"));
        let parsed = parse_line(
            right.as_deref().unwrap_or(line),
            Some(self.width.into()),
            Some(self.height.into()),
            0,
            None,
            true,
        );
        let cmd = match parsed {
            Some(Parsed::Command(c)) => c,
            Some(Parsed::Rejected(r)) => bail!("Freefall rejected the line: {}", r.reason),
            None => bail!("Expected a Freefall command"),
        };
        let text = cmd
            .args
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let verb = cmd.verb.as_str();
        let map = Mapping {
            region: [
                self.rect.left as f64,
                self.rect.top as f64,
                (self.rect.right - self.rect.left) as f64,
                (self.rect.bottom - self.rect.top) as f64,
            ],
            frame: [self.width as u32, self.height as u32],
        };
        let position = |x, y| -> Result<(i32, i32)> {
            let (x, y) = map.to_global(x, y).map_err(anyhow::Error::msg)?;
            Ok((x.floor() as i32, y.floor() as i32))
        };
        let action = match verb {
            "say" | "done" => {
                println!("{text}");
                return Ok(true);
            }
            "point_at" => {
                let (x, y) = position(cmd.int("x"), cmd.int("y"))?;
                if visible {
                    driver.point(x, y)?;
                }
                return Ok(true);
            }
            "press" => {
                let keys: Vec<String> = serde_json::from_value(cmd.args["keys"].clone())?;
                if keys.iter().any(|key| key.eq_ignore_ascii_case("f8")) {
                    return Err(crate::control::ReservedKey.into());
                }
                ensure!(
                    keys.iter()
                        .any(|k| !matches!(k.as_str(), "cmd" | "control" | "option" | "shift")),
                    "Modifier alone"
                );
                Line::Press { keys }
            }
            "type" => {
                ensure!(!text.contains(char::is_control), "Invalid text");
                Line::Type { text: text.into() }
            }
            "move" | "click" | "double" | "drag" | "scroll" | "wait" => {
                lines::parse(&format_command(&cmd)).map_err(anyhow::Error::msg)?
            }
            _ => bail!("Unsupported action {verb}"),
        };
        let mut gate = freefall_gate::Command {
            verb: cmd.verb.clone(),
            ..Default::default()
        };
        match &action {
            Line::Press { keys } => gate.keys = Some(keys.clone()),
            Line::Type { text } => gate.text = Some(text.clone()),
            Line::Scroll { dx, dy, .. } => ensure!(
                dx.unsigned_abs().max(dy.unsigned_abs()) <= 2000,
                "Scroll too far"
            ),
            Line::Wait { ms } => {
                if execute {
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_millis(*ms) {
                        self.check()?;
                        sleep(Duration::from_millis(20));
                    }
                }
                return Ok(!execute);
            }
            _ => {}
        }
        let rules = Rules::new(Platform::host());
        let verdict = rules.rule_check(&gate, &[]);
        if let Some(v) = &verdict {
            ensure!(v.action != Action::Deny, "Blocked: {}", v.reason)
        }
        let view_key = matches!(&action,Line::Press{keys} if keys.len()==1 && keys[0].eq_ignore_ascii_case("f11"));
        let approval = (rules.needs_risk_check(&gate, &[]) && !view_key)
            || verdict.is_some_and(|v| v.action == Action::Confirm)
            || matches!(
                action,
                Line::Drag { .. } | Line::Type { .. } | Line::Click { .. } | Line::Double { .. }
            );
        let events = plan(&action, &map).map_err(anyhow::Error::msg)?;
        let target = action.point().map(|(x, y)| position(x, y)).transpose()?;
        let end = if let Line::Drag { x2, y2, .. } = action {
            Some(position(x2, y2)?)
        } else {
            None
        };
        println!("Proposed {line}");
        if visible && let Some((x, y)) = target {
            driver.point(x, y)?;
        }
        if !execute {
            return Ok(true);
        }
        if approval {
            self.approve(line)?;
        }
        self.check()?;
        for (x, y) in target.into_iter().chain(end) {
            ensure!(
                unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } == self.window,
                "Another window covers the target"
            );
        }
        let mut input = WinInput::default();
        input
            .post(&events, Mode::Drive, Some(self.binding))
            .map_err(anyhow::Error::msg)?;
        if visible && let Some((x, y)) = end {
            driver.point(x, y)?;
        }
        sleep(Duration::from_millis(250));
        Ok(false)
    }
}

// Local consent is independent of the model. This window never activates,
// and is destroyed before the next capture or input dispatch.
struct Approval(HWND);
const APPROVAL_ID: i32 = 0x4f44;
impl Drop for Approval {
    fn drop(&mut self) {
        unsafe {
            UnregisterHotKey(self.0, APPROVAL_ID);
            DestroyWindow(self.0);
        }
    }
}
impl Approval {
    fn show(line: &str) -> Result<Self> {
        let text = format!("OpenDive    |    F8 to approve    |    Esc to cancel\n{line}");
        let label: Vec<u16> = text.encode_utf16().chain([0]).collect();
        ensure!(!line.contains(char::is_control), "Invalid action label");
        let width = unsafe { GetSystemMetrics(SM_CXSCREEN) }.min(720);
        let height = (70 + ((label.len() / 55) as i32) * 22).min(500);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows_sys::core::w!("STATIC"),
                label.as_ptr(),
                WS_POPUP | WS_BORDER | 0x0001 | 0x0080,
                (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
                24,
                width,
                height,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        ensure!(!hwnd.is_null(), "Cannot display approval");
        let notice = Approval(hwnd);
        unsafe {
            ensure!(
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0,
                "Cannot exclude confirmation from capture"
            );
            ensure!(
                RegisterHotKey(hwnd, APPROVAL_ID, MOD_NOREPEAT, VK_F8 as u32) != 0,
                "F8 is in use by another application"
            );
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            UpdateWindow(hwnd);
            ensure!(IsWindowVisible(hwnd) != 0, "Cannot show confirmation");
        }
        Ok(notice)
    }
}
impl Frame {
    pub fn approve(&self, line: &str) -> Result<()> {
        self.check()?;
        let notice = Approval::show(line)?;
        let hwnd = notice.0;
        let start = Instant::now();
        loop {
            self.check()?;
            ensure!(
                start.elapsed() < Duration::from_secs(20),
                "Approval expired"
            );
            let mut msg: MSG = unsafe { zeroed() };
            while unsafe { PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) } != 0 {
                if msg.message == WM_HOTKEY && msg.wParam == APPROVAL_ID as usize && held(VK_F8) {
                    self.check()?;
                    return Ok(());
                }
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            sleep(Duration::from_millis(8));
        }
    }
}
#[cfg(test)]
pub fn verify_notice() {
    unsafe {
        let front = GetForegroundWindow();
        let notice = Approval::show("click 50 40").unwrap();
        let hwnd = notice.0;
        assert_ne!(IsWindowVisible(hwnd), 0);
        assert_eq!(GetForegroundWindow(), front);
        let mut affinity = 0;
        assert_ne!(GetWindowDisplayAffinity(hwnd, &mut affinity), 0);
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE);
        drop(notice);
        assert_eq!(IsWindow(hwnd), 0);
    }
}
