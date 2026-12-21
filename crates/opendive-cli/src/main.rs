#[cfg(windows)]
mod voice;
#[cfg(windows)]
mod vision;
#[cfg(windows)]
mod pill;
use opendive_cli::hud;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use opendive_core::capture::{FramePipeline, NativeScreenCapturer, ScreenCapturer, SyntheticCapturer};
use opendive_core::inference::{FrameMeta, InferenceRequest, build_inference_client};
use opendive_core::zdr::{EphemeralText, PrivacyShield, ZdrAuditLedger, enumerate_visible_windows};
use opendive_core::{
    AgentEvent, AgentOrchestrator, AppConfig, ExecutionMode, InferenceBackendKind,
};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "opendive",
    version,
    about = "OpenDive desktop agent powered by Cua Driver from Cua (trycua/cua)"
)]
struct Cli {
    /// Path to TOML configuration profile
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliMode {
    Execute,
    Guide,
    DryRun,
}

impl From<CliMode> for ExecutionMode {
    fn from(value: CliMode) -> Self {
        match value {
            CliMode::Execute => ExecutionMode::Execute,
            CliMode::Guide => ExecutionMode::Guide,
            CliMode::DryRun => ExecutionMode::DryRun,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliBackend {
    BinaryWs,
    OpenaiCompat,
    MockFast,
}

impl From<CliBackend> for InferenceBackendKind {
    fn from(value: CliBackend) -> Self {
        match value {
            CliBackend::BinaryWs => InferenceBackendKind::BinaryWs,
            CliBackend::OpenaiCompat => InferenceBackendKind::OpenaiCompat,
            CliBackend::MockFast => InferenceBackendKind::MockFast,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Hold Right Ctrl to speak locally. Press Esc to exit.
    #[cfg(windows)]
    Voice {
        #[arg(long, env="PARAKEET_MODEL")]
        parakeet_model: String,
        /// Listen for your wake phrase until Esc
        #[arg(long)]
        hands_free: bool,
        /// Quiet time that ends a spoken command, in milliseconds
        #[arg(long, default_value_t=850, value_parser=clap::value_parser!(u64).range(300..=5000))]
        silence_ms: u64,
        /// Wake phrase for hands-free mode
        #[arg(long, env="OPENDIVE_WAKE_WORD", default_value="OpenDive")]
        wake_word: String,
        /// Replay a 16 kHz mono signed PCM voice question once, without desktop input
        #[arg(long, requires="hands_free", conflicts_with="execute")]
        replay_pcm: Option<PathBuf>,
        /// Enable navigation and named controls
        #[arg(long)]
        execute: bool,
    },
    /// Run a desktop computer-use task in real time
    Run {
        /// Task prompt (can be spoken transcript or text instruction)
        task: String,

        /// Execution mode override
        #[arg(long, value_enum)]
        mode: Option<CliMode>,

        /// Inference backend override
        #[arg(long, value_enum)]
        backend: Option<CliBackend>,

        /// Inference WebSocket or HTTP endpoint override
        #[arg(long)]
        endpoint: Option<String>,

        /// Model identifier override
        #[arg(long)]
        model: Option<String>,

        /// Maximum number of steps
        #[arg(long)]
        max_steps: Option<usize>,

        /// Disable the local web HUD server
        #[arg(long)]
        no_hud: bool,

        /// Bind address override for the local web HUD server
        #[arg(long)]
        hud_bind: Option<String>,

        /// Force visible live mouse overlay & cursor capture ON
        #[arg(long, conflicts_with = "no_cursor")]
        show_cursor: bool,

        /// Turn visible live mouse overlay & cursor capture OFF
        #[arg(long)]
        no_cursor: bool,

        /// OpenAI-compat vision detail level (low | high | auto)
        #[arg(long)]
        vision_detail: Option<String>,

        /// Keep HUD server alive after completion and read live follow-up text/voice lines from stdin
        #[arg(long)]
        interactive: bool,

        /// Use synthetic screen frames instead of capturing the live desktop
        #[arg(long)]
        synthetic: bool,
    },

    /// Benchmark frame capture, OS privacy redaction, SIMD resize, tile-diff, JPEG encode, and inference
    Bench {
        /// Number of frames to benchmark
        #[arg(long, default_value_t = 60)]
        frames: usize,

        /// Synthetic screen width
        #[arg(long, default_value_t = 1920)]
        width: u32,

        /// Synthetic screen height
        #[arg(long, default_value_t = 1080)]
        height: u32,

        /// Use Cua Driver desktop capture instead of synthetic frames
        #[arg(long)]
        native_capture: bool,

        /// Also benchmark inference round-trip per frame
        #[arg(long)]
        with_inference: bool,

        /// Backend override when --with-inference is enabled
        #[arg(long, value_enum)]
        backend: Option<CliBackend>,

        /// Endpoint override when --with-inference is enabled
        #[arg(long)]
        endpoint: Option<String>,
    },

    /// Audit active OS windows and configuration for Zero-Data-Retention compliance
    ZdrAudit {
        /// Print matched redaction reason counts (never prints raw window titles unless --verbose-reasons is passed)
        #[arg(long)]
        verbose_reasons: bool,
    },

    /// Check system readiness (GPU, local server, config, capture pipeline)
    Doctor,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let mut cfg = load_config(cli.config.as_deref())?;

    match cli.command {
        #[cfg(windows)]
        Commands::Voice { parakeet_model, execute, hands_free, wake_word, silence_ms, replay_pcm } =>
            voice::listen(cfg, parakeet_model, execute, hands_free, wake_word, silence_ms, replay_pcm).await,
        Commands::Run {
            task,
            mode,
            backend,
            endpoint,
            model,
            max_steps,
            no_hud,
            hud_bind,
            show_cursor,
            no_cursor,
            vision_detail,
            interactive,
            synthetic,
        } => {
            if let Some(m) = mode {
                cfg.general.mode = m.into();
            }
            if let Some(b) = backend {
                cfg.inference.backend = b.into();
            }
            if let Some(ep) = endpoint {
                match cfg.inference.backend {
                    InferenceBackendKind::BinaryWs => cfg.inference.endpoint = ep,
                    InferenceBackendKind::OpenaiCompat => cfg.inference.http_endpoint = ep,
                    InferenceBackendKind::MockFast => {}
                }
            }
            if let Some(m) = model {
                cfg.inference.model = m;
            }
            if let Some(s) = max_steps {
                cfg.general.max_steps = s;
            }
            if let Some(bind) = hud_bind {
                cfg.general.hud_bind = bind;
            }
            if show_cursor {
                cfg.general.show_cursor_overlay = true;
                cfg.capture.capture_cursor = true;
            } else if no_cursor {
                cfg.general.show_cursor_overlay = false;
                cfg.capture.capture_cursor = false;
            }
            if let Some(d) = vision_detail {
                cfg.inference.vision_detail = d;
            }

            run_command(cfg, task, no_hud, synthetic, interactive).await
        }
        Commands::Bench {
            frames,
            width,
            height,
            native_capture,
            with_inference,
            backend,
            endpoint,
        } => {
            if let Some(b) = backend {
                cfg.inference.backend = b.into();
            }
            if let Some(ep) = endpoint {
                match cfg.inference.backend {
                    InferenceBackendKind::BinaryWs => cfg.inference.endpoint = ep,
                    InferenceBackendKind::OpenaiCompat => cfg.inference.http_endpoint = ep,
                    InferenceBackendKind::MockFast => {}
                }
            }
            bench_command(cfg, frames, width, height, native_capture, with_inference).await
        }
        Commands::ZdrAudit { verbose_reasons } => zdr_audit_command(&cfg, verbose_reasons),
        Commands::Doctor => doctor_command(&cfg).await,
    }
}

fn load_config(explicit: Option<&std::path::Path>) -> Result<AppConfig> {
    if let Some(path) = explicit {
        return AppConfig::from_toml_file(path);
    }
    let default_path = PathBuf::from("configs/opendive.default.toml");
    if default_path.exists() {
        return AppConfig::from_toml_file(default_path);
    }
    Ok(AppConfig::default())
}

async fn run_command(
    cfg: AppConfig,
    task: String,
    no_hud: bool,
    synthetic: bool,
    interactive: bool,
) -> Result<()> {
    let ledger = ZdrAuditLedger::new();
    let inference = build_inference_client(&cfg.inference, ledger.clone())?;
    let orchestrator = AgentOrchestrator::new(cfg.clone(), inference, ledger.clone());
    let handle = orchestrator.handle();

    if !no_hud {
        match hud::spawn_hud_server(&cfg.general.hud_bind, handle.clone()).await {
            Ok(url) => println!("OpenDive Live HUD: {url}"),
            Err(err) => eprintln!("Warning: could not bind HUD at {}: {err}", cfg.general.hud_bind),
        }
    }

    let mut rx = handle.subscribe();
    let printer = tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            match ev {
                AgentEvent::SessionStarted {
                    session_id,
                    profile,
                    mode,
                    backend,
                    zero_data_retention,
                    cursor_visible,
                } => {
                    println!(
                        "Session {} | profile={} mode={:?} backend={} zdr={} cursor={}",
                        &session_id[..8],
                        profile,
                        mode,
                        backend,
                        zero_data_retention,
                        cursor_visible
                    );
                }
                AgentEvent::StepCompleted(s) => {
                    println!(
                        "[step {:02}] total={:.1}ms ttfa={:.1}ms (cap={:.1} red={:.1} enc={:.1} ttft={:.1} inf={:.1} exec={:.1} set={:.1}) | {:.1}KB | sap: {}",
                        s.step,
                        s.total_step_ms,
                        s.ttfa_ms,
                        s.capture_ms,
                        s.redact_ms,
                        s.encode_ms,
                        s.inference_ttft_ms,
                        s.inference_total_ms,
                        s.execute_ms,
                        s.settle_ms,
                        s.jpeg_bytes as f64 / 1024.0,
                        s.raw_sap
                    );
                }
                AgentEvent::GuideHint { step, x, y, label } => {
                    println!("[guide step {step:02}] -> ({x}, {y}) {label}");
                }
                AgentEvent::AgentReply { step, text } => {
                    println!("[OpenDive step {step:02}]: {text}");
                }
                AgentEvent::AskUser { step, question } => {
                    println!("[OpenDive asks step {step:02}]: {question}");
                }
                AgentEvent::HumanInterrupted { step, reason } => {
                    println!("[interrupt step {step:02}] Human took control: {reason:?}");
                }
                AgentEvent::SafetyConfirmationRequired { step, reason, .. } => {
                    println!(
                        "[safety step {step:02}] Confirmation required ({reason}). Confirm via HUD or stop."
                    );
                }
                AgentEvent::Completed {
                    summary,
                    steps,
                    zdr,
                } => {
                    println!(
                        "\n[OpenDive]: {summary}\nDone in {steps} steps | Local audit -> disk_writes={} frames_captured={} frames_redacted={} regions_masked={} bytes_zeroed={:.2}MB server_zdr_verified={}",
                        zdr.disk_writes_performed,
                        zdr.frames_captured,
                        zdr.frames_redacted,
                        zdr.regions_masked,
                        zdr.bytes_zeroed as f64 / (1024.0 * 1024.0),
                        zdr.server_zdr_verified
                    );
                    break;
                }
                AgentEvent::Error { message } => {
                    eprintln!("[error] {message}");
                }
                _ => {}
            }
        }
    });

    let capturer: Box<dyn ScreenCapturer> = if synthetic {
        Box::new(SyntheticCapturer::new(1920, 1080))
    } else {
        Box::new(NativeScreenCapturer::new_with_cursor(
            handle.capture_cursor_flag(),
        )?)
    };

    let ctrl_handle = handle.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_handle.stop();
        }
    });

    if interactive {
        let steer_handle = handle.clone();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let stdin = std::io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                let t = line.trim().to_string();
                if t.eq_ignore_ascii_case("quit") || t.eq_ignore_ascii_case("exit") {
                    steer_handle.stop();
                    break;
                }
                if !t.is_empty() {
                    steer_handle.steer(t);
                }
            }
        });
    }

    let _snap = orchestrator
        .run_task(EphemeralText::new(task), capturer)
        .await?;
    let _ = printer.await;
    if interactive {
        println!("HUD still open briefly for summary review...");
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Ok(())
}

async fn bench_command(
    cfg: AppConfig,
    frames: usize,
    width: u32,
    height: u32,
    native_capture: bool,
    with_inference: bool,
) -> Result<()> {
    let ledger = ZdrAuditLedger::new();
    let shield = PrivacyShield::from_config(&cfg.privacy);
    let mut pipeline = FramePipeline::new(
        cfg.capture.clone(),
        cfg.privacy.zeroize_memory,
        shield,
        ledger.clone(),
    );

    let mut capturer: Box<dyn ScreenCapturer> = if native_capture {
        Box::new(NativeScreenCapturer::new()?)
    } else {
        Box::new(SyntheticCapturer::new(width, height))
    };

    let inference = if with_inference {
        Some(build_inference_client(&cfg.inference, ledger.clone())?)
    } else {
        None
    };

    let instr = EphemeralText::new("Benchmark real-time frame pipeline");
    let mut cap_ms = Vec::with_capacity(frames);
    let mut red_ms = Vec::with_capacity(frames);
    let mut res_ms = Vec::with_capacity(frames);
    let mut diff_ms = Vec::with_capacity(frames);
    let mut enc_ms = Vec::with_capacity(frames);
    let mut inf_ms = Vec::with_capacity(frames);
    let mut total_ms = Vec::with_capacity(frames);
    let mut bytes_vec = Vec::with_capacity(frames);

    let wall_t0 = Instant::now();
    for i in 1..=frames {
        let t0 = Instant::now();
        let mut frame = pipeline.capture_and_encode(capturer.as_mut(), i == 1)?;
        cap_ms.push(frame.capture_ms);
        red_ms.push(frame.redact_ms);
        res_ms.push(frame.resize_ms);
        diff_ms.push(frame.diff_ms);
        enc_ms.push(frame.encode_ms);
        bytes_vec.push(frame.jpeg.len());

        if let Some(client) = &inference {
            let meta = FrameMeta {
                step: i,
                screen_width: frame.screen_width,
                screen_height: frame.screen_height,
                frame_width: frame.width,
                frame_height: frame.height,
                roi: frame.roi,
                changed_ratio: frame.changed_ratio,
                redacted_regions: frame.redacted_regions,
            };
            let resp = client
                .infer(InferenceRequest {
                    session_id: "bench",
                    instruction: &instr,
                    steering: None,
                    frame_jpeg: &frame.jpeg,
                    meta,
                    history_summary: &[],
                    require_zdr_attestation: false,
                })
                .await?;
            inf_ms.push(resp.total_ms);
        }

        frame.jpeg.scrub_now();
        total_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let wall_secs = wall_t0.elapsed().as_secs_f64();

    let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let p95 = |v: &[f64]| -> f64 {
        let mut s = v.to_vec();
        s.sort_by(|a, b| a.total_cmp(b));
        let idx = ((s.len() as f64) * 0.95).floor() as usize;
        s[idx.min(s.len().saturating_sub(1))]
    };
    let avg_kb = bytes_vec.iter().sum::<usize>() as f64 / (bytes_vec.len().max(1) as f64 * 1024.0);
    let snap = ledger.snapshot();

    println!("=== OpenDive Pipeline Benchmark ===");
    println!(
        "Frames: {} | Source: {} ({}x{} -> {}x{}) | Throughput: {:.1} FPS",
        frames,
        if native_capture { "cua-driver" } else { "synthetic" },
        capturer.screen_size().0,
        capturer.screen_size().1,
        cfg.capture.target_width,
        cfg.capture.target_height,
        frames as f64 / wall_secs.max(0.0001)
    );
    println!("Avg JPEG size : {:.2} KB", avg_kb);
    println!("Capture avg   : {:.2} ms", avg(&cap_ms));
    println!("Privacy redact: {:.2} ms", avg(&red_ms));
    println!("SIMD resize   : {:.2} ms", avg(&res_ms));
    println!("Tile diff     : {:.2} ms", avg(&diff_ms));
    println!("JPEG encode   : {:.2} ms", avg(&enc_ms));
    if with_inference {
        println!(
            "Inference ({}): avg {:.2} ms | p95 {:.2} ms",
            cfg.inference.backend_label(),
            avg(&inf_ms),
            p95(&inf_ms)
        );
    }
    println!(
        "Total / frame : avg {:.2} ms | p95 {:.2} ms",
        avg(&total_ms),
        p95(&total_ms)
    );
    println!(
        "ZDR Audit     : disk_writes={} | buffers_zeroed={} | zeroed={:.2} MB",
        snap.disk_writes_performed,
        snap.buffers_zeroed,
        snap.bytes_zeroed as f64 / (1024.0 * 1024.0)
    );

    Ok(())
}

trait BackendLabel {
    fn backend_label(&self) -> &'static str;
}
impl BackendLabel for opendive_core::config::InferenceConfig {
    fn backend_label(&self) -> &'static str {
        match self.backend {
            InferenceBackendKind::BinaryWs => "binary_ws",
            InferenceBackendKind::OpenaiCompat => "openai_compat",
            InferenceBackendKind::MockFast => "mock_fast",
        }
    }
}

fn zdr_audit_command(cfg: &AppConfig, verbose_reasons: bool) -> Result<()> {
    let shield = PrivacyShield::from_config(&cfg.privacy);
    let windows = enumerate_visible_windows();
    let masks = shield.compute_masks(&windows);

    println!("=== OpenDive Zero-Data-Retention Audit ===");
    println!("zero_data_retention          : {}", cfg.privacy.zero_data_retention);
    println!("forbid_disk_writes           : {}", cfg.privacy.forbid_disk_writes);
    println!("zeroize_memory               : {}", cfg.privacy.zeroize_memory);
    println!("require_server_zdr_attest    : {}", cfg.privacy.require_server_zdr_attestation);
    println!("visible OS windows scanned   : {}", windows.len());
    println!("windows currently masked     : {}", masks.len());
    if verbose_reasons {
        for m in &masks {
            println!(
                "  - reason={} rect={}x{}@{},{}",
                m.reason, m.rect.width, m.rect.height, m.rect.x, m.rect.y
            );
        }
    }
    Ok(())
}

async fn doctor_command(cfg: &AppConfig) -> Result<()> {
    println!("=== OpenDive System Doctor ===");
    cfg.validate()?;
    println!("[ok] Config profile `{}` valid", cfg.general.profile_name);

    match NativeScreenCapturer::new() {
        Ok(cap) => {
            let (w, h) = cap.screen_size();
            println!("[ok] Cua Driver by Cua ready ({w}x{h})");
        }
        Err(e) => println!("[warn] Native screen capture unavailable: {e}"),
    }

    match Command::new("nvidia-smi")
        .args(["--query-gpu=name,memory.total,driver_version", "--format=csv,noheader"])
        .output()
    {
        Ok(out) if out.status.success() => {
            let gpu = String::from_utf8_lossy(&out.stdout).trim().to_string();
            println!("[ok] GPU detected: {gpu}");
        }
        _ => println!("[info] nvidia-smi not available or no NVIDIA GPU found"),
    }

    let health_url = if let Some(base) = cfg.inference.http_endpoint.split("/v1/").next() {
        format!("{base}/zdr/attest")
    } else {
        "http://127.0.0.1:8787/zdr/attest".to_string()
    };
    println!("[info] Checking inference server ZDR endpoint: {health_url}");
    if let Ok(resp) = reqwest_probe(&health_url).await {
        println!("[ok] Server ZDR check: {resp}");
    } else {
        println!("[info] Inference server not currently running (start with `opendive-server`)");
    }

    Ok(())
}

async fn reqwest_probe(url: &str) -> Result<String> {
    let mut addr_and_path = url.strip_prefix("http://").unwrap_or(url);
    let (host_port, path) = addr_and_path.split_once('/').unwrap_or((addr_and_path, ""));
    let _ = &mut addr_and_path;
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_millis(350),
        tokio::net::TcpStream::connect(host_port),
    )
    .await??;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let req = format!("GET /{path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf).await;
    let s = String::from_utf8_lossy(&buf);
    let status = s.lines().next().unwrap_or("unknown").to_string();
    Ok(status)
}
