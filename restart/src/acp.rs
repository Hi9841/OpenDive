use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
pub struct Acp {
    process: Child,
    replies: mpsc::Receiver<String>,
    seq: u64,
    session: String,
}
impl Drop for Acp {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
pub fn choices(settings: &Value, id: &str) -> Vec<String> {
    settings["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["id"] == id)
        .and_then(|v| v["options"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v["value"].as_str().map(String::from))
        .collect()
}
fn effort(options: &[String], requested: &str) -> Result<String> {
    if requested == "auto" {
        for candidate in ["minimal", "low"] {
            if options.iter().any(|o| o == candidate) {
                return Ok(candidate.into());
            }
        }
    } else if options.iter().any(|o| o == requested) {
        return Ok(requested.into());
    }
    bail!("Effort {requested} unavailable. Choose from {options:?}")
}
impl Acp {
    pub fn login(device_code: bool) -> Result<()> {
        let mut cmd = Command::new("codex.cmd");
        Self::isolate(&mut cmd)?;
        cmd.args(["-c", "forced_login_method=chatgpt", "login"]);
        if device_code {
            cmd.arg("--device-auth");
        }
        ensure!(
            cmd.status().context("Install Codex CLI")?.success(),
            "Sign-in failed. Try .\\login.ps1 -DeviceCode"
        );
        Ok(())
    }
    fn isolate(cmd: &mut Command) -> Result<std::path::PathBuf> {
        let home =
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
                .join("OpenDive");
        let cwd = home.join("empty");
        let profile = home.join("codex");
        std::fs::create_dir_all(&cwd)?;
        std::fs::create_dir_all(&profile)?;
        cmd.env("CODEX_HOME", profile)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env_remove("CODEX_ACCESS_TOKEN")
            .env_remove("OPENAI_BASE_URL")
            .current_dir(&cwd);
        Ok(cwd)
    }
    pub fn connect(probe: bool) -> Result<(Self, Value)> {
        let mut root = std::env::current_exe()?;
        while root.pop() && root.file_name().is_some_and(|f| f != "target") {}
        ensure!(
            root.file_name().is_some_and(|f| f == "target"),
            "Run the binary from the build directory"
        );
        let mut cmd = Command::new(root.join("bridge/package/bin/codex-acp.exe"));
        let cwd = Self::isolate(&mut cmd)?;
        if let Some(dir) = std::env::var_os("APPDATA") {
            let bin=std::path::PathBuf::from(dir).join("npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin");
            if bin.join("codex.exe").is_file() {
                cmd.env(
                    "PATH",
                    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
                        &std::env::var_os("PATH").unwrap_or_default(),
                    )))?,
                );
            }
        }
        cmd.args([
            "--sandbox=read-only",
            "--message-streaming",
            "--mcp-approval-policy=deny",
            "--reasoning-streaming=false",
        ]);
        for option in [
            "forced_login_method=chatgpt",
            "approval_policy=never",
            "web_search=disabled",
            "features.shell_tool=false",
            "features.apps=false",
            "features.multi_agent=false",
            "shell_environment_policy.inherit=none",
        ] {
            cmd.arg("--codex-args=-c")
                .arg(format!("--codex-args={option}"));
        }
        let mut process = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Run setup.ps1 first")?;
        let reader = BufReader::new(process.stdout.take().unwrap());
        let (tx, replies) = mpsc::sync_channel(64);
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            process,
            replies,
            seq: 0,
            session: String::new(),
        };
        let info=client.call("initialize",json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"OpenDive","version":"0.1.0"}}),|_|Ok(()))?;
        ensure!(
            info["protocolVersion"] == 1
                && info["agentCapabilities"]["promptCapabilities"]["image"] == true
                && info["authMethods"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v["id"] == "codex-login")),
            "Missing ACP image or ChatGPT support"
        );
        println!(
            "ACP {} supports ChatGPT and images",
            info["agentInfo"]["version"]
        );
        if probe {
            return Ok((client, info));
        }
        let settings = client.call(
            "session/new",
            json!({"cwd":cwd,"mcpServers":[]}),
            |_| Ok(()),
        )?;
        client.session = settings["sessionId"]
            .as_str()
            .context("Missing ACP session")?
            .into();
        Ok((client, settings))
    }
    pub fn configure(&mut self, settings: &Value, model: &str, reasoning: &str) -> Result<()> {
        let models = choices(settings, "model");
        ensure!(
            models.iter().any(|v| v == model),
            "Model {model} unavailable. Choose from {models:?}"
        );
        let updated = self.select("model", model)?;
        let levels = choices(&updated, "reasoning_effort");
        let level = effort(&levels, reasoning)?;
        self.select("reasoning_effort", &level)?;
        println!("Using {model}, reasoning {level}");
        Ok(())
    }
    fn select(&mut self, id: &str, value: &str) -> Result<Value> {
        let updated = self.call(
            "session/set_config_option",
            json!({"sessionId":self.session,"configId":id,"value":value}),
            |_| Ok(()),
        )?;
        ensure!(
            updated["configOptions"].as_array().is_some_and(|a| a
                .iter()
                .any(|o| o["id"] == id && o["currentValue"] == value)),
            "ACP did not apply {id}={value}"
        );
        Ok(updated)
    }
    pub fn prompt(
        &mut self,
        text: String,
        image: String,
        accept: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        self.stream(text, Some(image), accept)
    }

    pub fn route(&mut self, text: String) -> Result<String> {
        let mut result = None;
        self.stream(text, None, |line| {
            ensure!(result.is_none(), "Expected one window selection");
            result = Some(line.to_owned());
            Ok(())
        })?;
        result.context("Planner did not choose a window")
    }

    fn stream(
        &mut self,
        text: String,
        image: Option<String>,
        mut accept: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let mut blocks = vec![json!({"type":"text","text":text})];
        if let Some(data) = image {
            blocks.push(json!({"type":"image","mimeType":"image/jpeg","data":data}));
        }
        let mut buffer = String::new();
        let result = self.call(
            "session/prompt",
            json!({"sessionId":self.session,"prompt":blocks}),
            |part| {
                buffer.push_str(part);
                ensure!(buffer.len() < 4096, "Oversized command");
                while let Some(end) = buffer.find('\n') {
                    let line = buffer.drain(..=end).collect::<String>();
                    if !line.trim().is_empty() {
                        accept(line.trim())?
                    }
                }
                Ok(())
            },
        )?;
        ensure!(result["stopReason"] == "end_turn", "ACP interrupted");
        if !buffer.trim().is_empty() {
            accept(buffer.trim())?
        }
        Ok(())
    }
    fn call(
        &mut self,
        method: &str,
        params: Value,
        mut on_text: impl FnMut(&str) -> Result<()>,
    ) -> Result<Value> {
        self.seq += 1;
        let input = self.process.stdin.as_mut().unwrap();
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","method":method,"id":self.seq,"params":params})
        )?;
        input.flush()?;
        let start = Instant::now();
        loop {
            crate::check_stop()?;
            ensure!(start.elapsed() < Duration::from_secs(90), "ACP timeout");
            let line = match self.replies.recv_timeout(Duration::from_millis(40)) {
                Ok(s) => s,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => bail!("ACP closed"),
            };
            let mut msg: Value = serde_json::from_str(&line)?;
            if msg["method"] == "session/update" && msg["params"]["sessionId"] == self.session {
                let u = &msg["params"]["update"];
                match u["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") if u["content"]["type"] == "text" => {
                        on_text(u["content"]["text"].as_str().context("Bad chunk")?)?
                    }
                    Some("tool_call" | "tool_call_update") => bail!("ACP tool use blocked"),
                    _ => {}
                }
            } else if msg.get("method").is_some() && msg.get("id").is_some() {
                bail!("ACP requested a client capability. Refused")
            } else if msg["id"] == self.seq {
                if msg["error"]["code"] == -32000 {
                    bail!("ChatGPT login required. Run .\\login.ps1")
                }
                if let Some(error) = msg.get("error") {
                    bail!(
                        "{method}: {} {}",
                        error["message"],
                        error["data"]
                            .to_string()
                            .chars()
                            .take(260)
                            .collect::<String>()
                    )
                }
                return Ok(msg["result"].take());
            }
        }
    }
}
#[test]
fn no_silent_upgrade() {
    let opts = json!({"configOptions":[{"id":"reasoning_effort","options":[{"value":"high"},{"value":"low"}]}]});
    let levels = choices(&opts, "reasoning_effort");
    assert_eq!(effort(&levels, "auto").unwrap(), "low");
    assert!(effort(&levels, "minimal").is_err());
    assert!(effort(&["high".into()], "auto").is_err());
    assert_eq!(
        effort(&["low".into(), "minimal".into()], "auto").unwrap(),
        "minimal"
    );
}

#[test]
fn streamed_plan() {
    let process = Command::new("more.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let (tx, replies) = mpsc::sync_channel(12);
    let mut client = Acp {
        process,
        replies,
        seq: 0,
        session: "test".into(),
    };
    let settings = json!({"configOptions":[{"id":"model","currentValue":"gpt-6-luna","options":[{"value":"gpt-6-luna"}]},{"id":"reasoning_effort","currentValue":"low","options":[{"value":"low"}]}]});
    for id in 1..=2 {
        tx.send(json!({"id":id,"result":settings}).to_string())
            .unwrap();
    }
    client.configure(&settings, "gpt-6-luna", "auto").unwrap();
    for part in ["cl", "ick 30", " 12\n"] {
        tx.send(json!({"method":"session/update","params":{"sessionId":"test","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":part}}}}).to_string()).unwrap();
    }
    let mut lines = Vec::new();
    client
        .prompt("goal".into(), "jpeg".into(), |line| {
            lines.push(line.to_owned());
            tx.send(json!({"id":3,"result":{"stopReason":"end_turn"}}).to_string())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(lines, ["click 30 12"]);
    tx.send(json!({"method":"session/request_permission","id":4}).to_string())
        .unwrap();
    assert!(
        client
            .prompt("goal".into(), "jpeg".into(), |_| Ok(()))
            .is_err()
    );
}
#[cfg(test)]
impl Acp {
    // Feed actual ACP events through the same streaming decoder as a live run.
    pub fn fixture(lines: &[&str]) -> Self {
        let process = Command::new("more.com")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, replies) = mpsc::sync_channel(32);
        for (index, line) in lines.iter().enumerate() {
            tx.send(json!({"method":"session/update","params":{"sessionId":"test","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":format!("{line}\n")}}}}).to_string()).unwrap();
            tx.send(json!({"id":index+1,"result":{"stopReason":"end_turn"}}).to_string())
                .unwrap();
        }
        Self {
            process,
            replies,
            seq: 0,
            session: "test".into(),
        }
    }
}
