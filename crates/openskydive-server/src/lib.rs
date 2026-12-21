pub mod engines;
pub mod zdr;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response, Sse, sse::Event};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use engines::{FrameInferenceInput, FrameMeta, InferenceEngine};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use zeroize::Zeroize;
use zdr::{ZdrServerLedger, scrub_vec};

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<dyn InferenceEngine>,
    pub ledger: Arc<ZdrServerLedger>,
}

pub fn build_router(engine: Arc<dyn InferenceEngine>, ledger: Arc<ZdrServerLedger>) -> Router {
    let state = AppState { engine, ledger };
    Router::new()
        .route("/healthz", get(healthz))
        .route("/zdr/attest", get(zdr_attest))
        .route("/ws/v1/stream", get(ws_handler))
        .route("/v1/chat/completions", post(openai_chat_completions))
        .layer(middleware::from_fn(enforce_zdr_headers))
        .with_state(state)
}

async fn enforce_zdr_headers(req: Request<axum::body::Body>, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("x-zdr-mode", HeaderValue::from_static("strict"));
    h.insert("x-disk-writes", HeaderValue::from_static("0"));
    h.insert(
        "cache-control",
        HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
    );
    h.insert("pragma", HeaderValue::from_static("no-cache"));
    resp
}

async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "zero_data_retention": true,
        "capabilities": state.engine.capabilities(),
    }))
}

async fn zdr_attest(State(state): State<AppState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "policy": "strict-zero-data-retention",
        "store": false,
        "logging_payloads": false,
        "disk_persistence": false,
        "ram_scrubbing": true,
        "capabilities": state.engine.capabilities(),
        "ledger": state.ledger.snapshot(),
    }))
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    let mut resp = ws.on_upgrade(move |socket| handle_ws(socket, state));
    resp.headers_mut()
        .insert("x-zdr-mode", HeaderValue::from_static("strict"));
    resp
}

#[derive(Deserialize)]
struct WsHeader {
    #[serde(default)]
    session_id: String,
    #[serde(default = "default_model")]
    model: String,
    #[serde(default)]
    system_prompt: String,
    #[serde(default)]
    instruction: String,
    steering: Option<String>,
    #[serde(default)]
    history: Vec<String>,
    meta: Option<FrameMeta>,
    #[serde(default = "default_max_tokens")]
    max_tokens: u32,
    #[serde(default)]
    temperature: f32,
}

fn default_model() -> String {
    "default".into()
}
fn default_max_tokens() -> u32 {
    64
}

async fn handle_ws(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    let attest = serde_json::json!({
        "type": "zdr_attest",
        "zero_data_retention": true,
        "disk_writes": false,
        "engine": state.engine.name(),
    })
    .to_string();

    if sender.send(Message::Text(attest.into())).await.is_err() {
        return;
    }

    while let Some(Ok(msg)) = receiver.next().await {
        match msg {
            Message::Binary(bytes) => {
                let t0 = Instant::now();
                let mut packet = bytes.to_vec();
                if packet.len() < 4 {
                    let n = scrub_vec(&mut packet);
                    state.ledger.record_frame(n, true);
                    let _ = sender
                        .send(Message::Text(
                            r#"{"type":"error","message":"truncated binary header"}"#.into(),
                        ))
                        .await;
                    continue;
                }

                let hlen = u32::from_le_bytes(packet[0..4].try_into().unwrap()) as usize;
                if 4 + hlen > packet.len() {
                    let n = scrub_vec(&mut packet);
                    state.ledger.record_frame(n, true);
                    let _ = sender
                        .send(Message::Text(
                            r#"{"type":"error","message":"invalid binary header length"}"#.into(),
                        ))
                        .await;
                    continue;
                }

                let header: WsHeader = match serde_json::from_slice(&packet[4..4 + hlen]) {
                    Ok(h) => h,
                    Err(e) => {
                        let n = scrub_vec(&mut packet);
                        state.ledger.record_frame(n, true);
                        let err = serde_json::json!({
                            "type": "error",
                            "message": format!("invalid header json: {e}")
                        })
                        .to_string();
                        let _ = sender.send(Message::Text(err.into())).await;
                        continue;
                    }
                };

                let jpeg_bytes = packet[4 + hlen..].to_vec();
                let scrubbed_pkt = scrub_vec(&mut packet);

                let req = FrameInferenceInput {
                    session_id: header.session_id,
                    model: header.model,
                    system_prompt: header.system_prompt,
                    instruction: header.instruction,
                    steering: header.steering,
                    history: header.history,
                    meta: header.meta.unwrap_or(FrameMeta {
                        step: 1,
                        screen_width: 1920,
                        screen_height: 1080,
                        frame_width: 1280,
                        frame_height: 720,
                        roi: None,
                    }),
                    jpeg_bytes,
                    max_tokens: header.max_tokens,
                    temperature: header.temperature,
                };

                let jpeg_len = req.jpeg_bytes.len();
                let (tx, mut rx) = mpsc::unbounded_channel();
                let engine = state.engine.clone();
                let infer_task = tokio::spawn(async move { engine.stream_sap(req, tx).await });

                let mut ttft_ms: Option<f64> = None;
                let mut assembled = String::new();
                let mut err_msg: Option<String> = None;

                while let Some(item) = rx.recv().await {
                    match item {
                        Ok(delta) => {
                            if ttft_ms.is_none() {
                                ttft_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                            assembled.push_str(&delta);
                            let msg_json = serde_json::json!({
                                "type": "delta",
                                "text": delta
                            })
                            .to_string();
                            if sender.send(Message::Text(msg_json.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            err_msg = Some(format!("{e:#}"));
                            break;
                        }
                    }
                }

                if let Ok(Err(e)) = infer_task.await {
                    if err_msg.is_none() {
                        err_msg = Some(format!("{e:#}"));
                    }
                }

                state.ledger.record_frame(scrubbed_pkt + jpeg_len, true);

                if let Some(msg) = err_msg {
                    let err_json = serde_json::json!({ "type": "error", "message": msg }).to_string();
                    let _ = sender.send(Message::Text(err_json.into())).await;
                } else {
                    let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let done_json = serde_json::json!({
                        "type": "done",
                        "text": assembled,
                        "ttft_ms": ttft_ms.unwrap_or(total_ms),
                        "total_ms": total_ms,
                        "zero_data_retention": true,
                    })
                    .to_string();
                    if sender.send(Message::Text(done_json.into())).await.is_err() {
                        break;
                    }
                }
            }
            Message::Ping(p) => {
                if sender.send(Message::Pong(p)).await.is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

async fn openai_chat_completions(State(state): State<AppState>, body: Bytes) -> Response {
    let mut raw = body.to_vec();
    let payload: serde_json::Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => {
            let n = scrub_vec(&mut raw);
            state.ledger.record_frame(n, false);
            return (StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")).into_response();
        }
    };
    let scrubbed_raw = scrub_vec(&mut raw);

    let mut sys_prompt = String::new();
    let mut user_text = String::new();
    let mut jpeg_bytes = Vec::new();

    if let Some(msgs) = payload["messages"].as_array() {
        for msg in msgs {
            let role = msg["role"].as_str().unwrap_or("");
            if role == "system" {
                if let Some(s) = msg["content"].as_str() {
                    sys_prompt = s.to_string();
                }
            } else if role == "user" {
                if let Some(s) = msg["content"].as_str() {
                    user_text.push_str(s);
                } else if let Some(arr) = msg["content"].as_array() {
                    for item in arr {
                        match item["type"].as_str() {
                            Some("text") => {
                                if let Some(t) = item["text"].as_str() {
                                    user_text.push_str(t);
                                }
                            }
                            Some("image_url") => {
                                if let Some(url) = item["image_url"]["url"].as_str() {
                                    if let Some((_, b64_part)) = url.split_once(',') {
                                        if let Ok(decoded) = B64.decode(b64_part) {
                                            jpeg_bytes = decoded;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let jpeg_len = jpeg_bytes.len();
    let stream_mode = payload["stream"].as_bool().unwrap_or(false);
    let req = FrameInferenceInput {
        session_id: "http".into(),
        model: payload["model"].as_str().unwrap_or("default").to_string(),
        system_prompt: sys_prompt,
        instruction: user_text,
        steering: None,
        history: Vec::new(),
        meta: FrameMeta {
            step: 1,
            screen_width: 1920,
            screen_height: 1080,
            frame_width: 1280,
            frame_height: 720,
            roi: None,
        },
        jpeg_bytes,
        max_tokens: payload["max_tokens"].as_u64().unwrap_or(64) as u32,
        temperature: payload["temperature"].as_f64().unwrap_or(0.0) as f32,
    };

    state.ledger.record_frame(scrubbed_raw + jpeg_len, false);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let engine = state.engine.clone();
    tokio::spawn(async move {
        let _ = engine.stream_sap(req, tx).await;
    });

    if stream_mode {
        let s = async_stream_sse(rx);
        return Sse::new(s).into_response();
    }

    let mut out = String::new();
    while let Some(item) = rx.recv().await {
        if let Ok(delta) = item {
            out.push_str(&delta);
        }
    }
    let mut resp_text = out;
    let body = Json(serde_json::json!({
        "id": "zdr-ephemeral",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": resp_text },
            "finish_reason": "stop"
        }]
    }))
    .into_response();
    resp_text.zeroize();
    body
}

fn async_stream_sse(
    rx: mpsc::UnboundedReceiver<anyhow::Result<String>>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold((Some(rx), false), |(maybe_rx, sent_done)| async move {
        if sent_done {
            return None;
        }
        let mut rx = maybe_rx?;
        match rx.recv().await {
            Some(Ok(delta)) => {
                let chunk = serde_json::json!({
                    "id": "zdr-ephemeral",
                    "object": "chat.completion.chunk",
                    "choices": [{ "index": 0, "delta": { "content": delta } }]
                })
                .to_string();
                Some((Ok(Event::default().data(chunk)), (Some(rx), false)))
            }
            Some(Err(_)) | None => {
                Some((Ok(Event::default().data("[DONE]")), (None, true)))
            }
        }
    })
}
