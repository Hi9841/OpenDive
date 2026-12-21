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
static LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn level(value: f32) {
    LEVEL.store(
        (value * 12.).min(1.).to_bits(),
        std::sync::atomic::Ordering::Relaxed,
    )
}
pub fn listening() {
    level(0.);
    show("Listening", "", 0)
}
pub fn start() -> Result<Pill> {
    let (tx, rx) = mpsc::channel();
    let (ok, ready) = mpsc::sync_channel(1);
    ensure!(TX.set(tx).is_ok(), "Voice overlay already running");
    std::thread::Builder::new()
        .name("opendive-indicator".into())
        .spawn(move || unsafe { render(rx, ok) })?;
    ensure!(ready.recv()?, "Could not start the OpenDive indicator");
    Ok(Pill)
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
unsafe fn render(rx: mpsc::Receiver<Event>, ready: mpsc::SyncSender<bool>) {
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
        let caption = font(-14, 600);
        let old_font = SelectObject(dc, bold);
        SetBkMode(dc, TRANSPARENT as i32);
        let mut msg: MSG = std::mem::zeroed();
        let start = Instant::now();
        let mut expiry = start;
        let mut width = 108f32;
        let mut strength = 0f32;
        let mut shown = false;
        let mut height = 84f32;
        let mut title = String::new();
        let mut body = String::new();
        let mut first = true;
        let mut area: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0);
        loop {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            if first {
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = ready.send(true);
                first = false;
            }
            match rx.recv_timeout(Duration::from_millis(if shown { 16 } else { 250 })) {
                Ok(Event::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Event::Status(t, b, secs)) => {
                    title = t;
                    body = b;
                    expiry = Instant::now() + Duration::from_secs(secs);
                }
                _ => {}
            }
            let listening = title == "Listening";
            if !listening && Instant::now() >= expiry {
                if shown {
                    ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                    title.clear();
                    body.clear();
                    width = 108.;
                    height = 84.;
                }
                continue;
            }
            let busy = title == "Reading screen";
            let compact = listening || busy;
            let long = body.chars().count() > 43;
            let (tw, th) = if compact {
                (112., 84.)
            } else if long {
                (482., 126.)
            } else {
                (364., 72.)
            };
            width += (tw - width) * 0.32;
            height += (th - height) * 0.32;
            let w = width.round() as i32;
            let h = height.round() as i32;
            let t = start.elapsed().as_secs_f32();
            let input = f32::from_bits(LEVEL.load(std::sync::atomic::Ordering::Relaxed));
            strength += (input - strength) * if input > strength { 0.6 } else { 0.14 };
            pixels.fill(0);
            let offset = if compact { h - 32 } else { 0 };
            let box_h = h - offset;
            let r = (box_h / 2 - 2).min(22);
            for y in 0..box_h {
                for x in 0..w {
                    let dx = (r + 2 - x).max(x - (w - r - 3)).max(0);
                    let dy = (r + 2 - y).max(y - (box_h - r - 3)).max(0);
                    let dist = ((dx * dx + dy * dy) as f32).sqrt() - r as f32;
                    if dist >= 0.5 {
                        continue;
                    }
                    let a = (0.5 - dist).min(1.);
                    let rim = (dist + 1.4).clamp(0., 1.) * 69.;
                    let base = 16. + 10. * (1. - y as f32 / h as f32) + rim;
                    let color = |v: f32| ((base + v) * a) as u32;
                    pixels[(500 * (y + offset) + x) as usize] =
                        ((a * 255.) as u32) << 24 | color(0.) << 16 | color(1.) << 8 | color(6.);
                }
            }
            if compact {
                // A rippling lens with an inset dive mark. All colors are premultiplied.
                let cy = 26.0 + 1.2 * (t * 2.7).sin();
                let radius = 19.0 + strength * 2.0;
                for y in 0..offset {
                    for x in w / 2 - 28..w / 2 + 28 {
                        let dx = (x - w / 2) as f32;
                        let dy = y as f32 - cy;
                        let theta = dy.atan2(dx);
                        let d = dx.hypot(dy)
                            - radius
                            - 1.45 * (3. * theta + t * 2.).cos()
                            - 0.7 * (5. * theta - t * 2.8).sin();
                        let glass = (0.6 - d).clamp(0., 1.);
                        let a = glass + (1. - glass) * 0.25 * (1. - d / 6.).clamp(0., 1.);
                        let rim = (d + 2.).clamp(0., 1.);
                        let shine =
                            (1. - (dx + 6.).hypot(dy + 10.) / 18.).max(0.) * 0.55 + rim * 0.45;
                        let mix = ((dy + dx * 0.5 + 19.) / 38.).clamp(0., 1.);
                        let base = if busy {
                            [115. + 35. * mix, 175. - 66. * mix, 255.]
                        } else {
                            [38. + 5. * mix, 223. - 88. * mix, 185. + 65. * mix]
                        };
                        let dist = (dy + 1. - (8.5 - dx.abs().min(8.5)) * 0.64)
                            .hypot((dx.abs() - 8.5).max(0.));
                        let mark = (2.7 - dist).clamp(0., 1.);
                        let channel = |i: usize| {
                            let c = base[i] + (255. - base[i]) * shine;
                            ((c * (1. - mark) + [7., 35., 56.][i] * mark) * glass) as u32
                        };
                        pixels[(500 * y + x) as usize] = ((a * 255.) as u32) << 24
                            | channel(0) << 16
                            | channel(1) << 8
                            | channel(2);
                    }
                }
                let label = wide(if busy { "Working" } else { "Listening" });
                let mut rect = RECT {
                    left: w / 2 - 41,
                    right: w / 2 + 20,
                    top: offset + 4,
                    bottom: h - 4,
                };
                SelectObject(dc, caption);
                SetTextColor(dc, 0xfffaf7);
                DrawTextW(
                    dc,
                    label.as_ptr(),
                    label.len() as i32,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                GdiFlush();
                for y in offset + 6..h - 6 {
                    for x in w / 2 - 41..w / 2 + 20 {
                        pixels[(y * 500 + x) as usize] |= 0xff000000;
                    }
                }
                for i in 0..5 {
                    let phase = i as f32 * 1.1;
                    let wave = 0.5 + 0.5 * (t * if busy { 6. } else { 4. } - phase).sin();
                    let height = (1. + wave * if busy { 4. } else { 1.5 + strength * 5. }) as i32;
                    let x = w / 2 + 25 + i * 4;
                    for y in -height..=height {
                        let p = ((h - 16 + y) * 500 + x) as usize;
                        pixels[p..p + 2].fill(if busy { 0xffacbdff } else { 0xff74efd0 });
                    }
                }
            } else if w > 190 {
                let draw = |s: &str, top, bottom, font, color, flags| {
                    let text = wide(s);
                    let mut rect = RECT {
                        left: 22,
                        top,
                        right: w - 22,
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
                draw(&title, 13, 34, bold, 0xeffa96, DT_SINGLELINE);
                draw(&body, 37, h - 9, normal, 0xfff8f4, DT_WORDBREAK);
                GdiFlush();
                for y in 11..h - 8 {
                    for x in 21..w - 20 {
                        pixels[(y * 500 + x) as usize] |= 0xff000000;
                    }
                }
            }
            let pos = POINT {
                x: (area.left + area.right - w) / 2,
                y: area.top + 16,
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
            if !shown && ok != 0 {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                shown = true;
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old);
        DeleteObject(caption);
        DeleteObject(normal);
        DeleteObject(bold);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        DestroyWindow(hwnd);
    }
}
