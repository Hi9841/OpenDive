//! A single-slot video stream. A slow consumer skips frames, never queues them.
use super::{ParakeetTDT, Plan, Samples, transcribe};
use anyhow::{Context, Result, bail, ensure};
use opendive_core::{
    AppConfig, PrivacyShield, ZdrAuditLedger,
    capture::{EncodedFrame, FramePipeline},
    cua::{CuaDesktop, VoiceWindow},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(super) struct Video {
    rx: watch::Receiver<Option<(Instant, Arc<EncodedFrame>)>>,
    worker: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    pub frames: Arc<std::sync::atomic::AtomicUsize>,
    scene: Arc<std::sync::atomic::AtomicUsize>,
}
impl Video {
    pub fn start(cfg: &AppConfig) -> Result<Self> {
        let (tx, rx) = watch::channel(None);
        let cfg = cfg.clone();
        let frames = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = frames.clone();
        let scene = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let changes = scene.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let halt = stop.clone();
        let worker = std::thread::Builder::new()
            .name("opendive-live-screen".into())
            .spawn(move || {
                let Ok(mut camera) = CuaDesktop::new() else {
                    return;
                };
                camera.set_capture_cursor(false);
                let mut pipeline = FramePipeline::new(
                    cfg.capture,
                    cfg.privacy.zeroize_memory,
                    PrivacyShield::from_config(&cfg.privacy),
                    ZdrAuditLedger::new(),
                );
                while !halt.load(Ordering::Acquire) && !tx.is_closed() {
                    let start = Instant::now();
                    let Ok(frame) = pipeline.capture_and_encode(&mut camera, true) else {
                        break;
                    };
                    counter.fetch_add(1, Ordering::Relaxed);
                    if frame.changed_ratio > 0.2 {
                        changes.fetch_add(1, Ordering::Release);
                    }
                    if tx.send(Some((start, Arc::new(frame)))).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100).saturating_sub(start.elapsed()));
                }
            })?;
        Ok(Self {
            rx,
            frames,
            scene,
            stop,
            worker: Some(worker),
        })
    }
    pub fn scene(&self) -> usize {
        self.scene.load(Ordering::Acquire)
    }
    pub async fn fresh(&mut self, since: Instant) -> Result<Arc<EncodedFrame>> {
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Some((start, frame)) = &*self.rx.borrow_and_update() {
                    if *start >= since {
                        return Ok(frame.clone());
                    }
                }
                self.rx.changed().await.context("Screen stream ended")?;
            }
        })
        .await
        .context("Screen stream stalled")?
    }
}

// A second wake phrase redirects the running task. Leave its audio in the ring
// so the normal listener can finish the replacement command.
pub(super) async fn interrupt(
    state: &mut ParakeetTDT,
    audio: &Samples,
    failed: &AtomicBool,
) -> Result<()> {
    let mut last = Instant::now();
    let mut checked = 0;
    let mut final_due = false;
    loop {
        tokio::time::sleep(Duration::from_millis(30)).await;
        ensure!(!failed.load(Ordering::Acquire), "Microphone disconnected");
        let clip = {
            let mut q = audio.lock().unwrap();
            if q.len() > checked {
                last = Instant::now();
            }
            ensure!(
                last.elapsed() < Duration::from_secs(3),
                "Microphone stopped"
            );

            if q.len() < checked + 3200 {
                continue;
            }
            let voiced = q[checked..].iter().any(|x| x.abs() > 0.008);
            if q.len() > 64000 {
                let n = q.len() - 64000;
                drop(q.drain(..n));
            }
            checked = q.len();
            if !voiced && !final_due {
                if checked >= 9600 && !q[checked - 9600..].iter().any(|x| x.abs() > 0.008) {
                    q.clear();
                    checked = 0;
                }
                continue;
            }
            final_due = voiced;
            zeroize::Zeroizing::new(q.to_vec())
        };
        let text = transcribe(state, &clip)?;
        let word = text
            .trim()
            .trim_end_matches(['.', '!', '?'])
            .to_ascii_lowercase();
        let stop = word.trim_matches(|c: char| !c.is_alphanumeric());
        if matches!(
            stop,
            "stop" | "cancel" | "stop now" | "pause" | "stop please"
        ) || ["stop", "cancel", "pause"].iter().any(|cmd| {
            stop.strip_suffix(cmd).is_some_and(|prefix| {
                Plan::parse(prefix.trim_end_matches([' ', ',']), true) == Plan::Wake
            })
        }) {
            audio.lock().unwrap().clear();
            bail!("Cancelled by voice");
        }
        if !matches!(Plan::parse(&text, true), Plan::Ignore) {
            bail!("New voice request");
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Commit only complete, stable, reversible clauses. Partial speech cannot type,
/// click, launch an application, or authorize a model-selected operation.
#[derive(Default)]
pub(super) struct Turn {
    pub video: Option<Video>,
    previous: Vec<Plan>,
    committed: Vec<Plan>,
    pub first_commit: Option<(usize, usize)>,
    pub scanned: usize,
}
impl Turn {
    pub fn update(
        &mut self,
        text: &str,
        need_wake: bool,
        window: VoiceWindow,
        cfg: &AppConfig,
        desktop: &CuaDesktop,
    ) -> Result<()> {
        let s = text.to_ascii_lowercase();
        if self.video.is_none()
            && matches!(
                Plan::parse(&s, need_wake),
                Plan::Task(_) | Plan::Sequence(_)
            )
        {
            self.video = Some(Video::start(cfg)?);
            crate::pill::listening();
        }
        let Some((prefix, _)) = s.rsplit_once(" then ") else {
            self.previous.clear();
            return Ok(());
        };
        let mut clauses = Vec::new();
        for part in prefix.split(" then ").take(12) {
            let part = part.trim_end_matches([',', '.']).trim_end_matches(" and");
            let plan = Plan::parse(part, need_wake && clauses.is_empty());
            if !matches!(&plan, Plan::Scroll(_) | Plan::Arrange(_))
                || matches!(&plan,Plan::Arrange(s) if s=="minimize")
            {
                break;
            }
            clauses.push(plan);
        }
        if clauses.is_empty() {
            self.previous.clear();
            return Ok(());
        }
        if self.video.is_none() {
            self.video = Some(Video::start(cfg)?);
        }
        let frames = self.video.as_ref().unwrap().frames.load(Ordering::Relaxed);
        let i = self.committed.len();
        if frames > 0
            && i < cfg.general.max_steps
            && clauses.starts_with(&self.committed)
            && self.previous.starts_with(&self.committed)
            && let Some(action) = clauses.get(i)
            && Some(action) == self.previous.get(i)
        {
            ensure!(
                !super::held(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE)
                    && VoiceWindow::current()? == window,
                "Live task cancelled"
            );
            action.dispatch(desktop, window, true)?;
            self.first_commit.get_or_insert((self.scanned, frames));
            self.committed.push(action.clone());
        }
        self.previous = clauses;
        Ok(())
    }
    pub fn remaining(&self, plan: Plan) -> Result<Plan> {
        if self.committed.is_empty() {
            return Ok(plan);
        }
        let Plan::Sequence(mut steps) = plan else {
            bail!("Speech changed after an early action. Remaining actions stopped.")
        };
        ensure!(
            steps.starts_with(&self.committed),
            "Speech changed. Remaining actions stopped."
        );
        steps.drain(..self.committed.len());
        Ok(Plan::Sequence(steps))
    }
}
