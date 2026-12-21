use crate::config::{InferenceBackendKind, InferenceConfig};
use crate::protocol::{ActionBatch, COMPACT_SAP_SYSTEM_PROMPT, parse_model_output};
use crate::zdr::{EphemeralBuffer, EphemeralText, Rect, ZdrAuditLedger};
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use zeroize::Zeroize;

#[derive(Debug, Clone, Serialize)]
pub struct FrameMeta {
    pub step: usize,
    pub screen_width: u32,
    pub screen_height: u32,
    pub frame_width: u32,
    pub frame_height: u32,
    pub roi: Option<Rect>,
    pub changed_ratio: f32,
    pub redacted_regions: usize,
}

pub struct InferenceRequest<'a> {
    pub session_id: &'a str,
    pub instruction: &'a EphemeralText,
    pub steering: Option<&'a EphemeralText>,
    pub frame_jpeg: &'a EphemeralBuffer,
    pub meta: FrameMeta,
    pub history_summary: &'a [String],
    pub require_zdr_attestation: bool,
}

#[derive(Debug, Clone)]
pub struct InferenceResponse {
    pub batch: ActionBatch,
    pub raw_output: String,
    pub ttft_ms: f64,
    pub total_ms: f64,
    pub server_zdr_verified: bool,
    pub bytes_sent: usize,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait InferenceClient: Send + Sync {
    fn infer<'a>(&'a self, req: InferenceRequest<'a>) -> BoxFuture<'a, Result<InferenceResponse>>;

    /// Streaming inference: emits completed `;`-terminated SAP action batches incrementally
    /// as deltas arrive so the agent acts immediately at TTFT without waiting for full decode.
    fn infer_streaming<'a>(
        &'a self,
        req: InferenceRequest<'a>,
        action_tx: mpsc::UnboundedSender<ActionBatch>,
    ) -> BoxFuture<'a, Result<InferenceResponse>> {
        Box::pin(async move {
            let resp = self.infer(req).await?;
            let _ = action_tx.send(resp.batch.clone());
            Ok(resp)
        })
    }

    fn backend_name(&self) -> &'static str;
}

pub fn build_inference_client(
    cfg: &InferenceConfig,
    ledger: Arc<ZdrAuditLedger>,
) -> Result<Arc<dyn InferenceClient>> {
    match cfg.backend {
        InferenceBackendKind::BinaryWs => {
            Ok(Arc::new(BinaryWsBackend::new(cfg.clone(), ledger)))
        }
        InferenceBackendKind::OpenaiCompat => {
            Ok(Arc::new(OpenAiCompatBackend::new(cfg.clone(), ledger)?))
        }
        InferenceBackendKind::MockFast => Ok(Arc::new(MockFastBackend::new(ledger))),
    }
}

/// Ultra-fast persistent binary WebSocket inference client.
/// Wire format (client -> server):
///   [4-byte little-endian metadata JSON length][UTF-8 metadata JSON][raw JPEG bytes]
/// Eliminates base64 (+33% payload bloat) and HTTP/TLS handshake overhead per turn.
pub struct BinaryWsBackend {
    cfg: InferenceConfig,
    ledger: Arc<ZdrAuditLedger>,
    conn: Mutex<Option<WsConn>>,
    server_zdr_verified: AtomicBool,
}

type WsConn = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Serialize)]
struct WsFrameHeader<'a> {
    session_id: &'a str,
    model: &'a str,
    system_prompt: &'a str,
    instruction: &'a str,
    steering: Option<&'a str>,
    history: &'a [String],
    meta: &'a FrameMeta,
    max_tokens: u32,
    temperature: f32,
    zero_data_retention: bool,
    use_compact_sap: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsServerMsg {
    ZdrAttest {
        zero_data_retention: bool,
        #[serde(default)]
        disk_writes: bool,
    },
    Delta {
        text: String,
    },
    Done {
        text: Option<String>,
        ttft_ms: Option<f64>,
        total_ms: Option<f64>,
        #[serde(default)]
        zero_data_retention: bool,
    },
    Error {
        message: String,
    },
}

impl BinaryWsBackend {
    pub fn new(cfg: InferenceConfig, ledger: Arc<ZdrAuditLedger>) -> Self {
        Self {
            cfg,
            ledger,
            conn: Mutex::new(None),
            server_zdr_verified: AtomicBool::new(false),
        }
    }

    async fn infer_inner(
        &self,
        req: InferenceRequest<'_>,
        action_tx: Option<mpsc::UnboundedSender<ActionBatch>>,
    ) -> Result<InferenceResponse> {
        let t0 = Instant::now();
        let mut guard = self.conn.lock().await;
        self.ensure_connected(&mut guard).await?;

        if req.require_zdr_attestation && !self.server_zdr_verified.load(Ordering::Relaxed) {
            bail!("server failed Zero-Data-Retention attestation check");
        }

        let header = WsFrameHeader {
            session_id: req.session_id,
            model: &self.cfg.model,
            system_prompt: COMPACT_SAP_SYSTEM_PROMPT,
            instruction: req.instruction.as_str(),
            steering: req.steering.map(|s| s.as_str()),
            history: req.history_summary,
            meta: &req.meta,
            max_tokens: self.cfg.max_tokens,
            temperature: self.cfg.temperature,
            zero_data_retention: true,
            use_compact_sap: self.cfg.use_compact_sap,
        };

        let mut header_bytes = serde_json::to_vec(&header)?;
        let header_len = header_bytes.len() as u32;
        let jpeg_slice = req.frame_jpeg.as_slice();
        let total_len = 4 + header_bytes.len() + jpeg_slice.len();

        let mut packet = Vec::with_capacity(total_len);
        packet.extend_from_slice(&header_len.to_le_bytes());
        packet.extend_from_slice(&header_bytes);
        packet.extend_from_slice(jpeg_slice);
        header_bytes.zeroize();

        let bytes_sent = packet.len();
        self.ledger.record_transmitted(bytes_sent);

        let ws = guard.as_mut().expect("ws connected");
        let send_res = ws.send(Message::Binary(packet.into())).await;
        if let Err(e) = send_res {
            *guard = None;
            return Err(e).context("failed to send binary frame over WebSocket");
        }

        let mut assembled = String::new();
        let mut stream_cursor = 0usize;
        let mut streamed_any = false;
        let mut first_token_ms: Option<f64> = None;
        let server_total_ms: Option<f64>;
        let deadline = Duration::from_millis(self.cfg.request_timeout_ms);

        loop {
            let msg = tokio::time::timeout(deadline, ws.next())
                .await
                .context("inference timed out waiting for WebSocket response")?;

            let Some(frame) = msg else {
                *guard = None;
                bail!("binary_ws connection closed by server");
            };

            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    *guard = None;
                    return Err(e).context("binary_ws read error");
                }
            };

            match frame {
                Message::Text(txt) => {
                    let parsed: WsServerMsg = serde_json::from_str(&txt)
                        .with_context(|| format!("invalid server WS JSON: {txt}"))?;
                    match parsed {
                        WsServerMsg::ZdrAttest {
                            zero_data_retention,
                            disk_writes,
                        } => {
                            let verified = zero_data_retention && !disk_writes;
                            self.server_zdr_verified.store(verified, Ordering::Relaxed);
                            self.ledger
                                .server_zdr_verified
                                .store(verified, Ordering::Relaxed);
                        }
                        WsServerMsg::Delta { text } => {
                            if first_token_ms.is_none() {
                                first_token_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                            assembled.push_str(&text);
                            if let Some(tx) = &action_tx {
                                while let Some((stmt, next_idx)) =
                                    take_completed_sap_statement(&assembled, stream_cursor)
                                {
                                    stream_cursor = next_idx;
                                    if let Ok(partial) = parse_model_output(stmt) {
                                        streamed_any = true;
                                        let _ = tx.send(partial);
                                    }
                                }
                            }
                        }
                        WsServerMsg::Done {
                            text,
                            ttft_ms,
                            total_ms,
                            zero_data_retention,
                        } => {
                            if zero_data_retention {
                                self.server_zdr_verified.store(true, Ordering::Relaxed);
                                self.ledger
                                    .server_zdr_verified
                                    .store(true, Ordering::Relaxed);
                            }
                            if let Some(full) = text {
                                if assembled.is_empty() {
                                    assembled = full;
                                }
                            }
                            if first_token_ms.is_none() {
                                first_token_ms =
                                    ttft_ms.or(Some(t0.elapsed().as_secs_f64() * 1000.0));
                            }
                            server_total_ms = total_ms;
                            break;
                        }
                        WsServerMsg::Error { message } => {
                            bail!("inference server error: {message}");
                        }
                    }
                }
                Message::Close(_) => {
                    *guard = None;
                    bail!("binary_ws server sent Close frame");
                }
                Message::Ping(p) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                _ => {}
            }
        }

        let total_ms = server_total_ms.unwrap_or_else(|| t0.elapsed().as_secs_f64() * 1000.0);
        let ttft_ms = first_token_ms.unwrap_or(total_ms);
        let batch = parse_model_output(&assembled)
            .with_context(|| format!("failed to parse model SAP output: `{assembled}`"))?;

        if let Some(tx) = &action_tx {
            if !streamed_any {
                let _ = tx.send(batch.clone());
            } else if stream_cursor < assembled.len() {
                let tail = assembled[stream_cursor..].trim();
                if !tail.is_empty() {
                    if let Ok(tail_batch) = parse_model_output(tail) {
                        let _ = tx.send(tail_batch);
                    }
                }
            }
        }

        Ok(InferenceResponse {
            batch,
            raw_output: assembled,
            ttft_ms,
            total_ms,
            server_zdr_verified: self.server_zdr_verified.load(Ordering::Relaxed),
            bytes_sent,
        })
    }

    async fn ensure_connected(&self, guard: &mut Option<WsConn>) -> Result<()> {
        if guard.is_some() {
            return Ok(());
        }
        let timeout = Duration::from_millis(self.cfg.request_timeout_ms);
        let (mut ws, resp) = tokio::time::timeout(timeout, connect_async(&self.cfg.endpoint))
            .await
            .context("binary WebSocket connect timed out")?
            .with_context(|| format!("failed to connect to binary_ws endpoint {}", self.cfg.endpoint))?;

        // Check HTTP upgrade header for ZDR attestation if present
        let header_zdr = resp
            .headers()
            .get("x-zdr-mode")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("strict"))
            .unwrap_or(false);
        if header_zdr {
            self.server_zdr_verified.store(true, Ordering::Relaxed);
            self.ledger
                .server_zdr_verified
                .store(true, Ordering::Relaxed);
        }

        // Consume optional immediate zdr_attest greeting frame without blocking long
        if let Ok(Some(Ok(Message::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(120), ws.next()).await
        {
            if let Ok(WsServerMsg::ZdrAttest {
                zero_data_retention,
                disk_writes,
            }) = serde_json::from_str::<WsServerMsg>(&txt)
            {
                let verified = zero_data_retention && !disk_writes;
                self.server_zdr_verified.store(verified, Ordering::Relaxed);
                self.ledger
                    .server_zdr_verified
                    .store(verified, Ordering::Relaxed);
            }
        }

        *guard = Some(ws);
        Ok(())
    }
}

impl InferenceClient for BinaryWsBackend {
    fn infer<'a>(&'a self, req: InferenceRequest<'a>) -> BoxFuture<'a, Result<InferenceResponse>> {
        Box::pin(async move { self.infer_inner(req, None).await })
    }

    fn infer_streaming<'a>(
        &'a self,
        req: InferenceRequest<'a>,
        action_tx: mpsc::UnboundedSender<ActionBatch>,
    ) -> BoxFuture<'a, Result<InferenceResponse>> {
        Box::pin(async move { self.infer_inner(req, Some(action_tx)).await })
    }

    fn backend_name(&self) -> &'static str {
        "binary_ws"
    }
}

/// Extract one complete `;`- or `\n`-terminated SAP statement starting at `from`, respecting quotes.
fn take_completed_sap_statement(buf: &str, from: usize) -> Option<(&str, usize)> {
    let slice = buf.get(from..)?;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in slice.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && (ch == ';' || ch == '\n') {
            let stmt = slice[..idx].trim();
            let next = from + idx + ch.len_utf8();
            if !stmt.is_empty() {
                return Some((stmt, next));
            }
            return take_completed_sap_statement(buf, next);
        }
    }
    None
}

/// Pooled HTTP/2 streaming client for OpenAI-compatible VLM servers (vLLM, SGLang, OpenAI ZDR, Ollama).
/// Sends strict Zero-Data-Retention headers and keeps the system prompt byte-identical for KV caching.
pub struct OpenAiCompatBackend {
    cfg: InferenceConfig,
    client: reqwest::Client,
    ledger: Arc<ZdrAuditLedger>,
}

impl OpenAiCompatBackend {
    pub fn new(cfg: InferenceConfig, ledger: Arc<ZdrAuditLedger>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(4)
            .tcp_nodelay(true)
            .timeout(Duration::from_millis(cfg.request_timeout_ms))
            .build()?;
        Ok(Self {
            cfg,
            client,
            ledger,
        })
    }
}

impl InferenceClient for OpenAiCompatBackend {
    fn infer<'a>(&'a self, req: InferenceRequest<'a>) -> BoxFuture<'a, Result<InferenceResponse>> {
        Box::pin(async move {
            let t0 = Instant::now();
            let mut b64_img = String::with_capacity((req.frame_jpeg.len() * 4) / 3 + 32);
            b64_img.push_str("data:image/jpeg;base64,");
            B64.encode_string(req.frame_jpeg.as_slice(), &mut b64_img);

            let mut user_prompt = format!(
                "Task: {}\nStep: {} | Screen: {}x{} | Frame: {}x{}{}",
                req.instruction.as_str(),
                req.meta.step,
                req.meta.screen_width,
                req.meta.screen_height,
                req.meta.frame_width,
                req.meta.frame_height,
                req.meta
                    .roi
                    .map(|r| format!(" | ROI: {},{} {}x{}", r.x, r.y, r.width, r.height))
                    .unwrap_or_default()
            );
            if let Some(steer) = req.steering {
                user_prompt.push_str("\nLive user steering: ");
                user_prompt.push_str(steer.as_str());
            }
            if !req.history_summary.is_empty() {
                user_prompt.push_str("\nRecent actions: ");
                user_prompt.push_str(&req.history_summary.join(" -> "));
            }

            let detail = if self.cfg.vision_detail.trim().is_empty() {
                "auto"
            } else {
                self.cfg.vision_detail.trim()
            };

            let body = serde_json::json!({
                "model": self.cfg.model,
                "stream": true,
                "store": false,
                "max_tokens": self.cfg.max_tokens,
                "temperature": self.cfg.temperature,
                "messages": [
                    {
                        "role": "system",
                        "content": COMPACT_SAP_SYSTEM_PROMPT
                    },
                    {
                        "role": "user",
                        "content": [
                            { "type": "text", "text": user_prompt },
                            { "type": "image_url", "image_url": { "url": b64_img, "detail": detail } }
                        ]
                    }
                ]
            });

            let payload = serde_json::to_vec(&body)?;
            b64_img.zeroize();
            user_prompt.zeroize();

            let bytes_sent = payload.len();
            self.ledger.record_transmitted(bytes_sent);

            let mut rb = self
                .client
                .post(&self.cfg.http_endpoint)
                .header("Content-Type", "application/json");

            if self.cfg.http_endpoint.contains("127.0.0.1") || self.cfg.http_endpoint.contains("localhost") {
                rb = rb
                    .header("X-ZDR-Policy", "strict")
                    .header("X-Zero-Data-Retention", "true");
            }

            let api_key = std::env::var(&self.cfg.api_key_env)
                .ok()
                .filter(|k| !k.trim().is_empty())
                .or_else(|| {
                    std::env::var("OPENAI_API_KEY")
                        .ok()
                        .filter(|k| !k.trim().is_empty())
                });

            if let Some(key) = api_key {
                rb = rb.bearer_auth(key.trim());
            }

            let resp = rb.body(payload).send().await.with_context(|| {
                format!(
                    "HTTP inference request failed to {}",
                    self.cfg.http_endpoint
                )
            })?;

            let status = resp.status();
            let hdr_zdr = resp
                .headers()
                .get("x-zdr-mode")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("strict"))
                .unwrap_or(false);

            if hdr_zdr {
                self.ledger
                    .server_zdr_verified
                    .store(true, Ordering::Relaxed);
            } else if req.require_zdr_attestation {
                bail!("HTTP inference endpoint did not return X-ZDR-Mode: strict");
            }

            if !status.is_success() {
                let err_text = resp.text().await.unwrap_or_default();
                bail!("inference endpoint returned HTTP {status}: {err_text}");
            }

            let mut stream = resp.bytes_stream();
            let mut sse_buf = String::new();
            let mut assembled = String::new();
            let mut ttft_ms: Option<f64> = None;

            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                let text = String::from_utf8_lossy(&chunk);
                sse_buf.push_str(&text);

                while let Some(pos) = sse_buf.find('\n') {
                    let line = sse_buf[..pos].trim().to_string();
                    sse_buf.drain(..=pos);
                    if let Some(data) = line.strip_prefix("data:") {
                        let data = data.trim();
                        if data == "[DONE]" {
                            break;
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                            if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                                if !delta.is_empty() {
                                    if ttft_ms.is_none() {
                                        ttft_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                                    }
                                    assembled.push_str(delta);
                                }
                            }
                        }
                    }
                }
            }

            let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let batch = parse_model_output(&assembled)
                .with_context(|| format!("failed to parse OpenAI-compat SAP output: `{assembled}`"))?;

            Ok(InferenceResponse {
                batch,
                raw_output: assembled,
                ttft_ms: ttft_ms.unwrap_or(total_ms),
                total_ms,
                server_zdr_verified: hdr_zdr,
                bytes_sent,
            })
        })
    }

    fn backend_name(&self) -> &'static str {
        "openai_compat"
    }
}

/// Deterministic sub-millisecond local engine for offline testing and pipeline benchmarking.
pub struct MockFastBackend {
    ledger: Arc<ZdrAuditLedger>,
}

impl MockFastBackend {
    pub fn new(ledger: Arc<ZdrAuditLedger>) -> Self {
        ledger.server_zdr_verified.store(true, Ordering::Relaxed);
        Self { ledger }
    }
}

impl InferenceClient for MockFastBackend {
    fn infer<'a>(&'a self, req: InferenceRequest<'a>) -> BoxFuture<'a, Result<InferenceResponse>> {
        Box::pin(async move {
            let t0 = Instant::now();
            self.ledger.record_transmitted(req.frame_jpeg.len());
            let raw = match req.meta.step {
                1 => r#"c 420 52; t "https://github.com/openskydive"; k enter"#.to_string(),
                2 => r#"c 520 340; w 50"#.to_string(),
                _ => format!(
                    r#"done "MockFast completed task: {}""#,
                    req.instruction.as_str().replace('"', "'")
                ),
            };
            let batch = parse_model_output(&raw)?;
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            Ok(InferenceResponse {
                batch,
                raw_output: raw,
                ttft_ms: elapsed,
                total_ms: elapsed,
                server_zdr_verified: true,
                bytes_sent: req.frame_jpeg.len(),
            })
        })
    }

    fn backend_name(&self) -> &'static str {
        "mock_fast"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Action;

    #[tokio::test]
    async fn mock_fast_backend_parses_batched_sap_and_records_ledger() {
        let ledger = ZdrAuditLedger::new();
        let client = MockFastBackend::new(ledger.clone());
        let instr = EphemeralText::new("Open OpenSkydive repo");
        let jpeg = EphemeralBuffer::new(vec![0xFF, 0xD8, 0xFF, 0xD9], true, Some(ledger.clone()));

        let resp = client
            .infer(InferenceRequest {
                session_id: "test-session",
                instruction: &instr,
                steering: None,
                frame_jpeg: &jpeg,
                meta: FrameMeta {
                    step: 1,
                    screen_width: 1920,
                    screen_height: 1080,
                    frame_width: 1280,
                    frame_height: 720,
                    roi: None,
                    changed_ratio: 1.0,
                    redacted_regions: 0,
                },
                history_summary: &[],
                require_zdr_attestation: true,
            })
            .await
            .unwrap();

        assert!(resp.server_zdr_verified);
        assert_eq!(resp.batch.actions.len(), 3);
        assert!(matches!(resp.batch.actions[0], Action::Click { .. }));
        assert_eq!(ledger.snapshot().bytes_transmitted, 4);
    }
}
