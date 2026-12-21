//! A non-activating, click-through voice indicator. The window thread owns all GDI objects.
use anyhow::{Result, ensure};
use std::{
    ptr::{null, null_mut},
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};
static TX: OnceLock<mpsc::Sender<Event>> = OnceLock::new();
enum Event {
    Status(String, String, u64),
    Quit,
}
pub struct Pill;
impl Drop for Pill {
    fn drop(&mut self) {
        if let Some(tx) = TX.get() {
            let _ = tx.send(Event::Quit);
        }
    }
}
pub fn show(title: &str, body: &str, seconds: u64) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Event::Status(title.into(), body.into(), seconds));
    }
}
pub fn idle() {
    show("", "", 0)
}
pub fn start(hint: String) -> Result<Pill> {
    let (tx, rx) = mpsc::channel();
    let (ok, ready) = mpsc::sync_channel(1);
    ensure!(TX.set(tx).is_ok(), "Voice overlay already running");
    std::thread::Builder::new()
        .name("opendive-indicator".into())
        .spawn(move || unsafe { render(rx, ok, hint) })?;
    ensure!(ready.recv()?, "Could not start the OpenDive indicator");
    Ok(Pill)
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
unsafe fn render(rx: mpsc::Receiver<Event>, ready: mpsc::SyncSender<bool>, hint: String) {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            windows_sys::core::w!("STATIC"),
            windows_sys::core::w!("OpenDive Voice"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = 500;
        info.bmiHeader.biHeight = -132;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut ptr = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut ptr, null_mut(), 0);
        if ptr.is_null() {
            let _ = ready.send(false);
            DeleteDC(dc);
            ReleaseDC(null_mut(), screen);
            DestroyWindow(hwnd);
            return;
        }
        let old = SelectObject(dc, bitmap);
        let pixels = std::slice::from_raw_parts_mut(ptr as *mut u32, 500 * 132);
        let font = |size, weight| {
            CreateFontW(
                size,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                4,
                0,
                windows_sys::core::w!("Segoe UI"),
            )
        };
        let bold = font(-17, 600);
        let normal = font(-15, 400);
        let old_font = SelectObject(dc, bold);
        SetBkMode(dc, TRANSPARENT as i32);
        let mut msg: MSG = std::mem::zeroed();
        let start = Instant::now();
        let mut expiry = start;
        let mut width = 220f32;
        let mut height = 56f32;
        let mut title = String::new();
        let mut body = String::new();
        let mut first = true;
        let mut area: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0);
        loop {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            match rx.recv_timeout(Duration::from_millis(
                if expiry > Instant::now() || width > 221. {
                    16
                } else {
                    66
                },
            )) {
                Ok(Event::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Event::Status(t, b, secs)) => {
                    title = t;
                    body = b;
                    expiry = Instant::now() + Duration::from_secs(secs)
                }
                _ => {}
            }
            let active = Instant::now() < expiry;
            let long = active && body.chars().count() > 44;
            let tw = if long {
                488.
            } else if active {
                370.
            } else {
                220.
            };
            let th = if long {
                124.
            } else if active {
                70.
            } else {
                56.
            };
            width += (tw - width) * 0.28;
            height += (th - height) * 0.28;
            let w = width.round() as i32;
            let h = height.round() as i32;
            let t = start.elapsed().as_secs_f32();
            pixels.fill(0);
            let r = (h / 2).min(28);
            for y in 0..h {
                for x in 0..w {
                    let dx = (r - x).max(x - (w - r - 1)).max(0);
                    let dy = (r - y).max(y - (h - r - 1)).max(0);
                    let d = ((dx * dx + dy * dy) as f32).sqrt();
                    let alpha = (r as f32 + 0.5 - d).clamp(0., 1.);
                    let edge = if d > r as f32 - 1. || x == 0 || x == w - 1 || y == 0 || y == h - 1
                    {
                        34
                    } else {
                        0
                    };
                    let v = 19 + 9 * (h - y) / h + edge;
                    let c = |n: i32| (n as f32 * alpha) as u32;
                    let color = (c(v) << 16) | (c(v + 2) << 8) | c(v + 8);
                    pixels[(500 * y + x) as usize] = ((alpha * 255.) as u32) << 24 | color;
                }
            }
            // Soft blue sphere with a moving cyan highlight and five white audio bars.
            for y in -18i32..=18 {
                for x in -18i32..=18 {
                    let d = ((x * x + y * y) as f32).sqrt();
                    if d > 18. {
                        continue;
                    }
                    let glow = (1.
                        - (((x as f32 + 6. * t.sin()).powi(2) + (y as f32 + 9.).powi(2)).sqrt()
                            / 26.))
                        .max(0.);
                    let bar = (x + 8) % 4 <= 1
                        && (-8..=9).contains(&x)
                        && y.abs()
                            <= if active {
                                3 + (6. * (t * 6. + (x / 4) as f32).sin().abs()) as i32
                            } else {
                                2 + (4 - x.abs() / 2)
                            };
                    let rgb = if bar {
                        0xffffff
                    } else {
                        ((57 + (60. * glow) as u32) << 16)
                            | ((91 + (146. * glow) as u32) << 8)
                            | 250
                    };
                    pixels[((y + h / 2) * 500 + 29 + x) as usize] = 0xff000000 | rgb;
                }
            }
            let label = if active { &title } else { "OpenDive" };
            let detail = if active { &body } else { &hint };
            let draw = |s: &str, top, bottom, font, color, flags| {
                let text = wide(s);
                let mut rect = RECT {
                    left: 58,
                    top,
                    right: w - 17,
                    bottom,
                };
                SelectObject(dc, font);
                SetTextColor(dc, color);
                DrawTextW(
                    dc,
                    text.as_ptr(),
                    text.len() as i32,
                    &mut rect,
                    flags | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            };
            draw(
                label,
                if long { 13 } else { h / 2 - 21 },
                h / 2 + 1,
                bold,
                0xffffff,
                DT_SINGLELINE,
            );
            draw(
                detail,
                if long { 38 } else { h / 2 + 1 },
                h - 5,
                normal,
                0xe4d6ca,
                if long { DT_WORDBREAK } else { DT_SINGLELINE },
            );
            GdiFlush();
            // GDI clears alpha on glyphs. Restore it inside the text rectangle only.
            for y in 4..h - 4 {
                for x in 57..w - 16 {
                    let pixel = &mut pixels[(500 * y + x) as usize];
                    if *pixel != 0 {
                        *pixel |= 0xff000000;
                    }
                }
            }
            let pos = POINT {
                x: (area.left + area.right - w) / 2,
                y: area.bottom - h - 24,
            };
            let size = SIZE { cx: w, cy: h };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let ok = UpdateLayeredWindow(
                hwnd,
                screen,
                &pos,
                &size,
                dc,
                &POINT { x: 0, y: 0 },
                0,
                &blend,
                ULW_ALPHA,
            );
            if first {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = ready.send(ok != 0);
                first = false;
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old);
        DeleteObject(normal);
        DeleteObject(bold);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        DestroyWindow(hwnd);
    }
}
