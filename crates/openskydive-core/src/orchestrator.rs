use crate::capture::{FramePipeline, ScreenCapturer};
use crate::config::{AppConfig, ExecutionMode};
use crate::inference::{FrameMeta, InferenceClient, InferenceRequest};
use crate::input::{
    DryRunInputDriver, HumanInterruptWatchdog, InputDriver, InterruptReason,
    SafetyDecision, SafetyGate,
};
use crate::overlay::CursorOverlay;
use crate::plugins::PluginRunner;
use crate::protocol::{Action, ActionBatch};
use crate::zdr::{EphemeralText, PrivacyShield, Rect, ZdrAuditLedger, ZdrSnapshot};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepTelemetry {
    pub step: usize,
    pub capture_ms: f64,
    pub redact_ms: f64,
    pub resize_ms: f64,
    pub diff_ms: f64,
    pub encode_ms: f64,
    pub inference_ttft_ms: f64,
    pub inference_total_ms: f64,
    /// Time from start of frame capture to execution of the first OS action (latency-to-action).
    pub ttfa_ms: f64,
    pub execute_ms: f64,
    pub settle_ms: f64,
    pub total_step_ms: f64,
    pub jpeg_bytes: usize,
    pub roi: Option<Rect>,
    pub changed_ratio: f32,
    pub redacted_regions: usize,
    pub actions: Vec<Action>,
    pub raw_sap: String,
    pub zdr: ZdrSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    SessionStarted {
        session_id: String,
        profile: String,
        mode: ExecutionMode,
        backend: String,
        zero_data_retention: bool,
        cursor_visible: bool,
    },
    StepCompleted(StepTelemetry),
    GuideHint {
        step: usize,
        x: i32,
        y: i32,
        label: String,
    },
    AgentReply {
        step: usize,
        text: String,
    },
    CursorToggled {
        visible: bool,
    },
    SafetyConfirmationRequired {
        step: usize,
        reason: String,
        actions: Vec<Action>,
    },
    AskUser {
        step: usize,
        question: String,
    },
    HumanInterrupted {
        step: usize,
        reason: InterruptReason,
    },
    PausedChanged {
        paused: bool,
    },
    SteeringQueued {
        note: String,
    },
    IdleSkipped {
        step: usize,
    },
    Completed {
        summary: String,
        steps: usize,
        zdr: ZdrSnapshot,
    },
    Error {
        message: String,
    },
}

#[derive(Clone)]
pub struct SessionHandle {
    session_id: String,
    events_tx: broadcast::Sender<AgentEvent>,
    paused_tx: watch::Sender<bool>,
    steering_tx: mpsc::UnboundedSender<EphemeralText>,
    confirm_tx: mpsc::UnboundedSender<bool>,
    stop_flag: Arc<AtomicBool>,
    ledger: Arc<ZdrAuditLedger>,
    overlay: CursorOverlay,
    capture_cursor: Arc<AtomicBool>,
}

impl SessionHandle {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.events_tx.subscribe()
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.paused_tx.send(paused);
        let _ = self.events_tx.send(AgentEvent::PausedChanged { paused });
    }

    pub fn is_paused(&self) -> bool {
        *self.paused_tx.borrow()
    }

    /// Toggle the visible live mouse cursor overlay and capture cursor ON or OFF in real time.
    pub fn set_cursor_visible(&self, visible: bool) {
        self.overlay.set_enabled(visible);
        self.capture_cursor.store(visible, Ordering::SeqCst);
        let _ = self
            .events_tx
            .send(AgentEvent::CursorToggled { visible });
    }

    pub fn toggle_cursor(&self) -> bool {
        let next = !self.overlay.is_enabled();
        self.set_cursor_visible(next);
        next
    }

    pub fn is_cursor_visible(&self) -> bool {
        self.overlay.is_enabled()
    }

    pub fn capture_cursor_flag(&self) -> Arc<AtomicBool> {
        self.capture_cursor.clone()
    }

    /// Steer the running agent mid-task without restarting the session.
    pub fn steer(&self, instruction: impl Into<String>) {
        let s = instruction.into();
        let preview = if s.chars().count() > 64 {
            format!("{}...", s.chars().take(64).collect::<String>())
        } else {
            s.clone()
        };
        let _ = self.steering_tx.send(EphemeralText::new(s));
        let _ = self.events_tx.send(AgentEvent::SteeringQueued { note: preview });
    }

    pub fn respond_confirmation(&self, allow: bool) {
        let _ = self.confirm_tx.send(allow);
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.overlay.hide();
    }

    pub fn zdr_snapshot(&self) -> ZdrSnapshot {
        self.ledger.snapshot()
    }
}

pub struct AgentOrchestrator {
    cfg: AppConfig,
    inference: Arc<dyn InferenceClient>,
    ledger: Arc<ZdrAuditLedger>,
    events_tx: broadcast::Sender<AgentEvent>,
    paused_tx: watch::Sender<bool>,
    paused_rx: watch::Receiver<bool>,
    steering_tx: mpsc::UnboundedSender<EphemeralText>,
    steering_rx: Mutex<mpsc::UnboundedReceiver<EphemeralText>>,
    confirm_tx: mpsc::UnboundedSender<bool>,
    confirm_rx: Mutex<mpsc::UnboundedReceiver<bool>>,
    stop_flag: Arc<AtomicBool>,
    session_id: String,
    overlay: CursorOverlay,
    capture_cursor: Arc<AtomicBool>,
}

impl AgentOrchestrator {
    pub fn new(
        cfg: AppConfig,
        inference: Arc<dyn InferenceClient>,
        ledger: Arc<ZdrAuditLedger>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let (paused_tx, paused_rx) = watch::channel(false);
        let (steering_tx, steering_rx) = mpsc::unbounded_channel();
        let (confirm_tx, confirm_rx) = mpsc::unbounded_channel();
        let overlay = CursorOverlay::start(cfg.general.show_cursor_overlay);
        let capture_cursor = Arc::new(AtomicBool::new(cfg.capture.capture_cursor));

        Self {
            cfg,
            inference,
            ledger,
            events_tx,
            paused_tx,
            paused_rx,
            steering_tx,
            steering_rx: Mutex::new(steering_rx),
            confirm_tx,
            confirm_rx: Mutex::new(confirm_rx),
            stop_flag: Arc::new(AtomicBool::new(false)),
            session_id: Uuid::new_v4().to_string(),
            overlay,
            capture_cursor,
        }
    }

    pub fn handle(&self) -> SessionHandle {
        SessionHandle {
            session_id: self.session_id.clone(),
            events_tx: self.events_tx.clone(),
            paused_tx: self.paused_tx.clone(),
            steering_tx: self.steering_tx.clone(),
            confirm_tx: self.confirm_tx.clone(),
            stop_flag: self.stop_flag.clone(),
            ledger: self.ledger.clone(),
            overlay: self.overlay.clone(),
            capture_cursor: self.capture_cursor.clone(),
        }
    }

    pub async fn run_task(
        &self,
        instruction: EphemeralText,
        mut capturer: Box<dyn ScreenCapturer>,
    ) -> Result<ZdrSnapshot> {
        let shield = PrivacyShield::from_config(&self.cfg.privacy);
        let mut pipeline = FramePipeline::new(
            self.cfg.capture.clone(),
            self.cfg.privacy.zeroize_memory,
            shield,
            self.ledger.clone(),
        );
        let safety = Arc::new(SafetyGate::new(self.cfg.safety.clone()));
        let plugins = PluginRunner::new(self.cfg.plugins.clone());

        let driver: Arc<dyn InputDriver> = match self.cfg.general.mode {
            ExecutionMode::Execute => capturer.input_driver().ok_or_else(|| anyhow::anyhow!("Execution requires a live Cua desktop"))?,
            ExecutionMode::Guide | ExecutionMode::DryRun => Arc::new(DryRunInputDriver),
        };

        let watchdog = Arc::new(HumanInterruptWatchdog::start(
            self.cfg.safety.human_mouse_interrupt_px,
            self.cfg.safety.double_esc_window_ms,
        ));

        let _ = self.events_tx.send(AgentEvent::SessionStarted {
            session_id: self.session_id.clone(),
            profile: self.cfg.general.profile_name.clone(),
            mode: self.cfg.general.mode,
            backend: self.inference.backend_name().to_string(),
            zero_data_retention: self.cfg.privacy.zero_data_retention,
            cursor_visible: self.overlay.is_enabled(),
        });

        let mut history: VecDeque<String> = VecDeque::with_capacity(6);
        let mut paused_rx = self.paused_rx.clone();
        let mut consecutive_idle = 0usize;
        let can_stream_exec = self.cfg.plugins.before_action_hooks.is_empty();

        for step in 1..=self.cfg.general.max_steps {
            if self.stop_flag.load(Ordering::SeqCst) {
                self.overlay.hide();
                let _ = self.events_tx.send(AgentEvent::Completed {
                    summary: "Stopped by user".into(),
                    steps: step - 1,
                    zdr: self.ledger.snapshot(),
                });
                break;
            }

            if watchdog.is_aborted() {
                let reason = watchdog
                    .reason()
                    .unwrap_or(InterruptReason::ManualStop);
                let _ = self.events_tx.send(AgentEvent::HumanInterrupted { step, reason });
                let _ = self.paused_tx.send(true);
                let _ = self.events_tx.send(AgentEvent::PausedChanged { paused: true });
                watchdog.reset();
            }

            while *paused_rx.borrow() {
                if self.stop_flag.load(Ordering::SeqCst) {
                    self.overlay.hide();
                    return Ok(self.ledger.snapshot());
                }
                if paused_rx.changed().await.is_err() {
                    break;
                }
            }

            let steering = self.drain_latest_steering().await;
            let t_step = Instant::now();

            // Force full frame on step 1, when steered, or periodically every 5 steps
            let force_full = step == 1 || steering.is_some() || step % 5 == 0;
            let mut frame = pipeline.capture_and_encode(capturer.as_mut(), force_full)?;

            // Skip redundant inference when screen is unchanged and not forced
            if !force_full
                && frame.changed_ratio < self.cfg.capture.change_threshold
                && consecutive_idle < 2
            {
                consecutive_idle += 1;
                frame.jpeg.scrub_now();
                let _ = self.events_tx.send(AgentEvent::IdleSkipped { step });
                tokio::time::sleep(Duration::from_millis(self.cfg.capture.poll_interval_ms)).await;
                continue;
            }
            consecutive_idle = 0;

            let meta = FrameMeta {
                step,
                screen_width: frame.screen_width,
                screen_height: frame.screen_height,
                frame_width: frame.width,
                frame_height: frame.height,
                roi: frame.roi,
                changed_ratio: frame.changed_ratio,
                redacted_regions: frame.redacted_regions,
            };

            let hist_vec: Vec<String> = history.iter().cloned().collect();

            // Stream inference deltas directly into incremental action execution when no external
            // pre-action hook requires seeing the whole batch upfront.
            let (action_tx, mut action_rx) = mpsc::unbounded_channel::<ActionBatch>();
            let screen_w = frame.screen_width;
            let screen_h = frame.screen_height;

            let exec_handle = if can_stream_exec {
                let safety_c = safety.clone();
                let driver_c = driver.clone();
                let wd_c = watchdog.clone();
                let stop_c = self.stop_flag.clone();
                let overlay_c = self.overlay.clone();
                let events_c = self.events_tx.clone();
                let mode = self.cfg.general.mode;
                let confirm_rx_ref = &self.confirm_rx;
                let paused_tx_c = self.paused_tx.clone();

                // Execute streamed batches concurrently while remaining tokens decode
                let _ = (confirm_rx_ref, &paused_tx_c);
                Some(tokio::spawn(async move {
                    let mut executed_actions: Vec<Action> = Vec::new();
                    let mut first_action_at: Option<Instant> = None;
                    let mut exec_dur = Duration::ZERO;
                    let mut finished_summary: Option<String> = None;
                    let mut paused_for_question = false;
                    let mut safety_denied: Option<String> = None;
                    let mut needs_confirmation: Option<(String, Vec<Action>)> = None;

                    while let Some(batch) = action_rx.recv().await {
                        let px_actions = batch.to_screen_pixels(screen_w, screen_h);
                        match safety_c.evaluate_batch(&px_actions) {
                            SafetyDecision::Allow => {}
                            SafetyDecision::Deny { reason } => {
                                safety_denied = Some(reason);
                                break;
                            }
                            SafetyDecision::RequireConfirmation { reason } => {
                                needs_confirmation = Some((reason, px_actions));
                                break;
                            }
                        }

                        let t_ex = Instant::now();
                        for action in &px_actions {
                            if wd_c.is_aborted() || stop_c.load(Ordering::SeqCst) {
                                break;
                            }
                            update_overlay_for_action(&overlay_c, action);
                            match action {
                                Action::Point { x, y, label } => {
                                    let _ = events_c.send(AgentEvent::GuideHint {
                                        step,
                                        x: *x,
                                        y: *y,
                                        label: label.clone(),
                                    });
                                }
                                Action::Say { text } => {
                                    let _ = events_c.send(AgentEvent::AgentReply {
                                        step,
                                        text: text.clone(),
                                    });
                                }
                                Action::Ask { question } => {
                                    let _ = events_c.send(AgentEvent::AskUser {
                                        step,
                                        question: question.clone(),
                                    });
                                    paused_for_question = true;
                                }
                                Action::Done { summary } => {
                                    finished_summary = Some(summary.clone());
                                }
                                other => {
                                    if mode == ExecutionMode::Guide {
                                        if let Some((gx, gy)) = action_coords(other) {
                                            let _ = events_c.send(AgentEvent::GuideHint {
                                                step,
                                                x: gx,
                                                y: gy,
                                                label: format!("{other:?}"),
                                            });
                                        }
                                    } else {
                                        driver_c.execute(other, &wd_c)?;
                                    }
                                }
                            }
                            if first_action_at.is_none() {
                                first_action_at = Some(Instant::now());
                            }
                            executed_actions.push(action.clone());
                        }
                        exec_dur += t_ex.elapsed();
                    }

                    Ok::<_, anyhow::Error>((
                        executed_actions,
                        first_action_at,
                        exec_dur,
                        finished_summary,
                        paused_for_question,
                        safety_denied,
                        needs_confirmation,
                    ))
                }))
            } else {
                None
            };

            let infer_res = if can_stream_exec {
                self.inference
                    .infer_streaming(
                        InferenceRequest {
                            session_id: &self.session_id,
                            instruction: &instruction,
                            steering: steering.as_ref(),
                            frame_jpeg: &frame.jpeg,
                            meta,
                            history_summary: &hist_vec,
                            require_zdr_attestation: self.cfg.privacy.require_server_zdr_attestation,
                        },
                        action_tx,
                    )
                    .await
            } else {
                drop(action_tx);
                self.inference
                    .infer(InferenceRequest {
                        session_id: &self.session_id,
                        instruction: &instruction,
                        steering: steering.as_ref(),
                        frame_jpeg: &frame.jpeg,
                        meta,
                        history_summary: &hist_vec,
                        require_zdr_attestation: self.cfg.privacy.require_server_zdr_attestation,
                    })
                    .await
            };

            // Immediately scrub JPEG buffer from RAM
            frame.jpeg.scrub_now();

            let resp = match infer_res {
                Ok(r) => r,
                Err(e) => {
                    let _ = self.events_tx.send(AgentEvent::Error {
                        message: format!("{e:#}"),
                    });
                    return Err(e);
                }
            };

            let (
                pixel_actions,
                ttfa_ms,
                execute_ms,
                mut finished_summary,
                mut paused_for_question,
            ) = if let Some(handle) = exec_handle {
                let (
                    mut executed_actions,
                    first_action_at,
                    exec_dur,
                    done_sum,
                    asked,
                    denied,
                    confirm_req,
                ) = handle.await??;

                if let Some(reason) = denied {
                    let _ = self.events_tx.send(AgentEvent::Error {
                        message: format!("SafetyGate denied action batch: {reason}"),
                    });
                    break;
                }
                if let Some((reason, pending_actions)) = confirm_req {
                    let _ = self.events_tx.send(AgentEvent::SafetyConfirmationRequired {
                        step,
                        reason: reason.clone(),
                        actions: pending_actions.clone(),
                    });
                    let allowed = self.wait_for_confirmation().await;
                    if !allowed {
                        let _ = self.events_tx.send(AgentEvent::PausedChanged { paused: true });
                        let _ = self.paused_tx.send(true);
                        continue;
                    }
                    let t_ex = Instant::now();
                    for action in &pending_actions {
                        if watchdog.is_aborted() || self.stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        update_overlay_for_action(&self.overlay, action);
                        if self.cfg.general.mode != ExecutionMode::Guide {
                            driver.execute(action, &watchdog)?;
                        }
                        executed_actions.push(action.clone());
                    }
                    let extra_ms = t_ex.elapsed().as_secs_f64() * 1000.0;
                    (
                        executed_actions,
                        first_action_at
                            .map(|t| t.duration_since(t_step).as_secs_f64() * 1000.0)
                            .unwrap_or_else(|| t_step.elapsed().as_secs_f64() * 1000.0),
                        exec_dur.as_secs_f64() * 1000.0 + extra_ms,
                        done_sum,
                        asked,
                    )
                } else {
                    (
                        executed_actions,
                        first_action_at
                            .map(|t| t.duration_since(t_step).as_secs_f64() * 1000.0)
                            .unwrap_or_else(|| t_step.elapsed().as_secs_f64() * 1000.0),
                        exec_dur.as_secs_f64() * 1000.0,
                        done_sum,
                        asked,
                    )
                }
            } else {
                // Non-streaming path when before_action_hooks are configured
                let px_actions = resp.batch.to_screen_pixels(screen_w, screen_h);
                match safety.evaluate_batch(&px_actions) {
                    SafetyDecision::Allow => {}
                    SafetyDecision::Deny { reason } => {
                        let _ = self.events_tx.send(AgentEvent::Error {
                            message: format!("SafetyGate denied action batch: {reason}"),
                        });
                        break;
                    }
                    SafetyDecision::RequireConfirmation { reason } => {
                        let _ = self.events_tx.send(AgentEvent::SafetyConfirmationRequired {
                            step,
                            reason: reason.clone(),
                            actions: px_actions.clone(),
                        });
                        let allowed = self.wait_for_confirmation().await;
                        if !allowed {
                            let _ = self.events_tx.send(AgentEvent::PausedChanged { paused: true });
                            let _ = self.paused_tx.send(true);
                            continue;
                        }
                    }
                }

                let hook = plugins.run_before_action(step, &px_actions).await?;
                if !hook.allow {
                    let _ = self.events_tx.send(AgentEvent::Error {
                        message: format!(
                            "Plugin blocked action: {}",
                            hook.reason.unwrap_or_else(|| "denied".into())
                        ),
                    });
                    break;
                }

                let t_exec = Instant::now();
                let mut first_action_at: Option<Instant> = None;
                let mut done_sum = None;
                let mut asked = false;
                for action in &px_actions {
                    if watchdog.is_aborted() || self.stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    update_overlay_for_action(&self.overlay, action);
                    match action {
                        Action::Point { x, y, label } => {
                            let _ = self.events_tx.send(AgentEvent::GuideHint {
                                step,
                                x: *x,
                                y: *y,
                                label: label.clone(),
                            });
                        }
                        Action::Say { text } => {
                            let _ = self.events_tx.send(AgentEvent::AgentReply {
                                step,
                                text: text.clone(),
                            });
                        }
                        Action::Ask { question } => {
                            let _ = self.events_tx.send(AgentEvent::AskUser {
                                step,
                                question: question.clone(),
                            });
                            asked = true;
                        }
                        Action::Done { summary } => {
                            done_sum = Some(summary.clone());
                        }
                        other => {
                            if self.cfg.general.mode == ExecutionMode::Guide {
                                if let Some((gx, gy)) = action_coords(other) {
                                    let _ = self.events_tx.send(AgentEvent::GuideHint {
                                        step,
                                        x: gx,
                                        y: gy,
                                        label: format!("{other:?}"),
                                    });
                                }
                            } else {
                                driver.execute(other, &watchdog)?;
                            }
                        }
                    }
                    if first_action_at.is_none() {
                        first_action_at = Some(Instant::now());
                    }
                }
                (
                    px_actions,
                    first_action_at
                        .map(|t| t.duration_since(t_step).as_secs_f64() * 1000.0)
                        .unwrap_or_else(|| t_step.elapsed().as_secs_f64() * 1000.0),
                    t_exec.elapsed().as_secs_f64() * 1000.0,
                    done_sum,
                    asked,
                )
            };

            let _ = plugins.run_after_action(step, &pixel_actions).await;

            // Smart UI settle detection: skip completely on Done or Ask
            let t_settle = Instant::now();
            if finished_summary.is_none()
                && !paused_for_question
                && !watchdog.is_aborted()
                && self.cfg.general.mode == ExecutionMode::Execute
            {
                self.wait_for_ui_settle(&mut pipeline, capturer.as_mut());
            }
            let settle_ms = t_settle.elapsed().as_secs_f64() * 1000.0;

            if history.len() >= 5 {
                history.pop_front();
            }
            history.push_back(resp.raw_output.clone());

            let telemetry = StepTelemetry {
                step,
                capture_ms: frame.capture_ms,
                redact_ms: frame.redact_ms,
                resize_ms: frame.resize_ms,
                diff_ms: frame.diff_ms,
                encode_ms: frame.encode_ms,
                inference_ttft_ms: resp.ttft_ms,
                inference_total_ms: resp.total_ms,
                ttfa_ms,
                execute_ms,
                settle_ms,
                total_step_ms: t_step.elapsed().as_secs_f64() * 1000.0,
                jpeg_bytes: resp.bytes_sent,
                roi: frame.roi,
                changed_ratio: frame.changed_ratio,
                redacted_regions: frame.redacted_regions,
                actions: pixel_actions,
                raw_sap: resp.raw_output,
                zdr: self.ledger.snapshot(),
            };
            let _ = self.events_tx.send(AgentEvent::StepCompleted(telemetry));

            if let Some(summary) = finished_summary.take() {
                self.overlay.hide();
                let _ = self.events_tx.send(AgentEvent::Completed {
                    summary,
                    steps: step,
                    zdr: self.ledger.snapshot(),
                });
                return Ok(self.ledger.snapshot());
            }

            if paused_for_question {
                paused_for_question = false;
                let _ = paused_for_question;
                let _ = self.paused_tx.send(true);
                let _ = self.events_tx.send(AgentEvent::PausedChanged { paused: true });
            }
        }

        self.overlay.hide();
        let _ = self.events_tx.send(AgentEvent::Completed {
            summary: "Reached max_steps".into(),
            steps: self.cfg.general.max_steps,
            zdr: self.ledger.snapshot(),
        });
        Ok(self.ledger.snapshot())
    }

    async fn drain_latest_steering(&self) -> Option<EphemeralText> {
        let mut rx = self.steering_rx.lock().await;
        let mut latest = None;
        while let Ok(msg) = rx.try_recv() {
            latest = Some(msg);
        }
        latest
    }

    async fn wait_for_confirmation(&self) -> bool {
        let mut rx = self.confirm_rx.lock().await;
        tokio::select! {
            res = rx.recv() => res.unwrap_or(false),
            _ = tokio::time::sleep(Duration::from_secs(60)) => false,
        }
    }

    fn wait_for_ui_settle(
        &self,
        pipeline: &mut FramePipeline,
        capturer: &mut dyn ScreenCapturer,
    ) {
        let deadline = Instant::now() + Duration::from_millis(self.cfg.capture.settle_timeout_ms);
        let stable_target = Duration::from_millis(self.cfg.capture.settle_stable_ms);
        let poll = Duration::from_millis(self.cfg.capture.poll_interval_ms.max(5));
        let mut stable_since: Option<Instant> = None;

        while Instant::now() < deadline {
            if self.stop_flag.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(poll);
            match pipeline.probe_motion(capturer) {
                Ok(diff) if diff.is_unchanged => {
                    let now = Instant::now();
                    let start = stable_since.get_or_insert(now);
                    if now.duration_since(*start) >= stable_target {
                        break;
                    }
                }
                _ => {
                    stable_since = None;
                }
            }
        }
    }
}

fn update_overlay_for_action(overlay: &CursorOverlay, action: &Action) {
    match action {
        Action::Move { x, y } | Action::Point { x, y, .. } => overlay.move_to(*x, *y),
        Action::Click { x, y } | Action::DoubleClick { x, y } | Action::MiddleClick { x, y } => {
            overlay.pulse_click(*x, *y, false)
        }
        Action::RightClick { x, y } => overlay.pulse_click(*x, *y, true),
        Action::Drag { x2, y2, .. } => overlay.pulse_click(*x2, *y2, false),
        _ => {}
    }
}

fn action_coords(action: &Action) -> Option<(i32, i32)> {
    match action {
        Action::Click { x, y }
        | Action::DoubleClick { x, y }
        | Action::RightClick { x, y }
        | Action::MiddleClick { x, y }
        | Action::Move { x, y }
        | Action::Point { x, y, .. } => Some((*x, *y)),
        Action::Drag { x1, y1, .. } => Some((*x1, *y1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::SyntheticCapturer;
    use crate::inference::MockFastBackend;

    #[tokio::test]
    async fn orchestrator_runs_end_to_end_with_mock_fast_and_zero_disk_writes() {
        let mut cfg = AppConfig::default();
        cfg.general.mode = ExecutionMode::DryRun;
        cfg.general.max_steps = 5;
        cfg.general.show_cursor_overlay = false;

        let ledger = ZdrAuditLedger::new();
        let inference = Arc::new(MockFastBackend::new(ledger.clone()));
        let orch = AgentOrchestrator::new(cfg, inference, ledger.clone());
        let handle = orch.handle();
        let mut rx = handle.subscribe();

        assert!(!handle.is_cursor_visible());
        assert!(handle.toggle_cursor());
        assert!(handle.is_cursor_visible());
        assert!(!handle.toggle_cursor());

        let cap = Box::new(SyntheticCapturer::new(1920, 1080));
        let snap = orch
            .run_task(EphemeralText::new("Benchmark task"), cap)
            .await
            .unwrap();

        assert!(snap.frames_captured >= 3);
        assert!(snap.bytes_zeroed > 0);
        assert_eq!(snap.disk_writes_performed, 0);
        assert!(snap.server_zdr_verified);

        let mut completed = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, AgentEvent::Completed { .. }) {
                completed = true;
            }
        }
        assert!(completed);
    }
}
