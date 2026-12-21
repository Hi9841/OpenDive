use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};
pub struct Mcp {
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
    pub fn start() -> Result<Self> {
        let mut child = Command::new(
            std::env::var_os("CUA_DRIVER_PATH")
                .or_else(|| {
                    let exe = std::env::current_exe().ok()?;
                    exe.ancestors()
                        .map(|dir| dir.join("target/cua-0.82.1/cua-driver.exe"))
                        .find(|p| p.is_file())
                        .map(|p| p.into_os_string())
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
            session: "OpenDive".into(),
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
        ensure!(
            info["serverInfo"]["version"] == "0.82.1",
            "Run setup.ps1 for Cua Driver 0.82.1"
        );
        Ok(m)
    }
    fn send(&mut self, msg: Value) -> Result<()> {
        let out = self.child.stdin.as_mut().unwrap();
        let mut buf = serde_json::to_vec(&msg)?;
        buf.push(b'\n');
        out.write_all(&buf)?;
        out.flush()?;
        Ok(())
    }
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))?;
        loop {
            let mut line = String::new();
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
    pub fn call(&mut self, name: &str, mut args: Value) -> Result<Value> {
        args["session"] = json!(self.session);
        let r = self.request("tools/call", json!({"name":name,"arguments":args}))?;
        ensure!(
            r["isError"] != true && r["structuredContent"]["success"] != false,
            "Cua Driver refused {name}. Check driver permissions and target."
        );
        Ok(r)
    }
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

impl Mcp {
    pub fn open_app(&mut self, requested: &str, switch_only: bool, execute: bool) -> Result<()> {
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
        let rpc = self;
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
            hosted(rpc)?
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
        crate::check_stop()?;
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
                    if let Some(found) = hosted(rpc)? {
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
impl Mcp {
    #[cfg(test)]
    pub fn cursor_visible(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe extern "system" fn inspect(
            hwnd: windows_sys::Win32::Foundation::HWND,
            data: isize,
        ) -> i32 {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            let state = unsafe { &mut *(data as *mut (u32, bool)) };
            if pid == state.0 && unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut name = [0u16; 64];
                let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), 64) };
                if String::from_utf16_lossy(&name[..n as usize]) == "Cua.AgentCursorOverlay" {
                    state.1 = true;
                    return 0;
                }
            }
            1
        }
        let mut state = (self.child.id(), false);
        unsafe {
            EnumWindows(Some(inspect), &mut state as *mut _ as isize);
        }
        state.1
    }
    pub fn point(&mut self, x: i32, y: i32) -> Result<()> {
        self.call("move_cursor", json!({"scope":"window","x":x,"y":y}))?;
        Ok(())
    }
    pub fn indicate(&mut self) -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let mut r = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetWindowRect(GetForegroundWindow(), &mut r) } != 0,
            "No foreground window"
        );
        self.point(
            r.left + (r.right - r.left) / 2,
            r.top + (r.bottom - r.top) / 3,
        )
    }
}
