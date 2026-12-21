use crate::overlay::CursorOverlay;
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
            .chunks_exact(4)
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
            rect,
        };
        frame.check()?;
        Ok(frame)
    }
    pub fn check(&self) -> Result<()> {
        crate::check_stop()?;
        let (hwnd, r) = bounds()?;
        let f = self.rect;
        ensure!(
            hwnd == self.window
                && (r.left, r.top, r.right, r.bottom) == (f.left, f.top, f.right, f.bottom),
            "Foreground window changed"
        );
        Ok(())
    }
    pub fn run(&self, line: &str, pointer: &CursorOverlay, execute: bool) -> Result<bool> {
        self.check()?;
        let mut inputs = Vec::new();
        let mut target = None;
        if let Some(s) = line.strip_prefix("done ") {
            println!("{}", serde_json::from_str::<String>(s)?);
            return Ok(true);
        }
        if let Some(s) = line.strip_prefix("type ") {
            let text = serde_json::from_str::<String>(s)?;
            ensure!(
                !text.is_empty() && text.len() <= 2000 && !text.contains(char::is_control),
                "Invalid text"
            );
            for ch in text.encode_utf16() {
                keys(&mut inputs, 0, ch, KEYEVENTF_UNICODE)
            }
        } else {
            let parts: Vec<_> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["click", x, y] | ["scroll", x, y, "0", _] => {
                    let (x, y) = (x.parse::<i32>()?, y.parse::<i32>()?);
                    ensure!(
                        (0..self.width).contains(&x) && (0..self.height).contains(&y),
                        "Outside frame"
                    );
                    let r = self.rect;
                    target = Some((
                        r.left + x * (r.right - r.left) / self.width,
                        r.top + y * (r.bottom - r.top) / self.height,
                    ));
                    if parts[0] == "click" {
                        for flag in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                            inputs.push(mouse(flag, 0))
                        }
                    } else {
                        let delta = parts[4].parse::<i32>()?;
                        ensure!((-5..=5).contains(&delta) && delta != 0, "Invalid scroll");
                        inputs.push(mouse(MOUSEEVENTF_WHEEL, delta * 120))
                    }
                }
                ["press", key] => keys(
                    &mut inputs,
                    match *key {
                        "return" => VK_RETURN,
                        "tab" => VK_TAB,
                        "backspace" => VK_BACK,
                        "escape" => VK_ESCAPE,
                        _ => bail!("Unsupported key"),
                    },
                    0,
                    0,
                ),
                ["open", "\"Chrome\""] => {}
                _ => bail!("Unsupported planner output"),
            }
        }
        println!("Proposed {line}");
        if !execute {
            return Ok(true);
        }
        if let Some((x, y)) = target {
            pointer.move_to(x, y)
        }
        println!("F8 to approve this action. Esc cancels.");
        let start = Instant::now();
        let mut armed = false;
        loop {
            self.check()?;
            ensure!(
                start.elapsed() < Duration::from_secs(20),
                "Approval expired"
            );
            if !held(VK_F8) {
                armed = true
            } else if armed {
                break;
            }
            sleep(Duration::from_millis(15));
        }
        ensure!(
            ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
                .into_iter()
                .any(held),
            "Release modifiers"
        );
        if let Some((x, y)) = target {
            unsafe {
                ensure!(
                    GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == self.window,
                    "Another window covers the target"
                );
                ensure!(SetCursorPos(x, y) != 0, "Pointer move failed");
            }
            pointer.pulse_click(x, y, false);
        }
        self.check()?;
        if inputs.is_empty() {
            std::process::Command::new("explorer.exe")
                .arg("chrome.exe")
                .spawn()?;
        } else {
            ensure!(
                unsafe {
                    SendInput(
                        inputs.len() as u32,
                        inputs.as_ptr(),
                        size_of::<INPUT>() as i32,
                    )
                } == inputs.len() as u32,
                "Windows rejected input"
            );
        }
        sleep(Duration::from_millis(350));
        pointer.hide();
        Ok(false)
    }
}
fn mouse(flags: u32, data: i32) -> INPUT {
    let mut i: INPUT = unsafe { zeroed() };
    i.r#type = INPUT_MOUSE;
    i.Anonymous.mi.dwFlags = flags;
    i.Anonymous.mi.mouseData = data as u32;
    i
}
fn keys(out: &mut Vec<INPUT>, key: u16, scan: u16, flags: u32) {
    for extra in [0, KEYEVENTF_KEYUP] {
        let mut i: INPUT = unsafe { zeroed() };
        i.r#type = INPUT_KEYBOARD;
        i.Anonymous.ki.wVk = key;
        i.Anonymous.ki.wScan = scan;
        i.Anonymous.ki.dwFlags = flags | extra;
        out.push(i)
    }
}
