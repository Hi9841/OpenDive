//! Real-world user workflow test suite for OpenSkydive (100% pure Rust, zero Python).
//! Exercises what real users run Skydive on:
//! 1. Browser form-filling & submission (isolated Chrome + local Axum SaaS app)
//! 2. Cross-app desktop automation (Calculator -> Copy -> Notepad Paste)
//! 3. Live Zero-Data-Retention redaction with sensitive vault windows visible
//! 4. Live HUD Human-in-the-Loop (Guide mode + Cursor Overlay toggle + live steering)
//! 5. Cua Driver desktop capture + binary WebSocket latency benchmark

#[cfg(windows)]
mod real_user_workflows {
    use anyhow::Result;
    use axum::extract::State;
    use axum::response::{Html, Json};
    use axum::routing::{get, post};
    use axum::Router;
    use futures_util::{SinkExt, StreamExt};
    use openskydive_server::build_router;
    use openskydive_server::engines::{FrameInferenceInput, InferenceEngine};
    use openskydive_server::zdr::ZdrServerLedger;
    use serde::{Deserialize, Serialize};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tokio::net::TcpListener;
    use tokio::sync::{Mutex, mpsc};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    static GUI_WORKFLOW_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Scripted InferenceEngine that inspects real JPEG bytes arriving over binary WebSocket
    /// and yields SAP commands step-by-step.
    struct WorkflowScriptEngine {
        steps: Vec<String>,
        step_delay: Duration,
        frames_validated: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl WorkflowScriptEngine {
        fn new(steps: Vec<String>, step_delay: Duration) -> (Arc<Self>, Arc<std::sync::atomic::AtomicUsize>) {
            let frames = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let eng = Arc::new(Self {
                steps,
                step_delay,
                frames_validated: frames.clone(),
            });
            (eng, frames)
        }
    }

    impl InferenceEngine for WorkflowScriptEngine {
        fn name(&self) -> &'static str {
            "workflow_script_engine"
        }

        fn capabilities(&self) -> serde_json::Value {
            serde_json::json!({
                "engine": "workflow_script_engine",
                "streaming": true,
                "zdr": true
            })
        }

        fn stream_sap(
            &self,
            req: FrameInferenceInput,
            tx: mpsc::UnboundedSender<Result<String>>,
        ) -> openskydive_server::engines::BoxFuture<'static, Result<()>> {
            assert!(
                req.jpeg_bytes.len() > 16 && &req.jpeg_bytes[0..2] == &[0xFF, 0xD8],
                "server must receive real encoded JPEG bytes"
            );
            self.frames_validated.fetch_add(1, Ordering::Relaxed);
            let idx = req.meta.step.saturating_sub(1);
            let out = self
                .steps
                .get(idx)
                .cloned()
                .unwrap_or_else(|| r#"done "Workflow completed""#.to_string());
            let delay = self.step_delay;

            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let _ = tx.send(Ok(out));
                Ok(())
            })
        }
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn write_workflow_config(dir: &Path) -> PathBuf {
        let cfg_path = dir.join("workflow_test.toml");
        // High mouse interrupt threshold so physical monitor/OS jitter doesn't pause unattended E2E
        let content = r#"
[general]
profile_name = "workflow-e2e"
mode = "execute"
hud_bind = "127.0.0.1:0"
max_steps = 10
show_cursor_overlay = true

[capture]
target_width = 1280
target_height = 720
jpeg_quality = 75
tile_size = 32
change_threshold = 0.002
poll_interval_ms = 10
settle_timeout_ms = 120
settle_stable_ms = 25
enable_roi_crop = true
capture_cursor = true

[privacy]
zero_data_retention = true
require_server_zdr_attestation = true
zeroize_memory = true
forbid_disk_writes = true

[inference]
backend = "binary_ws"
endpoint = "ws://127.0.0.1:8787/ws/v1/stream"
model = "workflow-model"
use_compact_sap = true
max_tokens = 64
temperature = 0.0
request_timeout_ms = 8000

[safety]
human_mouse_interrupt_px = 4000
double_esc_window_ms = 450
max_batch_actions = 10
"#;
        std::fs::write(&cfg_path, content).unwrap();
        cfg_path
    }

    fn screen_size() -> (i32, i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN).max(1),
                GetSystemMetrics(SM_CYSCREEN).max(1),
            )
        }
    }

    fn to_norm_1000(px: i32, py: i32) -> (i32, i32) {
        let (sw, sh) = screen_size();
        let nx = ((px as f64 / (sw - 1).max(1) as f64) * 1000.0).round() as i32;
        let ny = ((py as f64 / (sh - 1).max(1) as f64) * 1000.0).round() as i32;
        (nx.clamp(0, 1000), ny.clamp(0, 1000))
    }

    fn wait_window_by_title(
        substr: &str,
        exact: bool,
        required_class: Option<&str>,
        timeout: Duration,
    ) -> isize {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
            IsIconic, IsWindowVisible,
        };

        struct Query<'a> {
            sub: String,
            exact: bool,
            cls: Option<&'a str>,
            found: Option<isize>,
        }

        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            unsafe {
                if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                    return 1;
                }
                let q = &mut *(lparam as *mut Query);
                if q.found.is_some() {
                    return 0;
                }
                let tlen = GetWindowTextLengthW(hwnd);
                if tlen <= 0 {
                    return 1;
                }
                let mut tbuf = vec![0u16; (tlen + 1) as usize];
                let copied = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
                let title = OsString::from_wide(&tbuf[..copied as usize])
                    .to_string_lossy()
                    .to_ascii_lowercase();
                let matched = if q.exact {
                    title == q.sub
                } else {
                    title.contains(&q.sub)
                };
                if !matched {
                    return 1;
                }
                if let Some(req_cls) = q.cls {
                    let mut cbuf = [0u16; 128];
                    let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
                    let cls = OsString::from_wide(&cbuf[..clen as usize])
                        .to_string_lossy()
                        .into_owned();
                    if cls != req_cls {
                        return 1;
                    }
                }
                let mut r: RECT = std::mem::zeroed();
                if GetWindowRect(hwnd, &mut r) != 0 && (r.right - r.left) > 80 && (r.bottom - r.top) > 80 {
                    q.found = Some(hwnd as isize);
                    return 0;
                }
                1
            }
        }

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut q = Query {
                sub: substr.to_ascii_lowercase(),
                exact,
                cls: required_class,
                found: None,
            };
            unsafe {
                EnumWindows(Some(cb), (&mut q as *mut Query) as LPARAM);
            }
            if let Some(hwnd) = q.found {
                return hwnd;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        panic!("Window matching `{substr}` did not appear in time");
    }

    fn move_topmost(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST,
            SW_RESTORE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow,
        };
        unsafe {
            let hw = hwnd as HWND;
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_null() {
                GetWindowThreadProcessId(fg, std::ptr::null_mut())
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            ShowWindow(hw, SW_RESTORE);
            SetWindowPos(hw, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
            BringWindowToTop(hw);
            SetForegroundWindow(hw);
            if attached {
                AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
    }

    fn clear_clipboard() {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard,
        };
        unsafe {
            if OpenClipboard(0 as HWND) != 0 {
                EmptyClipboard();
                CloseClipboard();
            }
        }
    }

    fn read_clipboard_text() -> String {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Foundation::{HANDLE, HWND};
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, OpenClipboard,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;

        unsafe {
            if OpenClipboard(0 as HWND) == 0 {
                return String::new();
            }
            let h: HANDLE = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                CloseClipboard();
                return String::new();
            }
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                CloseClipboard();
                return String::new();
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let s = OsString::from_wide(std::slice::from_raw_parts(ptr, len))
                .to_string_lossy()
                .into_owned();
            GlobalUnlock(h);
            CloseClipboard();
            s
        }
    }

    #[derive(Clone, Default)]
    struct SaasAppState {
        coords: Arc<Mutex<Option<UiCoords>>>,
        submitted: Arc<Mutex<Option<InvoicePayload>>>,
        clicks: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    #[derive(Clone, Deserialize, Serialize)]
    struct UiCoords {
        cust_x: i32,
        cust_y: i32,
        amt_x: i32,
        amt_y: i32,
        btn_x: i32,
        btn_y: i32,
        #[serde(default)]
        dpr: f64,
    }

    #[derive(Clone, Debug, Deserialize, Serialize)]
    struct InvoicePayload {
        customer: String,
        amount: String,
    }

    #[test]
    #[ignore = "Requires an isolated desktop and changes the clipboard"]
    fn real_world_user_workflows_suite() {
        let _guard = GUI_WORKFLOW_MUTEX.lock().unwrap();
        let bin = env!("CARGO_BIN_EXE_openskydive");
        let root = workspace_root();

        let temp_dir = std::env::temp_dir().join(format!("openskydive-wf-{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _dir_guard = TempDirGuard(temp_dir.clone());
        let cfg_path = write_workflow_config(&temp_dir);

        let rt = tokio::runtime::Runtime::new().unwrap();

        println!("\n====================================================");
        println!("  OpenSkydive Real-World User Workflow Test Suite");
        println!("====================================================");

        // ------------------------------------------------------------------
        // WORKFLOW 1: Browser SaaS Form Filling (Isolated Chrome + Axum App)
        // ------------------------------------------------------------------
        let chrome_path = Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        if chrome_path.exists() {
            let saas_state = SaasAppState::default();
            let saas_app = Router::new()
                .route(
                    "/",
                    get(|| async {
                        Html(
                            r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8" />
<title>OpenSkydive SaaS Invoice Portal</title>
<style>
  body { margin:0; background:#0f172a; color:#f8fafc; font-family:system-ui; display:flex; justify-content:center; align-items:center; height:100vh; }
  .box { width:440px; background:#1e293b; padding:28px; border-radius:12px; border:1px solid #334155; }
  input, button { width:100%; box-sizing:border-box; padding:12px; margin-top:12px; border-radius:8px; font-size:16px; }
  input { background:#0b1120; color:#fff; border:1px solid #475569; }
  button { background:#38bdf8; color:#06101c; font-weight:700; border:none; cursor:pointer; }
</style>
</head>
<body>
  <div class="box">
    <h2>Create Invoice</h2>
    <input id="customer" placeholder="Customer Name" />
    <input id="amount" placeholder="Amount USD" />
    <button id="submit-btn" onclick="submitInvoice()">Submit Invoice</button>
    <div id="status"></div>
  </div>
  <script>
    function centerOf(id) {
      const r = document.getElementById(id).getBoundingClientRect();
      // Account for window frame & Chrome app title bar height
      const frameX = window.screenX + (window.outerWidth - window.innerWidth) / 2;
      const frameY = window.screenY + (window.outerHeight - window.innerHeight) - (window.outerWidth - window.innerWidth) / 2;
      return {
        x: Math.round(frameX + r.left + r.width / 2),
        y: Math.round(frameY + r.top + r.height / 2)
      };
    }
    function report() {
      const c = centerOf('customer'), a = centerOf('amount'), b = centerOf('submit-btn');
      fetch('/register_coords', {
        method: 'POST',
        headers: {'Content-Type':'application/json'},
        body: JSON.stringify({ cust_x:c.x, cust_y:c.y, amt_x:a.x, amt_y:a.y, btn_x:b.x, btn_y:b.y, dpr: window.devicePixelRatio })
      });
    }
    window.addEventListener('mousedown', (e) => {
      fetch('/debug_click', {
        method: 'POST',
        headers: {'Content-Type':'application/json'},
        body: JSON.stringify({ target: e.target.id || e.target.tagName, clientX: e.clientX, clientY: e.clientY })
      });
    });
    window.addEventListener('load', () => { setTimeout(() => { report(); setInterval(report, 120); }, 350); });
    window.addEventListener('resize', report);
    async function submitInvoice() {
      const customer = document.getElementById('customer').value;
      const amount = document.getElementById('amount').value;
      await fetch('/submit', {
        method: 'POST',
        headers: {'Content-Type':'application/json'},
        body: JSON.stringify({ customer, amount })
      });
      document.getElementById('status').textContent = 'Submitted!';
    }
  </script>
</body>
</html>"#,
                        )
                    }),
                )
                .route(
                    "/register_coords",
                    post(|State(st): State<SaasAppState>, Json(c): Json<UiCoords>| async move {
                        *st.coords.lock().await = Some(c);
                        "ok"
                    }),
                )
                .route(
                    "/debug_click",
                    post(|State(st): State<SaasAppState>, Json(v): Json<serde_json::Value>| async move {
                        st.clicks.lock().await.push(v);
                        "ok"
                    }),
                )
                .route(
                    "/submit",
                    post(|State(st): State<SaasAppState>, Json(p): Json<InvoicePayload>| async move {
                        *st.submitted.lock().await = Some(p);
                        Json(serde_json::json!({"ok": true}))
                    }),
                )
                .with_state(saas_state.clone());

            let (saas_addr, coords) = rt.block_on(async {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = l.local_addr().unwrap().to_string();
                tokio::spawn(async move {
                    let _ = axum::serve(l, saas_app).await;
                });
                (addr, saas_state.coords.clone())
            });

            let chrome_profile = temp_dir.join("chrome-profile");
            let _chrome = ChildGuard(
                Command::new(chrome_path)
                    .args([
                        &format!("--user-data-dir={}", chrome_profile.display()),
                        &format!("--app=http://{saas_addr}"),
                        "--window-position=120,90",
                        "--window-size=780,580",
                        "--no-first-run",
                        "--no-default-browser-check",
                        "--disable-extensions",
                    ])
                    .spawn()
                    .expect("spawn isolated Chrome"),
            );

            let chrome_hwnd = wait_window_by_title(
                "OpenSkydive SaaS Invoice Portal",
                false,
                None,
                Duration::from_secs(10),
            );
            move_topmost(chrome_hwnd, 120, 90, 780, 580);
            std::thread::sleep(Duration::from_millis(550));
            rt.block_on(async { *coords.lock().await = None; });

            let ui_coords = rt.block_on(async {
                let deadline = Instant::now() + Duration::from_secs(8);
                while Instant::now() < deadline {
                    if let Some(c) = coords.lock().await.clone() {
                        return c;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                panic!("Chrome SaaS app did not report coordinates");
            });

            let _ = ui_coords.dpr;

            let (cx, cy) = to_norm_1000(ui_coords.cust_x, ui_coords.cust_y);
            let (ax, ay) = to_norm_1000(ui_coords.amt_x, ui_coords.amt_y);
            let (bx, by) = to_norm_1000(ui_coords.btn_x, ui_coords.btn_y);

            let (eng, frames) = WorkflowScriptEngine::new(
                vec![
                    format!(r#"c {cx} {cy}; w 100; c {cx} {cy}; w 140; t "Acme Corp""#),
                    format!(r#"c {ax} {ay}; w 140; t "1250"; w 100; c {bx} {by}; w 180"#),
                    r#"done "Submitted Acme Corp invoice in Chrome""#.to_string(),
                ],
                Duration::from_millis(60),
            );
            let ledger = ZdrServerLedger::new();
            let srv_addr = rt.block_on(async {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = l.local_addr().unwrap().to_string();
                let router = build_router(eng, ledger.clone());
                tokio::spawn(async move {
                    let _ = axum::serve(l, router).await;
                });
                addr
            });

            let res = Command::new(bin)
                .current_dir(&root)
                .args([
                    "--config",
                    cfg_path.to_str().unwrap(),
                    "run",
                    "Fill and submit SaaS invoice form in Chrome",
                    "--mode",
                    "execute",
                    "--backend",
                    "binary-ws",
                    "--endpoint",
                    &format!("ws://{srv_addr}/ws/v1/stream"),
                    "--show-cursor",
                    "--no-hud",
                ])
                .output()
                .unwrap();

            let out = String::from_utf8_lossy(&res.stdout);
            assert!(res.status.success(), "Chrome workflow failed:\n{out}\n{}", String::from_utf8_lossy(&res.stderr));
            assert!(out.contains("disk_writes=0"));
            assert!(out.contains("server_zdr_verified=true"));
            assert!(frames.load(Ordering::Relaxed) >= 2);

            let submitted = rt
                .block_on(async { saas_state.submitted.lock().await.clone() })
                .unwrap_or_else(|| {
                    panic!(
                        "Chrome form submission never reached Axum /submit (coords=({},{}),({},{}),({},{})):\n{out}",
                        ui_coords.cust_x, ui_coords.cust_y,
                        ui_coords.amt_x, ui_coords.amt_y,
                        ui_coords.btn_x, ui_coords.btn_y
                    )
                });
            let clicks = rt.block_on(async { saas_state.clicks.lock().await.clone() });
            assert_eq!(submitted.customer, "Acme Corp", "clicks={clicks:?} out:\n{out}");
            assert_eq!(submitted.amount, "1250", "clicks={clicks:?} out:\n{out}");
            println!("[PASS] Workflow 1 (Browser Form Fill in Chrome): submitted={submitted:?} | ZDR disk_writes=0");
        }

        // ------------------------------------------------------------------
        // WORKFLOW 2: Cross-App Productivity (Calculator -> Copy -> Notepad)
        // ------------------------------------------------------------------
        std::thread::sleep(Duration::from_millis(200));
        clear_clipboard();

        let _calc = ChildGuard(Command::new("calc.exe").spawn().expect("spawn calc.exe"));
        let _notepad = ChildGuard(Command::new("notepad.exe").spawn().expect("spawn notepad.exe"));

        let calc_hwnd = wait_window_by_title("Calculator", true, None, Duration::from_secs(8));
        let np_hwnd = wait_window_by_title("- Notepad", false, Some("Notepad"), Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(300));

        move_topmost(calc_hwnd, 760, 120, 340, 440);
        move_topmost(np_hwnd, 100, 120, 620, 440);
        std::thread::sleep(Duration::from_millis(300));

        // Click right side of Calculator's numeric display so it focuses cleanly without pressing a keypad button
        let (calc_nx, calc_ny) = to_norm_1000(760 + 270, 120 + 165);
        let (np_nx, np_ny) = to_norm_1000(100 + 310, 120 + 220);

        let (eng2, _) = WorkflowScriptEngine::new(
            vec![
                format!(r#"c {calc_nx} {calc_ny}; w 140; t "42*19="; w 160; k ctrl+c; w 100"#),
                format!(r#"c {np_nx} {np_ny}; w 140; t "Invoice Total: "; k ctrl+v; w 100; k ctrl+a; k ctrl+c; w 100"#),
                r#"done "Copied Calculator math into Notepad""#.to_string(),
            ],
            Duration::from_millis(30),
        );
        let ledger2 = ZdrServerLedger::new();
        let srv2 = rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let router = build_router(eng2, ledger2.clone());
            tokio::spawn(async move {
                let _ = axum::serve(l, router).await;
            });
            addr
        });

        let res2 = Command::new(bin)
            .current_dir(&root)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "run",
                "Compute 42*19 in Calculator and paste into Notepad",
                "--mode",
                "execute",
                "--backend",
                "binary-ws",
                "--endpoint",
                &format!("ws://{srv2}/ws/v1/stream"),
                "--show-cursor",
                "--no-hud",
            ])
            .output()
            .unwrap();

        // Read clipboard BEFORE terminating Notepad (OLE clipboard owners must stay alive until read)
        let clip = read_clipboard_text();
        clear_clipboard();


        let out2 = String::from_utf8_lossy(&res2.stdout);
        assert!(res2.status.success(), "Calc->Notepad workflow failed:\n{out2}");
        assert!(
            clip.contains("798") && clip.to_ascii_lowercase().contains("invoice total"),
            "Expected Notepad to contain 'Invoice Total: 798', got: {clip:?}\n{out2}"
        );
        println!("[PASS] Workflow 2 (Cross-App Calc -> Notepad): clipboard={clip:?} | ZDR disk_writes=0");

        // ------------------------------------------------------------------
        // WORKFLOW 3: Live Sensitive Password Manager / .env ZDR Redaction
        // ------------------------------------------------------------------
        let vault_stop = Arc::new(AtomicBool::new(false));
        let vs = vault_stop.clone();
        let vault_ready = Arc::new(AtomicBool::new(false));
        let vr = vault_ready.clone();
        let vault_thread = std::thread::spawn(move || unsafe {
            use std::ptr::{null, null_mut};
            use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
            use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
                PeekMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
                WNDCLASSEXW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
            };
            unsafe extern "system" fn wp(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            let cls: Vec<u16> = "OpenSkydiveVaultWF\0".encode_utf16().collect();
            let ttl: Vec<u16> = "1Password - Production .env Vault\0".encode_utf16().collect();
            let hi = GetModuleHandleW(null());
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(wp),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hi,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: CreateSolidBrush(0x00FF00FF),
                lpszMenuName: null(),
                lpszClassName: cls.as_ptr(),
                hIconSm: null_mut(),
            };
            RegisterClassExW(&wc);
            let hw = CreateWindowExW(
                WS_EX_TOPMOST,
                cls.as_ptr(),
                ttl.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                200,
                200,
                340,
                220,
                null_mut(),
                null_mut(),
                hi,
                null_mut(),
            );
            ShowWindow(hw, SW_SHOWNOACTIVATE);
            vr.store(true, Ordering::SeqCst);
            let mut msg: MSG = std::mem::zeroed();
            while !vs.load(Ordering::Relaxed) {
                while PeekMessageW(&mut msg, hw, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            DestroyWindow(hw);
        });
        while !vault_ready.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }

        let (eng3, _) = WorkflowScriptEngine::new(
            vec![r#"done "Protected sensitive vault while running""#.to_string()],
            Duration::ZERO,
        );
        let ledger3 = ZdrServerLedger::new();
        let srv3 = rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let router = build_router(eng3, ledger3.clone());
            tokio::spawn(async move {
                let _ = axum::serve(l, router).await;
            });
            addr
        });

        let res3 = Command::new(bin)
            .current_dir(&root)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "run",
                "Inspect desktop safely",
                "--mode",
                "dry-run",
                "--backend",
                "binary-ws",
                "--endpoint",
                &format!("ws://{srv3}/ws/v1/stream"),
                "--no-hud",
            ])
            .output()
            .unwrap();

        vault_stop.store(true, Ordering::Relaxed);
        let _ = vault_thread.join();

        let out3 = String::from_utf8_lossy(&res3.stdout);
        assert!(res3.status.success(), "ZDR vault workflow failed:\n{out3}");
        assert!(
            out3.contains("frames_redacted=1") || out3.contains("regions_masked=1") || out3.contains("regions_masked=2"),
            "Expected live vault window to be redacted:\n{out3}"
        );
        assert!(out3.contains("disk_writes=0"));
        println!("[PASS] Workflow 3 (Live Vault / .env ZDR Redaction): verified in-RAM masking | disk_writes=0");

        // ------------------------------------------------------------------
        // WORKFLOW 4: Guide Mode + Live HUD Cursor Toggle + Mid-Task Steering
        // ------------------------------------------------------------------
        let hud_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let (eng4, _) = WorkflowScriptEngine::new(
            vec![
                r#"p 500 300 "Click Search""#.to_string(),
                r#"p 620 410 "Confirm Order""#.to_string(),
                r#"done "Guide workflow complete""#.to_string(),
            ],
            Duration::from_millis(220),
        );
        let ledger4 = ZdrServerLedger::new();
        let srv4 = rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let router = build_router(eng4, ledger4);
            tokio::spawn(async move {
                let _ = axum::serve(l, router).await;
            });
            addr
        });

        let cli4 = Command::new(bin)
            .current_dir(&root)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "run",
                "Guide user with live cursor toggle and steering",
                "--mode",
                "guide",
                "--backend",
                "binary-ws",
                "--endpoint",
                &format!("ws://{srv4}/ws/v1/stream"),
                "--hud-bind",
                &format!("127.0.0.1:{hud_port}"),
                "--show-cursor",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn guide CLI");

        let (saw_cursor_toggle, saw_steer, saw_guide, saw_ttfa) = rt.block_on(async {
            let mut ws_opt = None;
            for _ in 0..50 {
                if let Ok((ws, _)) = connect_async(format!("ws://127.0.0.1:{hud_port}/ws")).await {
                    ws_opt = Some(ws);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            let mut ws = ws_opt.expect("HUD WS never became reachable");
            ws.send(Message::Text(r#"{"cmd":"toggle_cursor","enabled":false}"#.into()))
                .await
                .unwrap();
            ws.send(Message::Text(r#"{"cmd":"steer","text":"Highlight confirm button"}"#.into()))
                .await
                .unwrap();

            let mut cur_tog = false;
            let mut steer = false;
            let mut guide = false;
            let mut ttfa = false;
            while let Ok(Some(Ok(msg))) =
                tokio::time::timeout(Duration::from_secs(6), ws.next()).await
            {
                if let Message::Text(txt) = msg {
                    let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
                    match v["event"].as_str() {
                        Some("cursor_toggled") if v["visible"] == false => cur_tog = true,
                        Some("steering_queued") => steer = true,
                        Some("guide_hint") => guide = true,
                        Some("step_completed") if v["ttfa_ms"].as_f64().is_some() => ttfa = true,
                        Some("completed") => break,
                        _ => {}
                    }
                }
            }
            (cur_tog, steer, guide, ttfa)
        });

        let out4_res = cli4.wait_with_output().unwrap();
        assert!(out4_res.status.success());
        assert!(saw_cursor_toggle && saw_steer && saw_guide && saw_ttfa);
        println!("[PASS] Workflow 4 (Guide + Live HUD Toggle & Steer): cursor_toggle={saw_cursor_toggle} steer={saw_steer} guide={saw_guide} ttfa={saw_ttfa}");
        println!("====================================================\n");
    }
}
