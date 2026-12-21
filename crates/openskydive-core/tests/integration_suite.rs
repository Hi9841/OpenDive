use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use openskydive_core::capture::{ScreenCapturer, SyntheticCapturer};
use openskydive_core::config::{AppConfig, ExecutionMode, InferenceBackendKind, InferenceConfig};
use openskydive_core::inference::{
    FrameMeta, InferenceClient, InferenceRequest, InferenceResponse, build_inference_client,
};
use openskydive_core::plugins::PluginRunner;
use openskydive_core::protocol::{Action, ActionBatch, CoordSpace, parse_model_output};
use openskydive_core::zdr::{EphemeralBuffer, EphemeralText, ZdrAuditLedger};
use openskydive_core::{AgentEvent, AgentOrchestrator};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct MockServerState {
    require_zdr_attest: bool,
    seen_headers: Arc<Mutex<Vec<(String, String)>>>,
    ws_packets: Arc<AtomicUsize>,
    http_requests: Arc<AtomicUsize>,
}

async fn spawn_mock_inference_server(require_zdr_attest: bool) -> (String, MockServerState) {
    let state = MockServerState {
        require_zdr_attest,
        ..Default::default()
    };
    let app = Router::new()
        .route("/ws/v1/stream", get(ws_handler))
        .route("/v1/chat/completions", post(http_handler))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, state)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<MockServerState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(mut socket: WebSocket, state: MockServerState) {
    if state.require_zdr_attest {
        let _ = socket
            .send(Message::Text(
                r#"{"type":"zdr_attest","zero_data_retention":true,"disk_writes":false}"#.into(),
            ))
            .await;
    }

    while let Some(Ok(msg)) = socket.next().await {
        if let Message::Binary(bytes) = msg {
            state.ws_packets.fetch_add(1, Ordering::Relaxed);
            assert!(bytes.len() > 4);
            let hlen = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
            let header: Value = serde_json::from_slice(&bytes[4..4 + hlen]).unwrap();
            let jpeg = &bytes[4 + hlen..];
            assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "must receive raw JPEG bytes");
            assert_eq!(header["zero_data_retention"], true);

            let _ = socket
                .send(Message::Text(r#"{"type":"delta","text":"c 120 80; "}"#.into()))
                .await;
            let _ = socket
                .send(Message::Text(
                    r#"{"type":"delta","text":"t \"ok\""}"#.into(),
                ))
                .await;
            let _ = socket
                .send(Message::Text(
                    r#"{"type":"done","zero_data_retention":true}"#.into(),
                ))
                .await;
        }
    }
}

async fn http_handler(
    State(state): State<MockServerState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    state.http_requests.fetch_add(1, Ordering::Relaxed);
    {
        let mut guard = state.seen_headers.lock().await;
        for (k, v) in headers.iter() {
            if let Ok(s) = v.to_str() {
                guard.push((k.as_str().to_ascii_lowercase(), s.to_string()));
            }
        }
    }
    assert_eq!(body["store"], false, "OpenAI-compat must enforce store=false");

    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"c 250 300; \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"k enter\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    let mut resp = Response::new(axum::body::Body::from(sse));
    resp.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    if state.require_zdr_attest {
        resp.headers_mut().insert(
            "x-zdr-mode",
            axum::http::HeaderValue::from_static("strict"),
        );
    }
    resp
}

#[test]
fn all_shipped_toml_profiles_parse_and_validate() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().unwrap().parent().unwrap();
    let profiles = [
        root.join("configs/openskydive.default.toml"),
        root.join("configs/profiles/guide-only.toml"),
        root.join("configs/profiles/vllm-local-gpu.toml"),
        root.join("configs/profiles/openai-zdr.toml"),
    ];
    for p in profiles {
        let cfg = AppConfig::from_toml_file(&p)
            .unwrap_or_else(|e| panic!("profile {} failed: {e:#}", p.display()));
        assert!(cfg.privacy.zero_data_retention);
        assert!(cfg.privacy.forbid_disk_writes);
    }
}

#[test]
fn config_validation_rejects_invalid_values() {
    let mut cfg = AppConfig::default();
    cfg.capture.target_width = 100;
    assert!(cfg.validate().is_err());

    let mut cfg2 = AppConfig::default();
    cfg2.capture.jpeg_quality = 101;
    assert!(cfg2.validate().is_err());

    let mut cfg3 = AppConfig::default();
    cfg3.safety.max_batch_actions = 0;
    assert!(cfg3.validate().is_err());
}

#[test]
fn sap_parser_handles_all_commands_and_rejects_malformed() {
    let raw = r#"
        # comment line
        c 100 200; dc 300 400; rc 50 60; mc 70 80;
        m 10 20; d 10 20 500 600;
        t "hello \"world\"; semi"; k ctrl+l; s 0 -120; w 50; p 900 100 "Save";
        ask "Proceed?"; done "All set"
    "#;
    let batch = parse_model_output(raw).unwrap();
    assert_eq!(batch.actions.len(), 13);
    assert_eq!(
        batch.actions[6],
        Action::Type {
            text: "hello \"world\"; semi".into()
        }
    );
    assert!(parse_model_output("").is_err());
    assert!(parse_model_output("unknown_op 1 2").is_err());
    assert!(parse_model_output(r#"t "unterminated"#).is_err());
}

#[tokio::test]
async fn binary_ws_backend_streams_raw_jpeg_and_enforces_zdr_attestation() {
    let (addr, state) = spawn_mock_inference_server(true).await;
    let ledger = ZdrAuditLedger::new();
    let mut cfg = InferenceConfig::default();
    cfg.backend = InferenceBackendKind::BinaryWs;
    cfg.endpoint = format!("ws://{addr}/ws/v1/stream");

    let client = build_inference_client(&cfg, ledger.clone()).unwrap();
    let instr = EphemeralText::new("Click button");
    let jpeg = EphemeralBuffer::new(vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9], true, Some(ledger.clone()));

    let resp = client
        .infer(InferenceRequest {
            session_id: "int-ws",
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
                changed_ratio: 0.5,
                redacted_regions: 1,
            },
            history_summary: &[],
            require_zdr_attestation: true,
        })
        .await
        .unwrap();

    assert!(resp.server_zdr_verified);
    assert_eq!(resp.batch.actions.len(), 2);
    assert_eq!(state.ws_packets.load(Ordering::Relaxed), 1);

    // Without ZDR attestation when required, BinaryWsBackend must refuse to send frames
    let (bad_addr, bad_state) = spawn_mock_inference_server(false).await;
    let mut bad_cfg = InferenceConfig::default();
    bad_cfg.backend = InferenceBackendKind::BinaryWs;
    bad_cfg.endpoint = format!("ws://{bad_addr}/ws/v1/stream");
    let bad_client = build_inference_client(&bad_cfg, ZdrAuditLedger::new()).unwrap();
    let err = bad_client
        .infer(InferenceRequest {
            session_id: "int-ws-bad",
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
        .unwrap_err();
    assert!(err.to_string().contains("Zero-Data-Retention"));
    assert_eq!(bad_state.ws_packets.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn openai_compat_backend_streams_sse_and_sends_zdr_headers() {
    let (addr, state) = spawn_mock_inference_server(true).await;
    let ledger = ZdrAuditLedger::new();
    let mut cfg = InferenceConfig::default();
    cfg.backend = InferenceBackendKind::OpenaiCompat;
    cfg.http_endpoint = format!("http://{addr}/v1/chat/completions");

    let client = build_inference_client(&cfg, ledger.clone()).unwrap();
    let instr = EphemeralText::new("Submit form");
    let steer = EphemeralText::new("Use second button");
    let jpeg = EphemeralBuffer::new(vec![0xFF, 0xD8, 0x01, 0xFF, 0xD9], true, Some(ledger.clone()));

    let resp = client
        .infer(InferenceRequest {
            session_id: "int-http",
            instruction: &instr,
            steering: Some(&steer),
            frame_jpeg: &jpeg,
            meta: FrameMeta {
                step: 2,
                screen_width: 1920,
                screen_height: 1080,
                frame_width: 1280,
                frame_height: 720,
                roi: None,
                changed_ratio: 0.25,
                redacted_regions: 0,
            },
            history_summary: &["c 10 10".into()],
            require_zdr_attestation: true,
        })
        .await
        .unwrap();

    assert!(resp.server_zdr_verified);
    assert_eq!(resp.batch.actions.len(), 2);
    assert_eq!(state.http_requests.load(Ordering::Relaxed), 1);

    let headers = state.seen_headers.lock().await;
    assert!(headers.iter().any(|(k, v)| k == "x-zdr-policy" && v == "strict"));
    assert!(headers.iter().any(|(k, v)| k == "x-zero-data-retention" && v == "true"));
}

#[tokio::test]
async fn plugin_runner_invokes_native_rust_guard_hook() {
    // Build & run the pure-Rust openskydive-guard binary via cargo/target
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().unwrap().parent().unwrap();
    let build = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["build", "-p", "openskydive-guard"])
        .output()
        .unwrap();
    assert!(build.status.success(), "openskydive-guard build failed");

    let exe_name = if cfg!(windows) {
        "openskydive-guard.exe"
    } else {
        "openskydive-guard"
    };
    let guard_bin = root.join("target/debug").join(exe_name);
    assert!(guard_bin.exists());

    let mut cfg = openskydive_core::config::PluginsConfig::default();
    cfg.before_action_hooks = vec![vec![guard_bin.to_string_lossy().into_owned()]];
    let runner = PluginRunner::new(cfg);

    let safe = vec![Action::Type {
        text: "echo hello".into(),
    }];
    assert!(runner.run_before_action(1, &safe).await.unwrap().allow);

    let blocked = vec![Action::Type {
        text: "sudo rm -rf /".into(),
    }];
    let res = runner.run_before_action(2, &blocked).await.unwrap();
    assert!(!res.allow);
    assert!(res.reason.unwrap_or_default().contains("openskydive-guard"));
}

#[tokio::test]
async fn binary_ws_streaming_emits_partial_sap_batches_incrementally() {
    let (addr, _state) = spawn_mock_inference_server(true).await;
    let ledger = ZdrAuditLedger::new();
    let mut cfg = InferenceConfig::default();
    cfg.backend = InferenceBackendKind::BinaryWs;
    cfg.endpoint = format!("ws://{addr}/ws/v1/stream");

    let client = build_inference_client(&cfg, ledger.clone()).unwrap();
    let instr = EphemeralText::new("Stream test");
    let jpeg = EphemeralBuffer::new(vec![0xFF, 0xD8, 0xAA, 0xFF, 0xD9], true, Some(ledger));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let resp = client
        .infer_streaming(
            InferenceRequest {
                session_id: "stream-ws",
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
            },
            tx,
        )
        .await
        .unwrap();

    assert_eq!(resp.batch.actions.len(), 2);
    let mut streamed_actions = Vec::new();
    while let Ok(b) = rx.try_recv() {
        streamed_actions.extend(b.actions);
    }
    assert_eq!(streamed_actions.len(), 2);
}

struct ScriptedBackend {
    steps: Arc<Mutex<Vec<String>>>,
    seen_steering: Arc<Mutex<Vec<String>>>,
}

impl InferenceClient for ScriptedBackend {
    fn infer<'a>(
        &'a self,
        req: InferenceRequest<'a>,
    ) -> openskydive_core::inference::BoxFuture<'a, anyhow::Result<InferenceResponse>> {
        Box::pin(async move {
            if let Some(s) = req.steering {
                self.seen_steering.lock().await.push(s.as_str().to_string());
            }
            let mut guard = self.steps.lock().await;
            let sap = if guard.is_empty() {
                r#"done "Finished scripted run""#.to_string()
            } else {
                guard.remove(0)
            };
            let batch = parse_model_output(&sap)?;
            Ok(InferenceResponse {
                batch,
                raw_output: sap,
                ttft_ms: 0.1,
                total_ms: 0.2,
                server_zdr_verified: true,
                bytes_sent: req.frame_jpeg.len(),
            })
        })
    }

    fn backend_name(&self) -> &'static str {
        "scripted_test"
    }
}

struct StaticCapturer {
    w: u32,
    h: u32,
}

impl ScreenCapturer for StaticCapturer {
    fn capture_rgba(
        &mut self,
        zeroize: bool,
        ledger: Option<Arc<ZdrAuditLedger>>,
    ) -> anyhow::Result<openskydive_core::capture::RawFrame> {
        Ok(openskydive_core::capture::RawFrame {
            width: self.w,
            height: self.h,
            rgba: EphemeralBuffer::new(vec![42u8; (self.w * self.h * 4) as usize], zeroize, ledger),
            captured_at: std::time::Instant::now(),
        })
    }

    fn screen_size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
}

#[tokio::test]
async fn orchestrator_supports_guide_mode_steering_safety_confirmation_and_idle_skip() {
    let mut cfg = AppConfig::default();
    cfg.general.mode = ExecutionMode::Guide;
    cfg.general.max_steps = 8;

    let ledger = ZdrAuditLedger::new();
    let seen_steering = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(ScriptedBackend {
        steps: Arc::new(Mutex::new(vec![
            r#"c 500 500"#.to_string(),
            r#"t "rm -rf /tmp/test""#.to_string(),
            r#"done "Confirmed and finished""#.to_string(),
        ])),
        seen_steering: seen_steering.clone(),
    });

    let orch = AgentOrchestrator::new(cfg, backend, ledger.clone());
    let handle = orch.handle();
    let mut rx = handle.subscribe();

    // Queue a live steering instruction before step 1
    handle.steer("Prefer dark mode button");

    let driver = tokio::spawn(async move {
        let mut guide_hints = 0usize;
        let mut confirmed = false;
        let mut completed = false;
        while let Ok(ev) = rx.recv().await {
            match ev {
                AgentEvent::GuideHint { .. } => guide_hints += 1,
                AgentEvent::SafetyConfirmationRequired { .. } => {
                    confirmed = true;
                    handle.respond_confirmation(true);
                }
                AgentEvent::Completed { .. } => {
                    completed = true;
                    break;
                }
                _ => {}
            }
        }
        (guide_hints, confirmed, completed)
    });

    let snap = orch
        .run_task(
            EphemeralText::new("Test HITL lifecycle"),
            Box::new(SyntheticCapturer::new(1280, 720)),
        )
        .await
        .unwrap();
    let (guide_hints, confirmed, completed) = driver.await.unwrap();

    assert!(completed);
    assert!(confirmed, "SafetyGate must trigger confirmation on `rm -rf`");
    assert!(guide_hints >= 1, "Guide mode must emit GuideHint events");
    assert_eq!(snap.disk_writes_performed, 0);
    assert_eq!(seen_steering.lock().await.as_slice(), &["Prefer dark mode button"]);

    // Verify idle-frame skipping with a completely static capturer
    let mut idle_cfg = AppConfig::default();
    idle_cfg.general.mode = ExecutionMode::DryRun;
    idle_cfg.general.max_steps = 4;
    idle_cfg.capture.poll_interval_ms = 5;
    let idle_backend = Arc::new(ScriptedBackend {
        steps: Arc::new(Mutex::new(vec![
            r#"c 10 10"#.to_string(),
            r#"done "done""#.to_string(),
        ])),
        seen_steering: Arc::new(Mutex::new(Vec::new())),
    });
    let idle_orch = AgentOrchestrator::new(idle_cfg, idle_backend, ZdrAuditLedger::new());
    let mut idle_rx = idle_orch.handle().subscribe();
    let _ = idle_orch
        .run_task(
            EphemeralText::new("Idle test"),
            Box::new(StaticCapturer { w: 640, h: 480 }),
        )
        .await
        .unwrap();
    let mut skipped = 0usize;
    while let Ok(ev) = idle_rx.try_recv() {
        if matches!(ev, AgentEvent::IdleSkipped { .. }) {
            skipped += 1;
        }
    }
    assert!(skipped >= 1, "static frames should trigger IdleSkipped");
    let _ = CoordSpace::Normalized1000;
    let _ = ActionBatch {
        actions: vec![],
        coord_space: CoordSpace::Pixels,
    };
}
