use crate::config::PluginsConfig;
use crate::protocol::Action;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Serialize)]
struct HookPayload<'a> {
    phase: &'a str,
    step: usize,
    actions: &'a [Action],
}

#[derive(Debug, Deserialize)]
pub struct HookResponse {
    #[serde(default = "default_allow")]
    pub allow: bool,
    pub reason: Option<String>,
}

fn default_allow() -> bool {
    true
}

pub struct PluginRunner {
    cfg: PluginsConfig,
}

impl PluginRunner {
    pub fn new(cfg: PluginsConfig) -> Self {
        Self { cfg }
    }

    pub async fn run_before_action(&self, step: usize, actions: &[Action]) -> Result<HookResponse> {
        for cmd in &self.cfg.before_action_hooks {
            let resp = invoke_hook(cmd, "before_action", step, actions).await?;
            if !resp.allow {
                return Ok(resp);
            }
        }
        Ok(HookResponse {
            allow: true,
            reason: None,
        })
    }

    pub async fn run_after_action(&self, step: usize, actions: &[Action]) -> Result<()> {
        for cmd in &self.cfg.after_action_hooks {
            let _ = invoke_hook(cmd, "after_action", step, actions).await;
        }
        Ok(())
    }
}

async fn invoke_hook(
    cmd: &[String],
    phase: &str,
    step: usize,
    actions: &[Action],
) -> Result<HookResponse> {
    if cmd.is_empty() {
        return Ok(HookResponse {
            allow: true,
            reason: None,
        });
    }

    let payload = serde_json::to_vec(&HookPayload {
        phase,
        step,
        actions,
    })?;

    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload).await;
    }

    let output = tokio::time::timeout(Duration::from_millis(1500), child.wait_with_output())
        .await??;

    if !output.status.success() {
        return Ok(HookResponse {
            allow: false,
            reason: Some(format!("hook `{}` exited non-zero", cmd[0])),
        });
    }

    if output.stdout.is_empty() {
        return Ok(HookResponse {
            allow: true,
            reason: None,
        });
    }

    let parsed: HookResponse = serde_json::from_slice(&output.stdout).unwrap_or(HookResponse {
        allow: true,
        reason: None,
    });
    Ok(parsed)
}
