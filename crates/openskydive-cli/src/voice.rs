use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use openskydive_core::{
    Action, AppConfig, ExecutionMode,
    cua::{CuaDesktop, VoiceWindow},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RCONTROL};
use zeroize::Zeroizing;

fn held(k: u16) -> bool {
    unsafe { GetAsyncKeyState(k as i32) < 0 }
}

#[derive(Debug, PartialEq, Clone)]
enum Plan {
    Scroll(i32),
    History(bool),
    Click(String),
    Undo,
    Question(String),
    Ignore,
}
impl Plan {
    fn parse(text: &str, free: bool) -> Self {
        let lower = text
            .trim()
            .trim_end_matches(['.', '!', '?'])
            .to_ascii_lowercase();
        let mut cmd = lower.as_str();
        if free {
            let Some(rest) = cmd
                .strip_prefix("skydive ")
                .or_else(|| cmd.strip_prefix("skydive, "))
                .or_else(|| cmd.strip_prefix("sky dive "))
                .or_else(|| cmd.strip_prefix("sky dive, "))
            else {
                return Self::Ignore;
            };
            cmd = rest.trim();
        }
        match cmd {
            "scroll down" => Self::Scroll(-480),
            "scroll up" => Self::Scroll(480),
            "go back" => Self::History(false),
            "go forward" => Self::History(true),
            "undo" | "undo that" => Self::Undo,
            "" | "cancel" | "stop" => Self::Ignore,
            _ => {
                if let Some(label) = cmd.strip_prefix("click ") {
                    let name = label.trim();
                    if name.is_empty()
                        || name.len() > 80
                        || name.contains([',', ';'])
                        || name.split_whitespace().any(|w| {
                            matches!(
                                w,
                                "delete"
                                    | "buy"
                                    | "purchase"
                                    | "send"
                                    | "pay"
                                    | "submit"
                                    | "remove"
                                    | "confirm"
                                    | "and"
                                    | "wait"
                            )
                        })
                    {
                        Self::Ignore
                    } else {
                        Self::Click(name.into())
                    }
                } else {
                    Self::Question(cmd.to_owned())
                }
            }
        }
    }
    fn inverse(&self) -> Option<Self> {
        match self {
            Self::Scroll(d) => Some(Self::Scroll(-d)),
            Self::History(f) => Some(Self::History(!f)),
            _ => None,
        }
    }
    fn dispatch(&self, desktop: &CuaDesktop, window: VoiceWindow, execute: bool) -> Result<()> {
        let action = match self {
            Self::Scroll(dy) => Action::Scroll { dx: 0, dy: *dy },
            Self::History(f) => Action::Key {
                chord: if *f { "alt+right" } else { "alt+left" }.into(),
            },
            Self::Click(name) => return desktop.voice_step(window, None, Some(name), execute),
            _ => anyhow::bail!("No desktop action"),
        };
        desktop.voice_step(window, Some(&action), None, execute)
    }
}

fn decode(state: &mut WhisperState, samples: &[f32], free: bool) -> Result<Plan> {
    if samples.len() < 3200 {
        return Ok(Plan::Ignore);
    }
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    p.set_language(Some("en"));
    p.set_no_context(true);
    p.set_single_segment(true);
    p.set_n_threads(8);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_timestamps(false);
    state.full(p, samples)?;
    let text = Zeroizing::new(state.as_iter().map(|s| s.to_string()).collect::<String>());
    Ok(Plan::parse(&text, free))
}

#[derive(Default)]
struct Speech {
    samples: Zeroizing<Vec<f32>>,
    scanned: usize,
    last: usize,
    onset: usize,
}
impl Speech {
    // Scan 10 ms blocks once. Keep a short lead-in for quiet consonants.
    fn scan(&mut self) {
        while self.scanned + 160 <= self.samples.len() {
            let frame = &self.samples[self.scanned..self.scanned + 160];
            if frame.iter().map(|s| s * s).sum::<f32>() > 160.0 * 0.008 * 0.008 {
                if self.last == 0 {
                    self.onset = self.scanned.saturating_sub(3200)
                }
                self.last = self.scanned + 160;
            }
            self.scanned += 160;
        }
    }
    fn quiet_ms(&self) -> usize {
        (self.scanned - self.last) / 16
    }
}

fn listen_once<T: cpal::SizedSample + cpal::Sample>(
    mic: &cpal::Device,
    config: &cpal::StreamConfig,
    state: &mut WhisperState,
    free: bool,
) -> Result<Option<(VoiceWindow, Plan)>>
where
    f32: cpal::FromSample<T>,
{
    let audio = Arc::new(Mutex::new(Zeroizing::new(Vec::new())));
    let dest = audio.clone();
    let failed = Arc::new(AtomicBool::new(false));
    let error = failed.clone();
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as usize;
    let mut sum = 0.;
    let mut count = 0;
    let mut phase = 0;
    let stream = mic.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut v = dest.lock().unwrap();
            for frame in data.chunks_exact(channels) {
                sum += frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
                count += 1;
                phase += 16000;
                if phase >= rate {
                    if v.len() < 240001 {
                        v.push(sum / count as f32);
                    }
                    phase -= rate;
                    count = 0;
                    sum = 0.;
                }
            }
        },
        move |_| error.store(true, Ordering::Release),
        None,
    )?;
    stream.play()?;
    let mut speech = Speech::default();
    let mut target = None;
    let mut draft = None;
    let mut released = false;
    loop {
        if held(VK_ESCAPE) {
            return Ok(None);
        }
        ensure!(!failed.load(Ordering::Acquire), "Microphone disconnected");
        if !free && !held(VK_RCONTROL) && !released {
            stream.pause()?;
            released = true
        }
        speech.samples.extend(audio.lock().unwrap().drain(..));
        speech.scan();
        if free && speech.last == 0 && speech.scanned >= 6400 {
            drop(speech.samples.drain(..3200));
            speech.scanned -= 3200;
        }
        if speech.last != 0 && target.is_none() {
            target = Some(VoiceWindow::current()?)
        }
        if speech.samples.len() >= 240000 {
            eprintln!("Command exceeded 15 seconds. Discarded.");
            while !free && held(VK_RCONTROL) {
                sleep(Duration::from_millis(10))
            }
            return Ok(target.map(|w| (w, Plan::Ignore)));
        }
        let finished = if free {
            speech.last > 0 && speech.quiet_ms() >= 360
        } else {
            released
        };
        if speech.last != 0
            && (finished || speech.quiet_ms() >= 70)
            && !matches!(draft,Some((end,_)) if end==speech.last)
        {
            let plan = decode(state, &speech.samples[speech.onset..], free)?;
            draft = Some((speech.last, plan));
            // New audio may contain a correction. Drain it before any dispatch.
            if !released {
                continue;
            }
        }
        if finished {
            return Ok(target.map(|w| (w, draft.map(|(_, plan)| plan).unwrap_or(Plan::Ignore))));
        }
        sleep(Duration::from_millis(6));
    }
}
pub async fn listen(mut cfg: AppConfig, model: String, execute: bool, free: bool) -> Result<()> {
    let ctx = WhisperContext::new_with_params(&model, WhisperContextParameters::default())?;
    let mut state = ctx.create_state()?;
    let mic = cpal::default_host()
        .default_input_device()
        .context("No default microphone")?;
    let format = mic.default_input_config()?;
    let config = format.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 >= 16000,
        "Select a microphone at 16 kHz or higher"
    );
    let desktop = CuaDesktop::new()?;
    let mut undo: Option<(VoiceWindow, Plan, Instant)> = None;
    cfg.general.mode = ExecutionMode::Guide;
    cfg.general.max_steps = 1;
    println!(
        "{} Esc exits. Execute: {execute}",
        if free {
            "Hands-free mic active. Say Skydive before each command."
        } else {
            "Hold Right Ctrl to talk."
        }
    );
    loop {
        while !free && !held(VK_RCONTROL) {
            if held(VK_ESCAPE) {
                return Ok(());
            }
            sleep(Duration::from_millis(6))
        }
        let command = match format.sample_format() {
            cpal::SampleFormat::F32 => listen_once::<f32>(&mic, &config, &mut state, free)?,
            cpal::SampleFormat::I16 => listen_once::<i16>(&mic, &config, &mut state, free)?,
            cpal::SampleFormat::U16 => listen_once::<u16>(&mic, &config, &mut state, free)?,
            _ => anyhow::bail!("Unsupported microphone format"),
        };
        let Some((window, mut plan)) = command else {
            if free || held(VK_ESCAPE) {
                return Ok(());
            }
            continue;
        };
        if held(VK_ESCAPE) {
            return Ok(());
        }
        if plan == Plan::Ignore {
            continue;
        }
        if VoiceWindow::current()? != window {
            eprintln!("Window changed. Skipped.");
            continue;
        }
        if let Plan::Question(text) = plan {
            let task =
                format!("Answer in text with say then done. Do not take any action. User: {text}");
            if let Err(e) = super::run_command(cfg.clone(), task, true, false, false).await {
                eprintln!("Screen question failed: {e}")
            }
            continue;
        }
        let undoing = plan == Plan::Undo;
        if undoing {
            let Some((_, inverse, _)) = undo
                .take()
                .filter(|(w, _, t)| *w == window && t.elapsed() < Duration::from_secs(30))
            else {
                println!("No recent reversible command in this window.");
                continue;
            };
            plan = inverse;
        }
        undo = None;
        if let Err(e) = plan.dispatch(&desktop, window, execute) {
            eprintln!("Skipped: {e}");
            continue;
        }
        if !undoing {
            undo = plan.inverse().map(|p| (window, p, Instant::now()))
        }
        println!("{} {plan:?}", if execute { "Sent" } else { "Preview" });
    }
}

#[test]
fn voice_rules() {
    assert_eq!(
        Plan::parse("Skydive, scroll down.", true),
        Plan::Scroll(-480)
    );
    assert_eq!(Plan::parse("scroll down", true), Plan::Ignore);
    assert_eq!(
        Plan::parse("Click Settings.", false),
        Plan::Click("settings".into())
    );
    assert_eq!(Plan::parse("Click Send", false), Plan::Ignore);
    assert_eq!(Plan::History(true).inverse(), Some(Plan::History(false)));
    assert_eq!(Plan::Click("settings".into()).inverse(), None);
    assert!(matches!(
        Plan::parse("scroll down, no wait", false),
        Plan::Question(_)
    ));
}
#[test]
fn speech_after_pause_invalidates_draft() {
    let mut speech = Speech::default();
    speech.samples.extend(vec![0.1; 4800]);
    speech.samples.extend(vec![0.; 1600]);
    speech.scan();
    let end = speech.last;
    assert_eq!(speech.quiet_ms(), 100);
    speech.samples.extend(vec![0.1; 160]);
    speech.scan();
    assert_ne!(end, speech.last);
    assert_eq!(speech.quiet_ms(), 0);
}
#[test]
#[ignore = "Requires WHISPER_MODEL and 16 kHz mono signed VOICE_PCM"]
fn speech_fixture() {
    let ctx = WhisperContext::new_with_params(
        &std::env::var("WHISPER_MODEL").unwrap(),
        WhisperContextParameters::default(),
    )
    .unwrap();
    let mut state = ctx.create_state().unwrap();
    let bytes = std::fs::read(std::env::var("VOICE_PCM").unwrap()).unwrap();
    let samples: Vec<_> = bytes
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
        .collect();
    let mut times = vec![];
    for _ in 0..6 {
        let start = Instant::now();
        let plan = decode(
            &mut state,
            &samples,
            std::env::var_os("VOICE_FREE_TEST").is_some(),
        )
        .unwrap();
        times.push(start.elapsed().as_millis());
        assert_eq!(plan, Plan::Scroll(-480));
    }
    println!("Audio to plan in ms (cold then five warm): {times:?}");
}
#[test]
#[ignore = "Run only through scripts/benchmark-voice.ps1 with its isolated test window"]
fn voice_click_fixture() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};
    let ctx = WhisperContext::new_with_params(
        &std::env::var("WHISPER_MODEL").unwrap(),
        WhisperContextParameters::default(),
    )
    .unwrap();
    let mut state = ctx.create_state().unwrap();
    let desktop = CuaDesktop::new().unwrap();
    let hwnd = std::env::var("VOICE_HWND")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let bytes = std::fs::read(std::env::var("VOICE_PCM").unwrap()).unwrap();
    let samples: Vec<_> = bytes
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
        .collect();
    let title = || {
        let mut buf = [0u16; 100];
        let n = unsafe { GetWindowTextW(hwnd as _, buf.as_mut_ptr(), 100) };
        String::from_utf16_lossy(&buf[..n as usize])
    };
    for n in 0..6 {
        let window = VoiceWindow::current().unwrap();
        assert_eq!(unsafe { GetForegroundWindow() } as usize, hwnd);
        assert_eq!(title(), format!("Skydive isolated fixture {n}"));
        let start = Instant::now();
        let plan = decode(
            &mut state,
            &samples,
            std::env::var_os("VOICE_FREE_TEST").is_some(),
        )
        .unwrap();
        let recognition = start.elapsed();
        assert_eq!(plan, Plan::Click("settings".into()));
        plan.dispatch(&desktop, window, true).unwrap();
        let expected = format!("Skydive isolated fixture {}", n + 1);
        while title() != expected && start.elapsed() < Duration::from_secs(3) {
            sleep(Duration::from_millis(1))
        }
        assert_eq!(title(), expected);
        println!(
            "Verified click {}: recognition={} ms total={} ms",
            n + 1,
            recognition.as_millis(),
            start.elapsed().as_millis()
        );
    }
}
