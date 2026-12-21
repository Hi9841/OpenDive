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

fn held(k: u16) -> bool {
    unsafe { GetAsyncKeyState(k as i32) < 0 }
}

#[derive(Debug, PartialEq, Clone)]
enum Plan {
    Wake,
    Scroll(i32),
    History(bool),
    Click(String),
    Undo,
    Question(String),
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

fn decode(state: &mut ParakeetTDT, samples: &[f32], free: bool) -> Result<Plan> {
    if samples.len() < 2400 {
        return Ok(Plan::Ignore);
    }
    let result = state.transcribe_samples(samples.to_vec(), 16000, 1, None)?;
    let text = Zeroizing::new(result.text);
    #[cfg(test)]
    println!("Fixture transcript: {}", text.as_str());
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

static WAKE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
fn wake() -> &'static str {
    WAKE.get().map(String::as_str).unwrap_or("opendive")
}

fn listen_once<T: cpal::SizedSample + cpal::Sample>(
    mic: &cpal::Device,
    config: &cpal::StreamConfig,
    state: &mut ParakeetTDT,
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
    detect(state, free, audio, failed, || Ok(stream.pause()?))
}

type Samples = Arc<Mutex<Zeroizing<Vec<f32>>>>;
fn detect(
    state: &mut ParakeetTDT,
    free: bool,
    audio: Samples,
    failed: Arc<AtomicBool>,
    pause: impl Fn() -> Result<()>,
) -> Result<Option<(VoiceWindow, Plan)>> {
    let mut speech = Speech::default();
    let mut target = None;
    let mut draft = None;
    let mut released = false;
    let mut awake: Option<Instant> = None;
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
        if let Some(since) = awake {
            if speech.last == 0 && since.elapsed() >= Duration::from_secs(8) {
                crate::pill::idle();
                println!("Listening timed out. Say {} again.", wake());
                return Ok(target.map(|w| (w, Plan::Ignore)));
            }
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
            target = Some(VoiceWindow::current()?);
            println!("Speech detected.")
        }
        if speech.samples.len() >= 240000 {
            eprintln!("Command exceeded 15 seconds. Discarded.");
            while !free && held(VK_RCONTROL) {
                sleep(Duration::from_millis(10))
            }
            return Ok(target.map(|w| (w, Plan::Ignore)));
        }
        let finished = if free {
            speech.last > 0 && speech.quiet_ms() >= 280
        } else {
            released
        };
        if speech.last != 0
            && (finished || speech.quiet_ms() >= 70)
            && !matches!(draft,Some((end,_)) if end==speech.last)
        {
            let plan = decode(
                state,
                &speech.samples[speech.onset..],
                free && awake.is_none(),
            )?;
            draft = Some((speech.last, plan));
            // New audio may contain a correction. Drain it before any dispatch.
            if !released {
                continue;
            }
        }
        if finished {
            let plan = draft.take().map(|(_, plan)| plan).unwrap_or(Plan::Ignore);
            if plan == Plan::Wake && free {
                speech = Speech::default();
                awake = Some(Instant::now());
                println!("Wake detected. Listening for 8 seconds.");
                crate::pill::show("Listening", "Say a command", 8);
                continue;
            }
            if plan == Plan::Ignore && free && awake.is_none() {
                println!("No command accepted. Say {}, then pause.", wake());
            }
            return Ok(target.map(|w| (w, plan)));
        }
        sleep(Duration::from_millis(6));
    }
}
pub async fn listen(
    mut cfg: AppConfig,
    model: String,
    execute: bool,
    free: bool,
    word: String,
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
    let _pill = crate::pill::start(if free {
        format!("Say {display_word}")
    } else {
        "Hold Right Ctrl".into()
    })?;
    let mut desktop = CuaDesktop::new()?;
    let mut vision = crate::vision::Vision::new(&cfg)?;
    if let Err(e) = vision.ready(&mut cfg).await {
        eprintln!("Screen questions unavailable: {e:#}. Local commands still work.");
        crate::pill::show("Voice only", "Check Ollama in the terminal", 6);
    } else {
        println!("Screen questions ready | {}", cfg.inference.model);
    }
    let mut state = load_model(&model)?;
    if let Some(path) = replay {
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
            dest.lock().unwrap().extend([0.; 16000]);
            sleep(Duration::from_secs(2));
            ended.store(true, Ordering::Release)
        });
        let (window, Plan::Question(text)) =
            detect(&mut state, true, audio, failed, || Ok(()))?.context("Replay cancelled")?
        else {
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

    let mut undo: Option<(VoiceWindow, Plan, Instant)> = None;

    println!(
        "{} Esc exits. Execute: {execute}",
        if free {
            format!(
                "Hands-free mic active. Say {}, wait for Listening, then speak.",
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
            crate::pill::show("Listening", "Release Right Ctrl when ready", 15);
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
        if plan == Plan::Wake {
            println!("Hold Right Ctrl and say your command.");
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
        if let Plan::Question(text) = plan {
            if let Err(e) = ask(&mut vision, &mut cfg, &mut desktop, &text).await {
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
        crate::pill::show(
            if execute { "Sent" } else { "Preview" },
            &match &plan {
                Plan::Click(name) => format!("Click {name}"),
                Plan::Scroll(n) => if *n > 0 { "Scroll up" } else { "Scroll down" }.into(),
                Plan::History(f) => if *f { "Go forward" } else { "Go back" }.into(),
                _ => "Done".into(),
            },
            3,
        );
        println!("{} {plan:?}", if execute { "Sent" } else { "Preview" });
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
    let notice = crate::pill::start("Voice test".into()).unwrap();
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
    println!("Screen question: {text}");
    crate::pill::show("Looking at your screen", text, 90);
    let answer = vision.answer(cfg, desktop, text).await?;
    println!("OpenDive: {answer}");
    crate::pill::show("OpenDive", &answer, 12);
    Ok(())
}
