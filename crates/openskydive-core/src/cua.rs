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
                "clientInfo":{"name":"OpenSkydive","version":env!("CARGO_PKG_VERSION")}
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
