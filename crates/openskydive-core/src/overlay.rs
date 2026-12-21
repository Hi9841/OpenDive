use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};

/// Click-through, topmost, non-activating live mouse cursor overlay.
/// Renders a crisp glowing reticle at the agent's current pointer/click target and
/// supports instant lock-free ON/OFF toggling from CLI, config, or live HUD.
#[derive(Clone)]
pub struct CursorOverlay {
    enabled: Arc<AtomicBool>,
    visible_on_screen: Arc<AtomicBool>,
    x: Arc<AtomicI32>,
    y: Arc<AtomicI32>,
    /// 0 = normal cyan reticle, 1 = left-click green pulse, 2 = right-click amber pulse
    pulse_kind: Arc<AtomicU8>,
    stop_flag: Arc<AtomicBool>,
}

impl CursorOverlay {
    pub fn start(initially_enabled: bool) -> Self {
        let enabled = Arc::new(AtomicBool::new(initially_enabled));
        let visible_on_screen = Arc::new(AtomicBool::new(false));
        let x = Arc::new(AtomicI32::new(-1000));
        let y = Arc::new(AtomicI32::new(-1000));
        let pulse_kind = Arc::new(AtomicU8::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        {
            let en = enabled.clone();
            let vis = visible_on_screen.clone();
            let px = x.clone();
            let py = y.clone();
            let pk = pulse_kind.clone();
            let st = stop_flag.clone();

            std::thread::Builder::new()
                .name("skydive-cursor-overlay".into())
                .spawn(move || {
                    win32_overlay_loop(en, vis, px, py, pk, st);
                })
                .ok();
        }

        Self {
            enabled,
            visible_on_screen,
            x,
            y,
            pulse_kind,
            stop_flag,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn toggle(&self) -> bool {
        let prev = self.enabled.fetch_xor(true, Ordering::SeqCst);
        !prev
    }

    pub fn move_to(&self, x: i32, y: i32) {
        self.x.store(x, Ordering::Relaxed);
        self.y.store(y, Ordering::Relaxed);
        self.pulse_kind.store(0, Ordering::Relaxed);
        self.visible_on_screen.store(true, Ordering::Relaxed);
    }

    pub fn pulse_click(&self, x: i32, y: i32, right_click: bool) {
        self.x.store(x, Ordering::Relaxed);
        self.y.store(y, Ordering::Relaxed);
        self.pulse_kind
            .store(if right_click { 2 } else { 1 }, Ordering::Relaxed);
        self.visible_on_screen.store(true, Ordering::Relaxed);
    }

    pub fn hide(&self) {
        self.visible_on_screen.store(false, Ordering::Relaxed);
    }
}

impl Drop for CursorOverlay {
    fn drop(&mut self) {
        if Arc::strong_count(&self.stop_flag) <= 2 {
            self.stop_flag.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
fn win32_overlay_loop(
    enabled: Arc<AtomicBool>,
    visible_on_screen: Arc<AtomicBool>,
    px: Arc<AtomicI32>,
    py: Arc<AtomicI32>,
    pulse_kind: Arc<AtomicU8>,
    stop_flag: Arc<AtomicBool>,
) {
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
        ULW_ALPHA, UpdateLayeredWindow, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const SIZE_PX: i32 = 44;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let class_name: Vec<u16> = "OpenSkydiveCursorOverlay\0".encode_utf16().collect();
    let hinstance = unsafe { GetModuleHandleW(null()) };

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe {
        RegisterClassExW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            -1000,
            -1000,
            SIZE_PX,
            SIZE_PX,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    let screen_dc = unsafe { GetDC(null_mut()) };
    let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = SIZE_PX;
    bmi.bmiHeader.biHeight = -SIZE_PX;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits_ptr: *mut std::ffi::c_void = null_mut();
    let dib = unsafe {
        CreateDIBSection(
            mem_dc,
            &bmi as *const BITMAPINFO,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            null_mut(),
            0,
        )
    };
    if dib.is_null() || bits_ptr.is_null() {
        unsafe {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            DestroyWindow(hwnd);
        }
        return;
    }
    unsafe {
        SelectObject(mem_dc, dib);
    }

    let draw_reticle = |bits: *mut u8, kind: u8| {
        let len = (SIZE_PX * SIZE_PX * 4) as usize;
        let buf = unsafe { std::slice::from_raw_parts_mut(bits, len) };
        let (r, g, b) = match kind {
            1 => (34u8, 197u8, 94u8),  // green left click
            2 => (245u8, 158u8, 11u8), // amber right click
            _ => (56u8, 189u8, 248u8), // cyan move
        };
        let outer = if kind == 0 { 16.0f32 } else { 20.0f32 };
        let inner = outer - 3.2;
        let c = (SIZE_PX as f32) * 0.5 - 0.5;
        for py_i in 0..SIZE_PX {
            for px_i in 0..SIZE_PX {
                let dx = px_i as f32 - c;
                let dy = py_i as f32 - c;
                let dist = (dx * dx + dy * dy).sqrt();
                let alpha = if dist <= 4.0 {
                    240u8
                } else if dist >= inner && dist <= outer {
                    220u8
                } else if dist <= outer + 2.0 {
                    55u8
                } else {
                    0u8
                };
                let off = ((py_i * SIZE_PX + px_i) * 4) as usize;
                // Premultiplied BGRA
                let a = alpha as u16;
                buf[off] = ((b as u16 * a) / 255) as u8;
                buf[off + 1] = ((g as u16 * a) / 255) as u8;
                buf[off + 2] = ((r as u16 * a) / 255) as u8;
                buf[off + 3] = alpha;
            }
        }
    };

    let mut shown = false;
    let mut last_x = i32::MIN;
    let mut last_y = i32::MIN;
    let mut last_kind = 255u8;
    let mut pulse_started: Option<Instant> = None;

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while !stop_flag.load(Ordering::Relaxed) {
        unsafe {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let want_visible =
            enabled.load(Ordering::Relaxed) && visible_on_screen.load(Ordering::Relaxed);
        if !want_visible {
            if shown {
                unsafe {
                    ShowWindow(hwnd, SW_HIDE);
                }
                shown = false;
            }
            std::thread::sleep(Duration::from_millis(8));
            continue;
        }

        let mut cur_kind = pulse_kind.load(Ordering::Relaxed);
        if cur_kind != 0 {
            let start = pulse_started.get_or_insert_with(Instant::now);
            if start.elapsed() > Duration::from_millis(160) {
                pulse_kind.store(0, Ordering::Relaxed);
                pulse_started = None;
                cur_kind = 0;
            }
        } else {
            pulse_started = None;
        }

        let cx = px.load(Ordering::Relaxed);
        let cy = py.load(Ordering::Relaxed);

        if cur_kind != last_kind || cx != last_x || cy != last_y || !shown {
            if cur_kind != last_kind || !shown {
                draw_reticle(bits_ptr as *mut u8, cur_kind);
                last_kind = cur_kind;
            }
            let dst_pt = POINT {
                x: cx - SIZE_PX / 2,
                y: cy - SIZE_PX / 2,
            };
            let size = SIZE {
                cx: SIZE_PX,
                cy: SIZE_PX,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            unsafe {
                if !shown {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    shown = true;
                }
                UpdateLayeredWindow(
                    hwnd,
                    screen_dc,
                    &dst_pt,
                    &size,
                    mem_dc,
                    &src_pt,
                    0,
                    &blend,
                    ULW_ALPHA,
                );
            }
            last_x = cx;
            last_y = cy;
        }

        std::thread::sleep(Duration::from_millis(8));
    }

    unsafe {
        DeleteObject(dib);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        DestroyWindow(hwnd);
    }
}
