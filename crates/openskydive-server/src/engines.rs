use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use zeroize::Zeroize;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FrameMeta {
    #[serde(default = "default_step")]
    pub step: usize,
    #[serde(default = "default_sw")]
    pub screen_width: u32,
    #[serde(default = "default_sh")]
    pub screen_height: u32,
    #[serde(default = "default_fw")]
    pub frame_width: u32,
    #[serde(default = "default_fh")]
    pub frame_height: u32,
    pub roi: Option<RoiRect>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RoiRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

fn default_step() -> usize {
    1
}
fn default_sw() -> u32 {
    1920
}
fn default_sh() -> u32 {
    1080
}
fn default_fw() -> u32 {
    1280
}
fn default_fh() -> u32 {
    720
}

pub struct FrameInferenceInput {
    pub session_id: String,
    pub model: String,
    pub system_prompt: String,
    pub instruction: String,
    pub steering: Option<String>,
    pub history: Vec<String>,
    pub meta: FrameMeta,
    pub jpeg_bytes: Vec<u8>,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Drop for FrameInferenceInput {
    fn drop(&mut self) {
        self.jpeg_bytes.zeroize();
        self.instruction.zeroize();
        if let Some(s) = &mut self.steering {
            s.zeroize();
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait InferenceEngine: Send + Sync {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> serde_json::Value;
    fn stream_sap(
        &self,
        req: FrameInferenceInput,
        tx: mpsc::UnboundedSender<Result<String>>,
    ) -> BoxFuture<'static, Result<()>>;
}

pub fn build_user_prompt(req: &FrameInferenceInput) -> String {
    let roi_str = req
        .meta
        .roi
        .as_ref()
        .map(|r| format!(" | ROI: {},{} {}x{}", r.x, r.y, r.width, r.height))
        .unwrap_or_default();

    let mut out = format!(
        "Task: {}\nStep: {} | Screen: {}x{} | Frame: {}x{}{}",
        req.instruction,
        req.meta.step,
        req.meta.screen_width,
        req.meta.screen_height,
        req.meta.frame_width,
        req.meta.frame_height,
        roi_str
    );
    if let Some(steer) = &req.steering {
        out.push_str("\nLive user steering: ");
        out.push_str(steer);
    }
    if !req.history.is_empty() {
        let start = req.history.len().saturating_sub(4);
        out.push_str("\nRecent actions: ");
        out.push_str(&req.history[start..].join(" -> "));
    }
    out
}

/// Sub-100us deterministic SAP streamer for offline benchmarks, E2E verification, and CI.
pub struct MockFastEngine;

impl InferenceEngine for MockFastEngine {
    fn name(&self) -> &'static str {
        "mock_fast"
    }

    fn capabilities(&self) -> serde_json::Value {
        serde_json::json!({
            "engine": "mock_fast",
            "runtime": "rust_native",
            "streaming": true,
            "zdr": true
        })
    }

    fn stream_sap(
        &self,
        req: FrameInferenceInput,
        tx: mpsc::UnboundedSender<Result<String>>,
    ) -> BoxFuture<'static, Result<()>> {
        Box::pin(async move {
            let chunks: Vec<String> = match req.meta.step {
                1 => vec![
                    "c 420 52; ".into(),
                    "t \"https://github.com/openskydive\"; ".into(),
                    "k enter".into(),
                ],
                2 => vec!["c 520 340; ".into(), "w 25".into()],
                _ => {
                    let safe = req.instruction.replace('"', "'");
                    let short: String = safe.chars().take(80).collect();
                    vec![format!("done \"Completed: {short}\"")]
                }
            };
            for chunk in chunks {
                if tx.send(Ok(chunk)).is_err() {
                    break;
                }
            }
            Ok(())
        })
    }
}

/// Pooled HTTP/2 streaming proxy for native C++/CUDA/Vulkan inference servers:
/// - llama.cpp (`llama-server --port 8080 --ctx-size 8192`)
/// - vLLM / SGLang (`--enable-prefix-caching`)
/// Keeps the system prompt byte-identical + sets `cache_prompt: true` and `store: false` for ZDR.
pub struct UpstreamVlmProxyEngine {
    upstream_url: String,
    api_key_env: String,
    client: reqwest::Client,
}

impl UpstreamVlmProxyEngine {
    pub fn new(upstream_url: impl Into<String>, api_key_env: impl Into<String>) -> Result<Self> {
        let mut url = upstream_url.into().trim_end_matches('/').to_string();
        if !url.ends_with("/v1/chat/completions") {
            url.push_str("/v1/chat/completions");
        }
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            upstream_url: url,
            api_key_env: api_key_env.into(),
            client,
        })
    }
}

impl InferenceEngine for UpstreamVlmProxyEngine {
    fn name(&self) -> &'static str {
        "upstream_proxy"
    }

    fn capabilities(&self) -> serde_json::Value {
        serde_json::json!({
            "engine": "upstream_proxy",
            "runtime": "rust_http2",
            "upstream": self.upstream_url,
            "streaming": true,
            "zdr": true
        })
    }

    fn stream_sap(
        &self,
        req: FrameInferenceInput,
        tx: mpsc::UnboundedSender<Result<String>>,
    ) -> BoxFuture<'static, Result<()>> {
        let client = self.client.clone();
        let url = self.upstream_url.clone();
        let key_env = self.api_key_env.clone();

        Box::pin(async move {
            let mut b64 = String::with_capacity((req.jpeg_bytes.len() * 4) / 3 + 32);
            b64.push_str("data:image/jpeg;base64,");
            B64.encode_string(&req.jpeg_bytes, &mut b64);

            let user_text = build_user_prompt(&req);
            let payload = serde_json::json!({
                "model": req.model,
                "stream": true,
                "store": false,
                "cache_prompt": true,
                "max_tokens": req.max_tokens,
                "temperature": req.temperature,
                "messages": [
                    { "role": "system", "content": req.system_prompt },
                    {
                        "role": "user",
                        "content": [
                            { "type": "text", "text": user_text },
                            { "type": "image_url", "image_url": { "url": b64, "detail": "low" } }
                        ]
                    }
                ]
            });

            let body = serde_json::to_vec(&payload)?;
            b64.zeroize();

            let mut rb = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("X-ZDR-Policy", "strict")
                .header("X-Zero-Data-Retention", "true");

            if let Ok(key) = std::env::var(&key_env) {
                if !key.trim().is_empty() {
                    rb = rb.bearer_auth(key.trim());
                }
            }

            let resp = rb
                .body(body)
                .send()
                .await
                .with_context(|| format!("upstream VLM request failed to {url}"))?;

            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                bail!("upstream returned HTTP {status}: {text}");
            }

            let mut stream = resp.bytes_stream();
            let mut sse_buf = String::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                sse_buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = sse_buf.find('\n') {
                    let line = sse_buf[..pos].trim().to_string();
                    sse_buf.drain(..=pos);
                    if let Some(data) = line.strip_prefix("data:") {
                        let data = data.trim();
                        if data == "[DONE]" {
                            return Ok(());
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                            if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                                if !delta.is_empty() && tx.send(Ok(delta.to_string())).is_err() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

pub fn create_engine(kind: &str, upstream_url: Option<&str>) -> Result<Arc<dyn InferenceEngine>> {
    match kind.to_ascii_lowercase().as_str() {
        "mock" | "mock_fast" => Ok(Arc::new(MockFastEngine)),
        "llamacpp" | "llama_server" | "vllm" | "sglang" | "upstream_proxy" | "proxy" => {
            let url = upstream_url
                .filter(|s| !s.is_empty())
                .unwrap_or("http://127.0.0.1:8080");
            Ok(Arc::new(UpstreamVlmProxyEngine::new(
                url,
                "OPENSKYDIVE_UPSTREAM_API_KEY",
            )?))
        }
        other => bail!("unsupported engine `{other}`"),
    }
}
