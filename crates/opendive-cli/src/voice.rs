use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opendive_core::{
    Action, AppConfig,
    cua::{CuaDesktop, VoiceWindow},
};
use parakeet_rs::{ExecutionConfig, ParakeetTDT, Transcriber};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RCONTROL};
use zeroize::Zeroizing;

mod live;
mod omni;
mod task;

fn held(k: u16) -> bool {
    unsafe { GetAsyncKeyState(k as i32) < 0 }
}

#[derive(Debug, PartialEq, Clone)]
enum Plan {
    Wake,
    Task(String),
    Sequence(Vec<Plan>),
    App(String, bool),
    Arrange(String),
    Shortcut(&'static str),
    SystemKeys(&'static [u16]),
    Dictate(String),
    Scroll(i32),
    History(bool),
    Click(String),
    Undo,
    Question(String),
    Unsupported,
    Ignore,
}
impl Plan {
    fn parse(text: &str, free: bool) -> Self {
        Self::with_word(
            text,
            free,
            WAKE.get().map(String::as_str).unwrap_or("opendive"),
        )
    }
    fn with_word(text: &str, free: bool, word: &str) -> Self {
        let lower = text
            .trim()
            .trim_end_matches(['.', '!', '?'])
            .to_ascii_lowercase();
        let mut cmd = lower.as_str();
        let prefix = std::iter::once(word)
            .chain(
                ["open dive", "skydive", "sky dive", "skyedive", "sky-dive"]
                    .into_iter()
                    .filter(|_| word == "opendive"),
            )
            .find_map(|word| {
                cmd.strip_prefix(word).filter(|tail| {
                    tail.is_empty() || tail.starts_with([' ', ',', '.', '!', '?', ':'])
                })
            });
        if let Some(rest) = prefix {
            cmd = rest.trim_start_matches([' ', ',', '.', '!', '?', ':']);
            if cmd.is_empty() {
                return Self::Wake;
            }
        } else if free {
            return Self::Ignore;
        }
        let cmd = cmd
            .strip_prefix("please ")
            .unwrap_or(cmd)
            .trim_end_matches(", please")
            .trim_end_matches(" please");
        let cmd = cmd
            .strip_prefix("can you ")
            .or_else(|| cmd.strip_prefix("could you "))
            .unwrap_or(cmd);
        if let Some(goal) = cmd
            .strip_prefix("take over")
            .or_else(|| cmd.strip_prefix("takeover"))
            .filter(|s| s.starts_with([' ', ',', ':', '.']))
        {
            let goal = goal.trim_start_matches([' ', ',', ':', '.']);
            let goal = goal.strip_prefix("and ").unwrap_or(goal);
            return if goal.is_empty() {
                Self::Ignore
            } else {
                Self::Task(goal.into())
            };
        }
        if !cmd.starts_with("type ") && cmd.contains(" then ") {
            let original = text.trim().trim_end_matches(['.', '!', '?']);
            let offset = lower.find(cmd).unwrap();
            let mut steps = Vec::new();
            let mut pos = 0;
            for part in cmd.split(" then ") {
                let end = pos + part.len();
                let part = original[offset + pos..offset + end].trim_end_matches([',', '.']);
                let part = if part.to_ascii_lowercase().ends_with(" and") {
                    &part[..part.len() - 4]
                } else {
                    part
                };
                let next = Self::with_word(part, false, word);
                if steps.len() >= 12
                    || matches!(
                        next,
                        Self::Ignore
                            | Self::Wake
                            | Self::Unsupported
                            | Self::Undo
                            | Self::Sequence(_)
                    )
                    || matches!(steps.last(), Some(Self::Task(_) | Self::Question(_)))
                {
                    return Self::Unsupported;
                }
                steps.push(next);
                pos = end + 6;
            }
            return Self::Sequence(steps);
        }
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        match cmd {
            "open settings" | "open windows settings" => Self::SystemKeys(&[VK_LWIN, VK_I]),
            "open file explorer" | "open explorer" | "open files" => {
                Self::SystemKeys(&[VK_LWIN, VK_E])
            }
            "show desktop" | "show the desktop" => Self::SystemKeys(&[VK_LWIN, VK_D]),
            "snap left" | "snap window left" => Self::SystemKeys(&[VK_LWIN, VK_LEFT]),
            "snap right" | "snap window right" => Self::SystemKeys(&[VK_LWIN, VK_RIGHT]),
            "volume up" | "turn up the volume" => Self::SystemKeys(&[VK_VOLUME_UP]),
            "volume down" | "turn down the volume" => Self::SystemKeys(&[VK_VOLUME_DOWN]),
            "toggle mute" => Self::SystemKeys(&[VK_VOLUME_MUTE]),
            "play pause" | "toggle playback" => Self::SystemKeys(&[VK_MEDIA_PLAY_PAUSE]),
            "next track" | "next song" => Self::SystemKeys(&[VK_MEDIA_NEXT_TRACK]),
            "previous track" | "previous song" => Self::SystemKeys(&[VK_MEDIA_PREV_TRACK]),
            "minimize" | "minimize window" | "minimize this window" => {
                Self::Arrange("minimize".into())
            }
            "maximize" | "maximize window" | "maximize this window" => {
                Self::Arrange("maximize".into())
            }
            "restore window" | "restore this window" => Self::Arrange("restore".into()),
            "new tab" | "open a new tab" | "open new tab" => Self::Shortcut("ctrl+t"),
            "next tab" | "switch to the next tab" => Self::Shortcut("ctrl+tab"),
            "previous tab" => Self::Shortcut("ctrl+shift+tab"),
            "reopen closed tab" => Self::Shortcut("ctrl+shift+t"),
            "reload" | "refresh" | "refresh page" => Self::Shortcut("ctrl+r"),
            "find" | "find on page" => Self::Shortcut("ctrl+f"),
            "select all" => Self::Shortcut("ctrl+a"),
            "copy" | "copy that" => Self::Shortcut("ctrl+c"),
            "paste" | "paste that" => Self::Shortcut("ctrl+v"),
            "zoom in" => Self::Shortcut("ctrl+="),
            "zoom out" => Self::Shortcut("ctrl+-"),
            "reset zoom" => Self::Shortcut("ctrl+0"),
            "scroll down" => Self::Scroll(-480),
            "scroll up" => Self::Scroll(480),
            "go back" => Self::History(false),
            "go forward" => Self::History(true),
            "undo" | "undo that" => Self::Undo,
            "" | "cancel" | "stop" => Self::Ignore,
            _ => {
                for prefix in ["open ", "launch ", "start ", "switch to ", "bring up "] {
                    if let Some(name) = cmd.strip_prefix(prefix) {
                        let name = name.trim().trim_end_matches(" app");
                        if name.is_empty()
                            || name.len() > 90
                            || name.contains([';', '/', '\\', ':'])
                        {
                            return Self::Ignore;
                        }
                        return Self::App(name.to_owned(), prefix == "switch to ");
                    }
                }
                if let Some(content) = cmd.strip_prefix("type ") {
                    if content.is_empty() || content.contains(['\r', '\n']) {
                        return Self::Ignore;
                    }
                    let raw = text.trim().trim_end_matches(['.', '!', '?']);
                    let offset = lower.len()
                        - lower
                            .trim_end_matches(", please")
                            .trim_end_matches(" please")
                            .len();
                    let end = raw.len() - offset;
                    return Self::Dictate(
                        raw.get(end - content.len()..end)
                            .unwrap_or(content)
                            .to_owned(),
                    );
                }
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
                } else if matches!(
                    cmd.split_whitespace().next(),
                    Some(
                        "what"
                            | "which"
                            | "who"
                            | "why"
                            | "where"
                            | "when"
                            | "how"
                            | "is"
                            | "are"
                            | "do"
                            | "does"
                            | "can"
                            | "describe"
                            | "explain"
                            | "summarize"
                            | "read"
                            | "tell"
                            | "show"
                    )
                ) || cmd.starts_with("what's ")
                    || text.trim_end().ends_with('?')
                {
                    Self::Question(cmd.to_owned())
                } else {
                    Self::Unsupported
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
            Self::App(name, switch) => return desktop.open_app(name, *switch, execute),
            Self::SystemKeys(keys) => {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
                if execute {
                    ensure!(VoiceWindow::current()? == window, "Active window changed");
                    ensure!(
                        ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
                            .into_iter()
                            .any(held),
                        "Release modifier keys first"
                    );
                    let inputs: Vec<_> = keys
                        .iter()
                        .chain(keys.iter().rev())
                        .enumerate()
                        .map(|(i, &key)| {
                            let mut input: INPUT = unsafe { std::mem::zeroed() };
                            input.r#type = INPUT_KEYBOARD;
                            input.Anonymous.ki.wVk = key;
                            input.Anonymous.ki.dwFlags =
                                if i >= keys.len() { KEYEVENTF_KEYUP } else { 0 }
                                    | if matches!(key, VK_E | VK_D | VK_I) {
                                        0
                                    } else {
                                        KEYEVENTF_EXTENDEDKEY
                                    };
                            input
                        })
                        .collect();
                    let sent = unsafe {
                        SendInput(
                            inputs.len() as u32,
                            inputs.as_ptr(),
                            std::mem::size_of::<INPUT>() as i32,
                        )
                    };
                    ensure!(
                        sent as usize == inputs.len(),
                        "Windows blocked the shortcut"
                    );
                }
                return Ok(());
            }
            Self::Shortcut(chord) => Action::Key {
                chord: chord.to_string(),
            },
            Self::Arrange(cmd) => return window.arrange(cmd, execute),
            Self::Dictate(text) => Action::Type { text: text.clone() },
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

fn load_model(dir: &str) -> Result<ParakeetTDT> {
    let path = std::path::Path::new(dir);
    for stem in ["encoder-model", "decoder_joint-model"] {
        ensure!(
            path.join(format!("{stem}.int8.onnx")).is_file()
                && !path.join(format!("{stem}.onnx")).exists(),
            "Expected Parakeet INT8 files in {dir}"
        );
    }
    ensure!(
        !path.join("encoder.onnx").exists(),
        "Use a dedicated INT8 model directory"
    );
    let dll = std::env::var_os("ORT_DYLIB_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap_or_default()
                .ancestors()
                .map(|dir| dir.join("ort/onnxruntime-win-x64-1.31.1/lib/onnxruntime.dll"))
                .find(|p| p.is_file())
                .unwrap_or_default()
        });
    ensure!(
        dll.is_file(),
        "Run scripts/voice.ps1 to install ONNX Runtime"
    );
    let env = parakeet_rs::ort::init_from(dll)?.build()?;
    let cfg = ExecutionConfig::new()
        .with_environment(env)
        .with_intra_threads(6);
    Ok(ParakeetTDT::from_pretrained(path, Some(cfg))?)
}

#[cfg(test)]
fn decode(state: &mut ParakeetTDT, samples: &[f32], free: bool) -> Result<Plan> {
    Ok(Plan::parse(&transcribe(state, samples)?, free))
}
fn transcribe(state: &mut ParakeetTDT, samples: &[f32]) -> Result<Zeroizing<String>> {
    if samples.len() < 2400 {
        return Ok(Zeroizing::new(String::new()));
    }
    let result = state.transcribe_samples(samples.to_vec(), 16000, 1, None)?;
    let text = Zeroizing::new(result.text);

    Ok(text)
}

#[derive(Default)]
struct Speech {
    samples: Zeroizing<Vec<f32>>,
    scanned: usize,
    last: usize,
    onset: usize,
    level: f32,
}
impl Speech {
    // Scan 10 ms blocks once. Keep a short lead-in for quiet consonants.
    fn scan(&mut self) {
        while self.scanned + 160 <= self.samples.len() {
            let frame = &self.samples[self.scanned..self.scanned + 160];
            self.level = (frame.iter().map(|s| s * s).sum::<f32>() / 160.).sqrt();
            if self.level > 0.008 {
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

static SILENCE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
static WAKE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
fn wake() -> &'static str {
    WAKE.get().map(String::as_str).unwrap_or("opendive")
}

fn start_mic<T: cpal::SizedSample + cpal::Sample>(
    mic: &cpal::Device,
    config: &cpal::StreamConfig,
    tap: omni::Tap,
) -> Result<(cpal::Stream, Samples, Arc<AtomicBool>)>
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
            let first = v.len();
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
            tap.append(&v[first..]);
        },
        move |_| error.store(true, Ordering::Release),
        None,
    )?;
    stream.play()?;
    Ok((stream, audio, failed))
}

type Samples = Arc<Mutex<Zeroizing<Vec<f32>>>>;
fn detect(
    state: &mut ParakeetTDT,
    free: bool,
    audio: Samples,
    failed: Arc<AtomicBool>,
    pause: impl Fn() -> Result<()>,
    mut live: Option<(&mut live::Turn, &AppConfig, &CuaDesktop)>,
) -> Result<Option<(VoiceWindow, Plan)>> {
    let mut speech = Speech::default();
    let mut target = None;
    let mut draft = None;
    let mut released = false;
    let mut awake = !free;
    let mut prefix = Zeroizing::new(String::new());
    let silence = *SILENCE.get().unwrap_or(&850);
    let mut last_audio = Instant::now();
    loop {
        if held(VK_ESCAPE) {
            return Ok(None);
        }
        ensure!(!failed.load(Ordering::Acquire), "Microphone disconnected");
        if !free && !held(VK_RCONTROL) && !released {
            pause()?;
            released = true
        }
        {
            let mut batch = audio.lock().unwrap();
            if !batch.is_empty() {
                last_audio = Instant::now()
            }
            ensure!(
                released || last_audio.elapsed() < Duration::from_secs(3),
                "No microphone samples. Check the Windows input device and permissions."
            );
            speech.samples.extend(batch.drain(..));
        }
        speech.scan();
        if free && speech.last == 0 && speech.scanned >= 6400 {
            drop(speech.samples.drain(..3200));
            speech.scanned -= 3200;
        }
        if speech.last != 0 && target.is_none() {
            target = VoiceWindow::current().ok();
        }
        if awake && speech.last > 0 {
            crate::pill::level(if speech.quiet_ms() < 50 {
                speech.level
            } else {
                0.
            });
        }
        if let Some((turn, cfg, desktop)) = live.as_mut()
            && let Some(window) = target
            && speech.last > 0
            && speech.quiet_ms() < 160
            && speech.scanned >= turn.scanned + 6400
            && (awake || turn.video.is_some() || speech.scanned <= 16_000 * 4)
            && speech.scanned < 16_000 * 20
        {
            turn.scanned = speech.scanned;
            let partial = transcribe(state, &speech.samples[speech.onset..])?;
            if prefix.is_empty() {
                let plan = Plan::parse(&partial, !awake);
                if matches!(
                    plan,
                    Plan::Task(_)
                        | Plan::Sequence(_)
                        | Plan::Question(_)
                        | Plan::Scroll(_)
                        | Plan::Arrange(_)
                ) || (partial.contains(" then ") && (awake || plan != Plan::Ignore))
                {
                    turn.begin(cfg, &speech.samples[speech.onset..], &audio)?;
                }
                if turn.allow_actions {
                    turn.update(&partial, !awake, window, cfg, desktop)?;
                }
            }
        }
        // Keep audio memory bounded even if a speaker never pauses.
        if speech.samples.len() >= 16_000 * 20 && !released && speech.last > 160 {
            // Leave the final voiced frame and trailing silence for endpoint detection.
            let cut = speech.last.saturating_sub(160);
            let spoken = transcribe(state, &speech.samples[speech.onset.min(cut)..cut])?;
            if awake || !prefix.is_empty() || !matches!(Plan::parse(&spoken, true), Plan::Ignore) {
                prefix.push_str(&spoken);
                prefix.push(' ');
                if !awake {
                    crate::pill::listening();
                }
            } else {
                target = None
            }
            let tail = speech.samples.split_off(cut.max(160));
            if let Some((turn, _, _)) = live.as_mut() {
                turn.scanned = 0;
            }
            speech = Speech::default();
            speech.samples = Zeroizing::new(tail);
            draft = None;
            continue;
        }
        if speech.last > 0
            && (released || speech.quiet_ms() >= 160)
            && !matches!(draft,Some((end,_)) if end==speech.last)
        {
            let spoken = transcribe(state, &speech.samples[speech.onset..])?;
            let plan = Plan::parse(&format!("{}{}", prefix.as_str(), spoken.as_str()), !awake);
            if !awake && !matches!(plan, Plan::Ignore | Plan::Wake) {
                crate::pill::listening();
            }
            draft = Some((speech.last, plan));
            if !released {
                continue;
            }
        }
        if free
            && !awake
            && speech.quiet_ms() >= 200
            && matches!(draft,Some((end,Plan::Wake)) if end==speech.last)
        {
            // The next utterance gets its own target. There is no command-start timer.
            awake = true;
            target = None;
            draft = None;
            prefix.clear();
            if let Some((turn, _, _)) = live.as_mut() {
                turn.scanned = 0;
            }
            speech = Speech::default();
            crate::pill::listening();
            continue;
        }
        if released || (free && speech.last > 0 && speech.quiet_ms() >= silence) {
            let plan = draft.take().map(|(_, plan)| plan).unwrap_or(Plan::Ignore);
            if free && (plan == Plan::Wake || (!awake && plan == Plan::Ignore)) {
                crate::pill::idle();
                if plan == Plan::Wake {
                    awake = true;
                    crate::pill::listening();
                }
                if let Some((turn, _, _)) = live.as_mut() {
                    turn.reset();
                }
                speech = Speech::default();
                target = None;
                prefix.clear();
                continue;
            }
            if free && target.is_none() {
                crate::pill::idle();
                return Ok(Some((VoiceWindow::current()?, Plan::Ignore)));
            }
            let plan = if let Some((turn, cfg, _)) = live {
                if matches!(
                    plan,
                    Plan::Task(_)
                        | Plan::Sequence(_)
                        | Plan::Question(_)
                        | Plan::Scroll(_)
                        | Plan::Arrange(_)
                ) {
                    turn.begin(cfg, &speech.samples[speech.onset..], &audio)?;
                }
                turn.remaining(plan)?
            } else {
                plan
            };
            return Ok(target.map(|w| (w, plan)));
        }
        sleep(Duration::from_millis(6));
    }
}
fn replay_voice(
    state: &mut ParakeetTDT,
    path: std::path::PathBuf,
    silence_ms: u64,
) -> Result<(VoiceWindow, Plan)> {
    let bytes = Zeroizing::new(std::fs::read(path)?);
    ensure!(
        bytes.len() % 2 == 0 && bytes.len() <= 16000 * 2 * 20,
        "Expected at most 20 seconds of 16 kHz mono PCM"
    );
    let audio: Samples = Arc::default();
    let dest = audio.clone();
    let failed = Arc::new(AtomicBool::new(false));
    let ended = failed.clone();
    std::thread::spawn(move || {
        for chunk in bytes.chunks(320) {
            dest.lock().unwrap().extend(
                chunk
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0),
            );
            sleep(Duration::from_millis(10));
        }
        dest.lock()
            .unwrap()
            .extend(vec![0.; (silence_ms as usize + 250) * 16]);
        sleep(Duration::from_secs(2));
        ended.store(true, Ordering::Release)
    });

    detect(state, true, audio, failed, || Ok(()), None)
        .context("Audio replay failed")?
        .context("Replay cancelled")
}

pub async fn listen(
    mut cfg: AppConfig,
    model: String,
    execute: bool,
    free: bool,
    word: String,
    silence_ms: u64,
    replay: Option<std::path::PathBuf>,
) -> Result<()> {
    let display_word = word.trim().to_owned();
    let word = display_word.to_ascii_lowercase();
    ensure!(
        word.chars().any(char::is_alphanumeric)
            && word.chars().count() <= 32
            && word
                .chars()
                .all(|c| c.is_alphanumeric() || c == ' ' || c == '-'),
        "Use a wake phrase of 1 to 32 letters, digits, spaces or hyphens"
    );
    let _ = WAKE.set(word);
    let _ = SILENCE.set(silence_ms as usize);
    let _pill = crate::pill::start()?;
    let mut desktop = CuaDesktop::new()?;
    if let Ok(model) = std::env::var("OPENDIVE_VISION_MODEL") {
        cfg.inference.model = model;
    }
    let mut vision = crate::vision::Vision::new(&cfg)?;
    let mut state = load_model(&model)?;
    if let Some(path) = replay {
        println!("Replay input ready.");
        let (window, Plan::Question(text)) = replay_voice(&mut state, path, silence_ms)? else {
            anyhow::bail!("Expected a spoken screen question")
        };
        ensure!(window == VoiceWindow::current()?, "Window changed");
        return ask(&mut vision, &mut cfg, &mut desktop, &text).await;
    }
    let mic = cpal::default_host()
        .default_input_device()
        .context("No default microphone")?;
    println!("Parakeet v3 INT8 | Microphone: {}", mic.name()?);
    let format = mic.default_input_config()?;
    let config = format.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 >= 16000,
        "Select a microphone at 16 kHz or higher"
    );

    let engine = omni::Engine::open(&cfg)?;
    ensure!(
        engine.is_none() || free,
        "Continuous input requires -HandsFree"
    );
    let tap = omni::Tap::default();
    let (stream, audio, failed) = match format.sample_format() {
        cpal::SampleFormat::F32 => start_mic::<f32>(&mic, &config, tap.clone())?,
        cpal::SampleFormat::I16 => start_mic::<i16>(&mic, &config, tap.clone())?,
        cpal::SampleFormat::U16 => start_mic::<u16>(&mic, &config, tap.clone())?,
        _ => anyhow::bail!("Unsupported microphone format"),
    };
    if !free {
        stream.pause()?;
    }
    let mut undo: Option<(VoiceWindow, Plan, Instant)> = None;

    println!(
        "{} Esc exits. Execute: {execute}",
        if free {
            format!(
                "Hands-free mic active. Say {}, then speak when the waveform appears.",
                wake()
            )
        } else {
            "Hold Right Ctrl to talk.".to_owned()
        }
    );
    loop {
        while !free && !held(VK_RCONTROL) {
            if held(VK_ESCAPE) {
                return Ok(());
            }
            sleep(Duration::from_millis(6))
        }
        if !free {
            crate::pill::listening();
            audio.lock().unwrap().clear();
            stream.play()?;
        }
        let mut turn = live::Turn {
            engine: engine.clone(),
            tap: tap.clone(),
            allow_actions: execute,
            ..Default::default()
        };
        let command = match detect(
            &mut state,
            free,
            audio.clone(),
            failed.clone(),
            || Ok(stream.pause()?),
            ((execute || engine.is_some()) && free).then_some((&mut turn, &cfg, &desktop)),
        ) {
            Ok(command) => command,
            Err(e) if !failed.load(Ordering::Acquire) && turn.video.is_some() => {
                crate::pill::show("Stopped", &e.to_string(), 4);
                continue;
            }
            Err(e) => return Err(e),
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
        if plan == Plan::Unsupported {
            crate::pill::show(
                "Command unavailable",
                "Try opening an app or asking about the screen.",
                4,
            );
            continue;
        }
        if plan == Plan::Wake {
            crate::pill::idle();
            continue;
        }
        if plan == Plan::Ignore {
            crate::pill::idle();
            continue;
        }
        if VoiceWindow::current()? != window {
            crate::pill::show("Window changed", "Command skipped", 3);
            eprintln!("Window changed. Skipped.");
            continue;
        }
        if matches!(plan, Plan::Task(_) | Plan::Sequence(_)) {
            undo = None;
            if !execute {
                crate::pill::show("Preview", "Task ready. No input sent.", 3);
                continue;
            }
            let result = {
                let work = task::run(
                    &mut vision,
                    &mut cfg,
                    &mut desktop,
                    window,
                    plan,
                    turn.video.take(),
                );
                tokio::select! {
                    biased;
                    stop=live::interrupt(&mut state,&audio,&failed), if free => stop.map(|_|None),
                    result=work=>result
                }
            };
            match result {
                Ok(Some(answer)) => {
                    println!("OpenDive: {answer}");
                    crate::pill::show("OpenDive", &answer, 12);
                }
                Ok(None) => crate::pill::idle(),
                Err(e) => {
                    crate::pill::show("Task stopped", &e.to_string(), 6);
                    eprintln!("Task stopped: {e:#}");
                }
            }
            continue;
        }
        if let Plan::Question(text) = plan {
            let question = async {
                if let Some(video) = turn.video.as_ref().filter(|v| v.is_native()) {
                    crate::pill::show("Reading screen", "", 90);
                    let answer = video
                        .infer(format!(
                            "Answer the spoken question briefly using the current image: {text}"
                        ))
                        .await?;
                    println!("OpenDive: {answer}");
                    crate::pill::show("OpenDive", &answer, 12);
                    Ok(())
                } else {
                    ask(&mut vision, &mut cfg, &mut desktop, &text).await
                }
            };
            let result = tokio::select! {
                biased;
                stop=live::interrupt(&mut state,&audio,&failed), if free=>stop,
                result=question=>result,
            };
            if let Err(e) = result {
                crate::pill::show("Question failed", "See the terminal for details", 6);
                eprintln!("Screen question failed: {e:#}")
            }
            continue;
        }
        let undoing = plan == Plan::Undo;
        if undoing {
            let Some((_, inverse, _)) = undo
                .take()
                .filter(|(w, _, t)| *w == window && t.elapsed() < Duration::from_secs(30))
            else {
                crate::pill::show("Undo unavailable", "No recent navigation in this window", 4);
                println!("No recent reversible command in this window.");
                continue;
            };
            plan = inverse;
        }
        undo = None;
        if let Err(e) = plan.dispatch(&desktop, window, execute) {
            crate::pill::show("Skipped", &e.to_string(), 4);
            eprintln!("Skipped: {e}");
            continue;
        }
        if !undoing {
            undo = plan.inverse().map(|p| (window, p, Instant::now()))
        }
        if execute {
            crate::pill::idle()
        } else {
            crate::pill::show("Preview", "No input sent", 2)
        }
    }
}

#[test]
fn voice_rules() {
    assert_eq!(Plan::with_word("Nova!", true, "nova"), Plan::Wake);
    assert_eq!(Plan::with_word("Skydive", true, "nova"), Plan::Ignore);
    assert_eq!(
        Plan::with_word("Nova, scroll down", true, "nova"),
        Plan::Scroll(-480)
    );
    for word in ["Skydive.", "Sky dive!", "Skyedive", "Sky-dive,"] {
        assert_eq!(Plan::parse(word, true), Plan::Wake);
    }
    assert_eq!(Plan::parse("skydiver", true), Plan::Ignore);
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
        Plan::Unsupported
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
#[ignore = "Requires PARAKEET_MODEL and 16 kHz mono signed VOICE_PCM"]
fn speech_fixture() {
    let mut state = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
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
    let mut state = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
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
    let window = VoiceWindow::current().unwrap();
    for (cmd, maximized) in [("maximize this window", true), ("restore window", false)] {
        assert_eq!(unsafe { GetForegroundWindow() } as usize, hwnd);
        Plan::parse(cmd, false)
            .dispatch(&desktop, window, true)
            .unwrap();
        let start = Instant::now();
        while (unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed(hwnd as _) } != 0)
            != maximized
        {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "Window did not change state"
            );
            sleep(Duration::from_millis(10));
        }
    }
}
#[test]
#[ignore = "Requires PARAKEET_MODEL and two local 16 kHz PCM fixtures"]
fn standalone_wake_fixture() {
    let mut model = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
    let audio = |file: &str| {
        std::fs::read(file)
            .unwrap()
            .chunks_exact(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0)
            .collect::<Vec<_>>()
    };
    // Use the same onset and first speculative pause as the live listener.
    let clip = |file: &str| {
        let mut speech = Speech::default();
        speech.samples.extend(audio(file));
        speech.samples.extend([0.; 6400]);
        speech.scan();
        assert!(speech.last > 0);
        speech.samples[speech.onset..speech.last + 1120].to_vec()
    };
    let wake = clip(&std::env::var("WAKE_PCM").unwrap());
    let command = clip(&std::env::var("VOICE_PCM").unwrap());
    assert_eq!(decode(&mut model, &wake, true).unwrap(), Plan::Wake);
    let previous = VoiceWindow::current().unwrap();
    let notice = crate::pill::start().unwrap();
    crate::pill::show("Listening", "Say a command", 8);
    sleep(Duration::from_millis(750));
    assert_eq!(VoiceWindow::current().unwrap(), previous);
    assert_eq!(
        decode(&mut model, &command, false).unwrap(),
        Plan::Scroll(-480)
    );
    drop(notice);
    assert_eq!(decode(&mut model, &command, true).unwrap(), Plan::Ignore);
}

async fn ask(
    vision: &mut crate::vision::Vision,
    cfg: &mut AppConfig,
    desktop: &mut CuaDesktop,
    text: &str,
) -> Result<()> {
    crate::pill::show("Reading screen", "", 90);
    let answer = vision.answer(cfg, desktop, text).await?;
    println!("OpenDive: {answer}");
    crate::pill::show("OpenDive", &answer, 12);
    Ok(())
}

#[test]
fn only_authorized_commands_route_to_windows() {
    assert_eq!(Plan::parse("Open Google Chrome.", true), Plan::Ignore);
    assert_eq!(Plan::parse("Volume up", true), Plan::Ignore);
    assert!(matches!(
        Plan::parse("OpenDive, open settings", true),
        Plan::SystemKeys([_, _])
    ));
    assert!(matches!(
        Plan::parse("OpenDive, volume down", true),
        Plan::SystemKeys([_])
    ));
    assert_eq!(
        Plan::parse("OpenDive, type Hello World, please.", true),
        Plan::Dictate("Hello World".into())
    );
    assert_eq!(Plan::parse("OpenDive, cancel", true), Plan::Ignore);
    assert_eq!(
        Plan::parse("OpenDive, run a mystery task", true),
        Plan::Unsupported
    );
    assert!(matches!(
        Plan::parse("OpenDive, what is this?", true),
        Plan::Question(_)
    ));
    assert_eq!(
        Plan::with_word("Nova, open Google Chrome!", true, "nova"),
        Plan::App("google chrome".into(), false)
    );
    assert_eq!(
        Plan::parse("Open Google Chrome.", false),
        Plan::App("google chrome".into(), false)
    );
    assert_eq!(
        Plan::parse("Switch to Spotify.", false),
        Plan::App("spotify".into(), true)
    );
    assert_eq!(Plan::parse("Open C:/bad.exe", false), Plan::Ignore);
    assert_eq!(
        Plan::parse("OpenDive, maximize this window", true),
        Plan::Arrange("maximize".into())
    );
    assert_eq!(
        Plan::parse("OpenDive, type Hello World.", true),
        Plan::Dictate("Hello World".into())
    );
    assert_eq!(
        Plan::parse("OpenDive, new tab", true),
        Plan::Shortcut("ctrl+t")
    );
}

#[test]
#[ignore = "Opens Google Chrome. Use scripts/test-voice-chrome.ps1"]
fn chrome_after_wake() {
    let mut state = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
    let desktop = CuaDesktop::new().unwrap();
    let _ui = crate::pill::start().unwrap();
    let audio: Samples = Arc::default();
    let failed = Arc::new(AtomicBool::new(false));
    let ended = failed.clone();
    let packet = audio.clone();
    let bytes = std::fs::read(std::env::var("VOICE_PCM").unwrap()).unwrap();
    let start = Instant::now();
    std::thread::spawn(move || {
        for chunk in bytes.chunks(640) {
            packet.lock().unwrap().extend(
                chunk
                    .chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.),
            );
            sleep(Duration::from_millis(20))
        }
        packet.lock().unwrap().extend([0.; 16000]);
        sleep(Duration::from_secs(3));
        ended.store(true, Ordering::Release);
    });
    let (window, plan) = detect(&mut state, true, audio, failed, || Ok(()), None)
        .unwrap()
        .unwrap();
    assert!(
        start.elapsed() > Duration::from_secs(10),
        "Command accepted before wake"
    );
    assert_eq!(plan, Plan::App("google chrome".into(), false));
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let hwnd = FindWindowW(
            windows_sys::core::w!("STATIC"),
            windows_sys::core::w!("OpenDive Voice"),
        );
        assert!(!hwnd.is_null() && IsWindowVisible(hwnd) != 0);
        let mut rect = std::mem::zeroed();
        assert_ne!(GetWindowRect(hwnd, &mut rect), 0);
        assert_eq!((rect.right - rect.left, rect.bottom - rect.top), (112, 84));
        crate::pill::idle();
        sleep(Duration::from_millis(100));
        assert_eq!(IsWindowVisible(hwnd), 0);
    }
    plan.dispatch(&desktop, window, true).unwrap();
    println!("Chrome in foreground after separate wake and nine-second pause.");
}

#[tokio::test]
#[ignore = "Requires scripts/test-voice-task.ps1 and its foreground test window"]
async fn autonomous_voice_fixture() {
    let mut state = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
    let mut desktop = CuaDesktop::new().unwrap();
    let _ui = crate::pill::start().unwrap();
    let mut cfg = super::load_config(None).unwrap();
    if let Ok(model) = std::env::var("OPENDIVE_VISION_MODEL") {
        cfg.inference.model = model;
    }
    let mut vision = crate::vision::Vision::new(&cfg).unwrap();
    let mut turn = live::Turn {
        engine: omni::Engine::open(&cfg).unwrap(),
        allow_actions: true,
        ..Default::default()
    };
    let samples: Samples = Arc::default();
    let tap = turn.tap.clone();
    let dest = samples.clone();
    let mut pcm = std::fs::read(std::env::var("VOICE_PCM").unwrap()).unwrap();
    pcm.extend(vec![0; 16000 * 2 * 55]);
    std::thread::spawn(move || {
        for chunk in pcm.chunks(320) {
            let mut q = dest.lock().unwrap();
            let first = q.len();
            q.extend(
                chunk
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.),
            );
            tap.append(&q[first..]);
            drop(q);
            sleep(Duration::from_millis(10));
        }
    });
    let (window, plan) = detect(
        &mut state,
        true,
        samples,
        Arc::new(AtomicBool::new(false)),
        || Ok(()),
        Some((&mut turn, &cfg, &desktop)),
    )
    .unwrap()
    .unwrap();
    if turn.engine.is_some() {
        assert!(turn.video.as_ref().unwrap().is_native());
    }
    let hwnd = std::env::var("VOICE_HWND")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert_eq!(
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as usize,
        hwnd
    );
    assert!(matches!(plan, Plan::Task(_)), "{plan:?}");
    let answer = task::run(
        &mut vision,
        &mut cfg,
        &mut desktop,
        window,
        plan,
        turn.video.take(),
    )
    .await
    .unwrap()
    .unwrap();
    println!("Observed result: {answer}");
    assert!(
        answer
            .to_uppercase()
            .contains(&std::env::var("VOICE_EXPECTED").unwrap())
    );
}

#[tokio::test]
#[ignore = "Run scripts/test-voice-task.ps1 -Live with its own Windows fixture"]
async fn live_overlap_fixture() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsZoomed};
    let mut state = load_model(&std::env::var("PARAKEET_MODEL").unwrap()).unwrap();
    let mut desktop = CuaDesktop::new().unwrap();
    let mut cfg = super::load_config(None).unwrap();
    if let Ok(model) = std::env::var("OPENDIVE_VISION_MODEL") {
        cfg.inference.model = model;
    }
    let engine = omni::Engine::open(&cfg).unwrap();
    let tap = omni::Tap::default();
    let hwnd = std::env::var("VOICE_HWND")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert_eq!(unsafe { GetForegroundWindow() as usize }, hwnd);
    let mut vision = crate::vision::Vision::new(&cfg).unwrap();
    let audio: Samples = Arc::default();
    let failed = Arc::new(AtomicBool::new(false));
    let feed = |file: &str| {
        let samples = audio.clone();
        let tap = tap.clone();
        let pcm = std::fs::read(std::env::var(file).unwrap()).unwrap();
        std::thread::spawn(move || {
            let mut early = false;
            let last = pcm
                .chunks_exact(2)
                .rposition(|p| i16::from_le_bytes([p[0], p[1]]).unsigned_abs() > 500)
                .unwrap();
            for (i, chunk) in pcm.chunks(320).enumerate() {
                let zoom = unsafe { IsZoomed(hwnd as _) != 0 };
                if zoom && i * 160 + 1600 < last {
                    early = true;
                }
                let mut q = samples.lock().unwrap();
                let first = q.len();
                q.extend(
                    chunk
                        .chunks_exact(2)
                        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.),
                );
                tap.append(&q[first..]);
                drop(q);
                sleep(Duration::from_millis(10));
            }
            samples.lock().unwrap().extend([0.; 16000]);
            early
        })
    };
    let mut turn = live::Turn {
        engine: engine.clone(),
        tap: tap.clone(),
        allow_actions: true,
        ..Default::default()
    };
    let source = feed("VOICE_PCM");
    let (window, plan) = detect(
        &mut state,
        true,
        audio.clone(),
        failed.clone(),
        || Ok(()),
        Some((&mut turn, &cfg, &desktop)),
    )
    .unwrap()
    .unwrap();
    println!("Remaining steps {plan:?}");
    assert!(
        source.join().unwrap(),
        "No real maximization before speech ended"
    );
    let (_, before) = turn.first_commit.unwrap();
    if engine.is_some() {
        assert!(turn.video.as_ref().unwrap().is_native());
    }
    let after = turn.video.as_ref().unwrap().frames.load(Ordering::Relaxed);
    println!("Video frames before first live action {before}, at endpoint {after}");
    assert!(before > 0 && after > before);
    task::run(
        &mut vision,
        &mut cfg,
        &mut desktop,
        window,
        plan,
        turn.video.take(),
    )
    .await
    .unwrap();
    assert_eq!(unsafe { IsZoomed(hwnd as _) }, 0);
    audio.lock().unwrap().clear();
    let mut next = live::Turn {
        engine,
        tap: tap.clone(),
        ..Default::default()
    };
    next.begin(&cfg, &[], &audio).unwrap();
    let cancel = feed("STOP_PCM");
    let goal = Plan::Task("click settings".into());
    let result = tokio::select! {
        biased;
        stopped=live::interrupt(&mut state,&audio,&failed)=>stopped,
        _=task::run(&mut vision,&mut cfg,&mut desktop,window,goal,next.video.take())=>panic!("Task did not yield to voice")
    };
    assert_eq!(result.unwrap_err().to_string(), "Cancelled by voice");
    cancel.join().unwrap();
    println!("Spoken stop interrupted the planner");
}
