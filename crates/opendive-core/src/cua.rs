use crate::{
    Action, EphemeralBuffer, ZdrAuditLedger,
    capture::{RawFrame, ScreenCapturer},
    input::{HumanInterruptWatchdog, InputDriver},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// One private Cua Driver MCP process owns the desktop session for this run.
struct Mcp {
    child: Child,
    reader: BufReader<ChildStdout>,
    id: u64,
    session: String,
}
impl Drop for Mcp {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Mcp {
    fn start() -> Result<Self> {
        let mut child = Command::new(
            std::env::var_os("CUA_DRIVER_PATH")
                .or_else(|| {
                    let exe = std::env::current_exe().ok()?;
                    let local = exe.parent()?.parent()?.join("cua-0.82.1/cua-driver.exe");
                    local.is_file().then(|| local.into_os_string())
                })
                .unwrap_or_else(|| "cua-driver".into()),
        )
        .args(["mcp", "--legacy-mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Install Cua Driver 0.82.1 or set CUA_DRIVER_PATH")?;
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut m = Self {
            child,
            reader,
            id: 0,
            session: format!("sky-{}", uuid::Uuid::new_v4().simple()),
        };
        let info = m.request(
            "initialize",
            json!({
                "protocolVersion":"2025-06-18",
                "capabilities":{},
                "clientInfo":{"name":"OpenDive","version":env!("CARGO_PKG_VERSION")}
            }),
        )?;
        ensure!(
            info["serverInfo"]["name"] == "cua-driver",
            "Expected Cua Driver"
        );
        m.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        Ok(m)
    }
    fn send(&mut self, msg: Value) -> Result<()> {
        let out = self.child.stdin.as_mut().unwrap();
        let mut buf = Zeroizing::new(serde_json::to_vec(&msg)?);
        buf.push(b'\n');
        out.write_all(&buf)?;
        out.flush()?;
        Ok(())
    }
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))?;
        loop {
            let mut line = Zeroizing::new(String::new());
            ensure!(
                self.reader.read_line(&mut line)? > 0,
                "Cua Driver disconnected"
            );
            let mut r: Value = serde_json::from_str(&line)?;
            if r["id"].is_null() {
                continue;
            }
            ensure!(
                r["id"] == self.id && r["result"].is_object(),
                "Cua Driver RPC failed for {method}"
            );
            return Ok(r["result"].take());
        }
    }
    fn call(&mut self, name: &str, mut args: Value) -> Result<Value> {
        args["session"] = json!(self.session);
        let r = self.request("tools/call", json!({"name":name,"arguments":args}))?;
        ensure!(
            r["isError"] != true && r["structuredContent"]["success"] != false,
            "Cua Driver refused {name}. Check driver permissions and target."
        );
        Ok(r)
    }
}
pub struct CuaDesktop {
    mcp: Arc<Mutex<Mcp>>,
    size: (u32, u32),
    cursor: Arc<AtomicBool>,
}
impl CuaDesktop {
    pub fn new() -> Result<Self> {
        Self::new_with_cursor(Arc::new(AtomicBool::new(true)))
    }
    pub fn new_with_cursor(cursor: Arc<AtomicBool>) -> Result<Self> {
        let mut m = Mcp::start()?;
        let r = m.call("get_screen_size", json!({}))?;
        let d = &r["structuredContent"];
        let size = (
            serde_json::from_value(d["width"].clone())?,
            serde_json::from_value(d["height"].clone())?,
        );
        Ok(Self {
            mcp: Arc::new(Mutex::new(m)),
            size,
            cursor,
        })
    }
    pub fn set_capture_cursor(&self, enabled: bool) {
        self.cursor.store(enabled, Ordering::Relaxed)
    }
}
impl ScreenCapturer for CuaDesktop {
    fn screen_size(&self) -> (u32, u32) {
        self.size
    }
    fn input_driver(&self) -> Option<Arc<dyn InputDriver>> {
        Some(self.mcp.clone())
    }
    fn capture_rgba(
        &mut self,
        zeroize: bool,
        ledger: Option<Arc<ZdrAuditLedger>>,
    ) -> Result<RawFrame> {
        let mut r = self.mcp.lock().call("get_desktop_state", json!({}))?;
        let captured_at = Instant::now();
        let block = r["content"]
            .as_array_mut()
            .context("Missing Cua content")?
            .iter_mut()
            .find(|b| b["type"] == "image")
            .context("Missing desktop image")?;
        let encoded = Zeroizing::new(serde_json::from_value::<String>(block["data"].take())?);
        let bytes = Zeroizing::new(STANDARD.decode(encoded.as_bytes())?);
        let mut reader = png::Decoder::new(bytes.as_slice()).read_info()?;
        let (width, height) = reader.info().size();
        ensure!(
            (width, height) == self.size,
            "Display size changed. Restart the session."
        );
        ensure!(
            reader.output_color_type() == (png::ColorType::Rgba, png::BitDepth::Eight),
            "Expected RGBA desktop pixels"
        );
        let mut rgba = EphemeralBuffer::new(vec![0; reader.output_buffer_size()], zeroize, ledger);
        reader.next_frame(rgba.as_mut_slice())?;
        #[cfg(windows)]
        if self.cursor.load(Ordering::Relaxed) {
            if let Some((x, y)) = crate::input::win32_cursor_pos() {
                for i in -6..=6 {
                    for (a, b) in [(x + i, y), (x, y + i)] {
                        if (a as u32) < width && (b as u32) < height {
                            let offset = (b as usize * width as usize + a as usize) * 4;
                            rgba.as_mut_slice()[offset..offset + 4]
                                .copy_from_slice(&[0, 240, 170, 255]);
                        }
                    }
                }
            }
        }
        Ok(RawFrame {
            width,
            height,
            rgba,
            captured_at,
        })
    }
}
fn commands(action: &Action) -> Vec<(&'static str, Value)> {
    use Action::*;
    match action {
        Click { x, y } | DoubleClick { x, y } | RightClick { x, y } | MiddleClick { x, y } => {
            let count = if matches!(action, DoubleClick { .. }) {
                2
            } else {
                1
            };
            let button = match action {
                RightClick { .. } => "right",
                MiddleClick { .. } => "middle",
                _ => "left",
            };
            vec![("click", json!({"x":x,"y":y,"button":button,"count":count}))]
        }
        Move { x, y } => vec![("move_cursor", json!({"x":x,"y":y}))],
        Drag { x1, y1, x2, y2 } => {
            vec![("drag", json!({"from_x":x1,"from_y":y1,"to_x":x2,"to_y":y2}))]
        }
        Type { text } => vec![("type_text", json!({"text":text,"literal":true}))],
        Key { chord } => {
            let lower = chord.to_ascii_lowercase();
            let mut modifiers: Vec<_> = lower.split('+').collect();
            let key = match modifiers.pop().unwrap() {
                "enter" => "return",
                "esc" => "escape",
                k => k,
            };
            vec![("press_key", json!({"key":key,"modifiers":modifiers}))]
        }
        Scroll { dx, dy } => [(*dx, "left", "right"), (*dy, "down", "up")]
            .into_iter()
            .filter(|(n, _, _)| *n != 0)
            .map(|(n, neg, pos)| {
                let direction = if n < 0 { neg } else { pos };
                let amount = n.unsigned_abs().div_ceil(120).min(50);
                ("scroll", json!({"direction":direction,"amount":amount}))
            })
            .collect(),
        Wait { .. } | Say { .. } | Done { .. } | Point { .. } | Ask { .. } => vec![],
    }
}
impl InputDriver for Mutex<Mcp> {
    fn driver_name(&self) -> &'static str {
        "cua-driver"
    }
    fn execute(&self, action: &Action, watchdog: &HumanInterruptWatchdog) -> Result<()> {
        if let Action::Wait { ms } = action {
            std::thread::sleep(Duration::from_millis((*ms).min(2000)))
        }
        for (name, mut args) in commands(action) {
            ensure!(!watchdog.is_aborted(), "Desktop session interrupted");
            args["target"] = json!({"kind":"desktop","display_id":"primary"});
            let moves = matches!(name, "click" | "drag" | "move_cursor");
            if moves {
                watchdog.pause_cursor_tracking()
            }
            self.lock().call(name, args)?;
            #[cfg(windows)]
            if moves {
                if let Some((x, y)) = crate::input::win32_cursor_pos() {
                    watchdog.set_expected_cursor(x, y)
                }
            }
        }
        Ok(())
    }
}
#[test]
fn maps_desktop_actions() {
    assert_eq!(
        commands(&Action::Scroll { dx: 0, dy: -480 })[0].1,
        json!({"direction":"down","amount":4})
    );
    assert_eq!(
        commands(&Action::Key {
            chord: "Ctrl+L".into()
        })[0]
            .1,
        json!({"key":"l","modifiers":["ctrl"]})
    );
    assert_eq!(
        commands(&Action::DoubleClick { x: 10, y: 20 })[0].1["count"],
        2
    );
    assert!(
        commands(&Action::Say {
            text: "hello".into()
        })
        .is_empty()
    );
}
/// Window identity captured at speech onset. Never retarget a pending command.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceWindow {
    pid: u32,
    hwnd: usize,
}

#[cfg(windows)]
impl VoiceWindow {
    pub fn current() -> Result<Self> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        let mut pid = 0;
        let hwnd = unsafe { GetForegroundWindow() };
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        ensure!(pid != 0 && !hwnd.is_null(), "No active window");
        Ok(Self {
            pid,
            hwnd: hwnd as usize,
        })
    }
}

fn exact_token<'a>(state: &'a Value, label: &str) -> Result<&'a str> {
    ensure!(
        state["truncated"] != true && state["elements_complete"] == true,
        "Incomplete control list"
    );
    let mut matches = state["elements"]
        .as_array()
        .context("No controls")?
        .iter()
        .filter(|row| {
            row["enabled"] == true
                && row["label"]
                    .as_str()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case(label))
                && row["actions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == "invoke"))
        });
    let row = matches.next().context("No exact enabled control")?;
    ensure!(matches.next().is_none(), "Multiple matching controls");
    row["element_token"]
        .as_str()
        .context("Missing control token")
}

#[cfg(windows)]
impl CuaDesktop {
    /// Keep accessibility text local. Only expose the availability of clickable controls.
    pub fn has_buttons(&self, window: VoiceWindow) -> Result<bool> {
        ensure!(VoiceWindow::current()? == window, "Active window changed");
        let r = self.mcp.lock().call("get_window_state", json!({
            "pid":window.pid,"window_id":window.hwnd,"tree_format":"elements","include_screenshot":false
        }))?;
        let state = &r["structuredContent"];
        ensure!(
            state["pid"] == window.pid && state["window_id"] == window.hwnd,
            "Unexpected accessibility target"
        );
        Ok(state["elements_complete"] != true
            || state["elements"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["enabled"] == true
                        && row["role"] == "Button"
                        && row["actions"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|x| x == "invoke"))
                })
            }))
    }

    pub fn voice_step(
        &self,
        window: VoiceWindow,
        action: Option<&Action>,
        label: Option<&str>,
        execute: bool,
    ) -> Result<()> {
        let VoiceWindow { pid, hwnd } = window;
        let mut rpc = self.mcp.lock();
        ensure!(VoiceWindow::current()? == window, "Active window changed");
        let step = match (action, label) {
            (None, Some(name)) => {
                let response = rpc.call(
                    "get_window_state",
                    json!({
                        "pid":pid, "window_id":hwnd, "tree_format":"elements",
                        "include_screenshot":false, "query":name
                    }),
                )?;
                let state = &response["structuredContent"];
                ensure!(
                    state["pid"] == pid && state["window_id"] == hwnd,
                    "Unexpected accessibility target"
                );
                let token = exact_token(state, name)?;
                json!({"click":{"element_token":token}})
            }
            (
                Some(a @ (Action::Key { .. } | Action::Scroll { .. } | Action::Type { .. })),
                None,
            ) => {
                let (tool, args) = commands(a).pop().context("Empty voice command")?;
                json!({"tool":tool,"args":args})
            }
            _ => anyhow::bail!("Unknown voice action"),
        };
        if execute {
            ensure!(VoiceWindow::current()? == window, "Active window changed");
            let result = rpc.call(
                "run_steps",
                json!({
                    "pid":pid, "window_id":hwnd,"steps":[step],
                    "observe":{}, "foreground_fallback":false
                }),
            )?;
            let r = &result["structuredContent"];
            ensure!(
                r["executed"] == 1 && r["failed_step"].is_null(),
                "Cua could not dispatch this action"
            );
        }
        Ok(())
    }
}

#[test]
fn requires_unique_enabled_control() {
    let row =
        json!({"label":"Settings","actions":["invoke"],"enabled":true,"element_token":"s1:3"});
    let mut state = json!({"elements_complete":true,"elements":[row]});
    assert_eq!(exact_token(&state, "settings").unwrap(), "s1:3");
    assert!(exact_token(&state, "set").is_err());
    state["elements"].as_array_mut().unwrap().push(row);
    assert!(exact_token(&state, "Settings").is_err());
    state["elements"][1]["enabled"] = json!(false);
    state["truncated"] = json!(true);
    assert!(exact_token(&state, "Settings").is_err());
}

#[cfg(windows)]
impl CuaDesktop {
    /// Only launch entries returned by the Windows app catalog. Never execute dictated paths.
    pub fn open_app(&self, requested: &str, switch_only: bool, execute: bool) -> Result<()> {
        let name = match requested {
            "chrome" | "google chrome" | "chrome browser" | "google chrome browser" => {
                "google chrome"
            }
            "edge" => "microsoft edge",
            "calculator" | "calc" => "windows calculator",
            "notepad" => "windows notepad",
            "explorer" | "files" => "file explorer",
            "vs code" => "visual studio code",
            other => other,
        };
        let mut rpc = self.mcp.lock();
        let result = rpc.call("list_apps", json!({}))?;
        let apps = result["structuredContent"]["apps"]
            .as_array()
            .context("Windows app catalog unavailable")?;
        let matches = |app: &&Value| {
            app["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name) || n.eq_ignore_ascii_case(requested))
        };
        let mut installed = apps
            .iter()
            .filter(matches)
            .filter_map(|app| app["launch_path"].as_str())
            .filter(|p| !p.is_empty());
        let path = installed.next();
        ensure!(
            installed.all(|p| Some(p) == path),
            "More than one installed app matches"
        );
        let exe = path
            .and_then(|p| {
                p.strip_prefix('"')
                    .and_then(|q| q.split('"').next())
                    .or_else(|| p.split_whitespace().next())
            })
            .and_then(|s| std::path::Path::new(s).file_name()?.to_str());
        let running = apps.iter().filter(|a| a["running"] == true).find(|a| {
            matches(a)
                || a["name"]
                    .as_str()
                    .zip(exe)
                    .is_some_and(|(n, e)| n.eq_ignore_ascii_case(e))
        });
        let pid = running.and_then(|a| a["pid"].as_u64()).filter(|p| *p > 0);
        // Packaged Windows apps can launch under a shared shell host with PID zero.
        let packaged = path.is_some_and(|p| p.starts_with("shell:appsFolder"));
        let hosted = |rpc: &mut Mcp| -> Result<Option<(u64, Option<u64>)>> {
            let result = rpc.call("list_windows", json!({"on_screen_only":false}))?;
            let mut found = result["structuredContent"]["windows"]
                .as_array()
                .context("No window list")?
                .iter()
                .filter(|r| {
                    r["app_name"] == "ApplicationFrameHost.exe"
                        && r["title"].as_str().is_some_and(|title| {
                            title
                                .eq_ignore_ascii_case(name.strip_prefix("windows ").unwrap_or(name))
                        })
                })
                .filter_map(|r| Some((r["pid"].as_u64()?, Some(r["window_id"].as_u64()?))));
            let first = found.next();
            ensure!(found.next().is_none(), "Multiple matching app windows");
            Ok(first)
        };
        let existing = if packaged && pid.is_none() {
            hosted(&mut rpc)?
        } else {
            None
        };
        ensure!(
            existing.is_some() || pid.is_some() || !switch_only,
            "App is not running"
        );
        ensure!(pid.is_some() || path.is_some(), "No matching installed app");
        if !execute {
            return Ok(());
        }
        let (pid, mut hwnd) = if let Some(found) = existing {
            found
        } else if let Some(pid) = pid {
            (pid, None)
        } else {
            let launch = rpc.call("launch_app", json!({"launch_path":path}))?;
            let app = &launch["structuredContent"];
            if packaged && app["pid"].as_u64().unwrap_or(0) == 0 {
                let deadline = Instant::now() + Duration::from_secs(4);
                loop {
                    if let Some(found) = hosted(&mut rpc)? {
                        break found;
                    }
                    ensure!(Instant::now() < deadline, "No unique packaged app window");
                    std::thread::sleep(Duration::from_millis(100));
                }
            } else {
                (
                    app["pid"]
                        .as_u64()
                        .filter(|p| *p > 0)
                        .context("No app process returned")?,
                    app["windows"][0]["window_id"].as_u64(),
                )
            }
        };
        let start = Instant::now();
        while hwnd.is_none() && start.elapsed() < Duration::from_secs(5) {
            let windows = rpc.call("list_windows", json!({"pid":pid,"on_screen_only":false}))?;
            hwnd = windows["structuredContent"]["windows"]
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["pid"] == pid))
                .and_then(|r| r["window_id"].as_u64());
            if hwnd.is_none() {
                std::thread::sleep(Duration::from_millis(80))
            }
        }
        let hwnd = hwnd.context("App has no visible window")?;
        let target = VoiceWindow {
            pid: pid as u32,
            hwnd: hwnd as usize,
        };
        if VoiceWindow::current().ok() != Some(target) {
            rpc.call("bring_to_front", json!({"pid":pid,"window_id":hwnd}))?;
        }
        for _ in 0..30 {
            if VoiceWindow::current().ok() == Some(target) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("Windows did not focus the requested app")
    }
}

#[cfg(windows)]
impl VoiceWindow {
    pub fn arrange(&self, cmd: &str, execute: bool) -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let mode = match cmd {
            "minimize" => SW_MINIMIZE,
            "maximize" => SW_MAXIMIZE,
            "restore" => SW_RESTORE,
            _ => anyhow::bail!("Unsupported window operation"),
        };
        if execute {
            ensure!(Self::current()? == *self, "Active window changed");
            unsafe {
                ShowWindowAsync(self.hwnd as _, mode);
            }
        }
        Ok(())
    }
}
