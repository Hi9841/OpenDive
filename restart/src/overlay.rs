use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};

/// Click-through, topmost, non-activating live mouse cursor overlay.
#[derive(Clone)]
pub struct CursorOverlay {
    visible_on_screen: Arc<AtomicBool>,
    x: Arc<AtomicI32>,
    y: Arc<AtomicI32>,
    /// 0 = normal cyan reticle, 1 = left-click green pulse, 2 = right-click amber pulse
    pulse_kind: Arc<AtomicU8>,
    stop_flag: Arc<AtomicBool>,
}

impl CursorOverlay {
    pub fn start(initially_enabled: bool) -> Self {
        let visible_on_screen = Arc::new(AtomicBool::new(false));
        let x = Arc::new(AtomicI32::new(-1000));
        let y = Arc::new(AtomicI32::new(-1000));
        let pulse_kind = Arc::new(AtomicU8::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        {
            let vis = visible_on_screen.clone();
            let px = x.clone();
            let py = y.clone();
            let pk = pulse_kind.clone();
            let st = stop_flag.clone();

            std::thread::Builder::new()
                .name("opendive-cursor-overlay".into())
                .spawn(move || {
                    win32_overlay_loop(initially_enabled, vis, px, py, pk, st);
                })
                .ok();
        }

        Self {
            visible_on_screen,
            x,
            y,
            pulse_kind,
            stop_flag,
        }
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
    enabled: bool,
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

    const SIZE_PX: i32 = 64;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let class_name: Vec<u16> = "OpenDiveCursorOverlay\0".encode_utf16().collect();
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
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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

    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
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

    let draw_pointer = |bits: *mut u8, kind: u8| {
        let len = (SIZE_PX * SIZE_PX * 4) as usize;
        let buf = unsafe { std::slice::from_raw_parts_mut(bits, len) };
        // The hotspot is the arrow tip. Coordinates are physical screen pixels.
        let polygon = [
            (0., 0.),
            (21., 12.),
            (12., 14.),
            (17., 23.),
            (12., 26.),
            (7., 16.),
            (1., 22.),
        ];
        for py_i in 0..SIZE_PX {
            for px_i in 0..SIZE_PX {
                let x = (px_i - SIZE_PX / 2) as f32;
                let y = (py_i - SIZE_PX / 2) as f32;
                let mut inside = false;
                let mut distance = f32::MAX;
                let mut prev = polygon[polygon.len() - 1];
                for &(u, v) in &polygon {
                    let (dx, dy) = (u - prev.0, v - prev.1);
                    if (v > y) != (prev.1 > y) && x < u + (y - v) * dx / dy {
                        inside = !inside;
                    }
                    let t = (((x - prev.0) * dx + (y - prev.1) * dy) / (dx * dx + dy * dy))
                        .clamp(0., 1.);
                    distance = distance.min((x - prev.0 - t * dx).hypot(y - prev.1 - t * dy));
                    prev = (u, v);
                }
                let (r, g, b, alpha): (u8, u8, u8, u8) = if inside {
                    if kind == 0 {
                        (39, 221, 199, 255)
                    } else {
                        (251, 251, 255, 255)
                    }
                } else if distance < 1.6 {
                    (9, 34, 55, 255)
                } else if distance < 2.5 {
                    (255, 255, 255, 205)
                } else if kind != 0 && (x.hypot(y) - 15.).abs() < 1.5 {
                    (34, 225, 209, 230)
                } else if distance < 5. {
                    (6, 19, 35, ((5. - distance) * 29.) as u8)
                } else {
                    (0, 0, 0, 0)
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

        let want_visible = enabled && visible_on_screen.load(Ordering::Relaxed);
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
                draw_pointer(bits_ptr as *mut u8, cur_kind);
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
                    hwnd, screen_dc, &dst_pt, &size, mem_dc, &src_pt, 0, &blend, ULW_ALPHA,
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
