#[cfg(windows)]
mod windows_real_desktop_tests {
    use openskydive_core::CursorOverlay;
    use openskydive_core::capture::{FramePipeline, NativeScreenCapturer, ScreenCapturer};
    use openskydive_core::config::PrivacyConfig;
    use openskydive_core::input::HumanInterruptWatchdog;
    use openskydive_core::zdr::{PrivacyShield, ZdrAuditLedger, enumerate_visible_windows};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Pure Rust/Win32 sensitive window painted solid magenta (RGB 255, 0, 255) — zero Python.
    struct Win32TestWindow {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Win32TestWindow {
        fn spawn(title: &str) -> Self {
            use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
            use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
                PeekMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
                WNDCLASSEXW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
            };

            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = stop.clone();
            let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let ready = Arc::new(AtomicBool::new(false));
            let ready_c = ready.clone();

            let thread = std::thread::spawn(move || unsafe {
                unsafe extern "system" fn wnd_proc(
                    hwnd: HWND,
                    msg: u32,
                    wparam: WPARAM,
                    lparam: LPARAM,
                ) -> LRESULT {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }

                let cls: Vec<u16> = "OpenSkydiveZdrTestWin\0".encode_utf16().collect();
                let hinst = GetModuleHandleW(null());
                // BGR 0x00FF00FF = RGB(255, 0, 255) magenta
                let brush = CreateSolidBrush(0x00FF00FF);
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: 0,
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinst,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: brush,
                    lpszMenuName: null(),
                    lpszClassName: cls.as_ptr(),
                    hIconSm: null_mut(),
                };
                RegisterClassExW(&wc);

                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST,
                    cls.as_ptr(),
                    title_w.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    140,
                    140,
                    360,
                    240,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null_mut(),
                );
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                ready_c.store(true, Ordering::SeqCst);

                let mut msg: MSG = std::mem::zeroed();
                while !stop_c.load(Ordering::Relaxed) {
                    while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                DestroyWindow(hwnd);
            });

            while !ready.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Win32TestWindow {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    #[test]
    fn real_native_window_redaction_destroys_magenta_pixels_before_jpeg() {
        let _win = Win32TestWindow::spawn("InPrivate - OpenSkydive Secret Vault 2FA");

        let shield = PrivacyShield::from_config(&PrivacyConfig::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found_rect = None;

        while Instant::now() < deadline {
            let windows = enumerate_visible_windows();
            let masks = shield.compute_masks(&windows);
            if let Some(m) = masks
                .into_iter()
                .find(|m| m.reason.contains("inprivate") || m.reason.contains("vault"))
            {
                found_rect = Some(m.rect);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let rect = found_rect.expect("real sensitive Win32 window must be detected by EnumWindows");

        let ledger = ZdrAuditLedger::new();
        let mut capturer = NativeScreenCapturer::new().expect("NativeScreenCapturer init");
        let (sw, sh) = capturer.screen_size();
        let cfg = openskydive_core::config::CaptureConfig::default();
        let mut pipeline = FramePipeline::new(cfg, true, shield, ledger.clone());

        let frame = pipeline
            .capture_and_encode(&mut capturer, true)
            .expect("capture_and_encode");

        assert!(frame.redacted_regions >= 1);
        assert_eq!(&frame.jpeg.as_slice()[0..2], &[0xFF, 0xD8]);

        let mut raw = capturer.capture_rgba(true, Some(ledger.clone())).unwrap();
        let shield2 = PrivacyShield::from_config(&PrivacyConfig::default());
        let masks2 = shield2.scan_os_masks();
        let applied = shield2.redact_rgba_in_place(
            raw.rgba.as_mut_slice(),
            sw,
            sh,
            &masks2,
            Some(&ledger),
        );
        assert!(applied >= 1);

        let sample_x = (rect.x.max(0) as u32 + rect.width / 2).min(sw - 1) as usize;
        let sample_y = (rect.y.max(0) as u32 + rect.height / 2).min(sh - 1) as usize;
        let off = (sample_y * sw as usize + sample_x) * 4;
        let px = &raw.rgba.as_slice()[off..off + 4];
        assert_eq!(
            px,
            &[15, 18, 26, 255],
            "center of real sensitive window must be redacted to dark slate"
        );
        assert_eq!(ledger.snapshot().disk_writes_performed, 0);
    }

    #[test]
    fn cursor_overlay_and_human_interrupt_watchdog_toggle_cleanly() {
        let overlay = CursorOverlay::start(true);
        assert!(overlay.is_enabled());
        overlay.move_to(300, 300);
        overlay.pulse_click(320, 320, false);
        assert!(!overlay.toggle());
        assert!(!overlay.is_enabled());
        overlay.set_enabled(true);
        assert!(overlay.is_enabled());
        overlay.hide();

        let wd = HumanInterruptWatchdog::start(18, 450);
        assert!(!wd.is_aborted());
        wd.trigger_manual_stop();
        assert!(wd.is_aborted());
        assert!(wd.reason().is_some());
        wd.reset();
        assert!(!wd.is_aborted());
        assert!(wd.reason().is_none());
    }
}
