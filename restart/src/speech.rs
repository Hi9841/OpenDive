use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
pub fn load(cpu: bool) -> Result<trit::Trit> {
    let path =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?).join("OpenDive");
    let (folder, name) = if std::env::var_os("OPENDIVE_REDUX").is_some() {
        ("parakeet-redux", "Parakeet Redux")
    } else {
        (
            "parakeet-unified-en-0.6b-q8_0",
            "Parakeet Unified English Q8",
        )
    };
    let path = path.join(folder);
    let model = trit::Trit::load_with(
        &path,
        &trit::LoadOptions {
            device: if cpu {
                trit::Device::Cpu
            } else {
                trit::Device::Auto
            },
            ..Default::default()
        },
    )
    .map_err(anyhow::Error::msg)?;
    eprintln!(
        "{name} on {}",
        if trit::gpu_weight_bytes() > 0 {
            trit::gpu_path()
        } else {
            "CPU".into()
        }
    );
    Ok(model)
}
pub fn listen(model: &trit::Trit, wake: &str) -> Result<String> {
    record(model, wake, false)
}
pub fn confirm(model: &trit::Trit) -> Result<bool> {
    let answer = record(model, "", true)?;
    Ok(matches!(
        answer.to_ascii_lowercase().as_str(),
        "yes" | "yes please" | "confirm" | "correct"
    ))
}
fn microphone() -> Result<(cpal::Stream, mpsc::Receiver<Vec<f32>>, usize)> {
    let mic = cpal::default_host()
        .default_input_device()
        .context("No microphone")?;
    let default = mic.default_input_config()?;
    let cfg = default.config();
    let (tx, rx) = mpsc::sync_channel(256);
    let channels = cfg.channels as usize;
    let error = |e| eprintln!("Microphone: {e}");
    macro_rules! input {
        ($t:ty) => {
            mic.build_input_stream(
                &cfg,
                move |data: &[$t], _| {
                    let _ = tx.try_send(
                        data.chunks_exact(channels)
                            .map(|c| cpal::Sample::to_sample::<f32>(c[0]))
                            .collect::<Vec<_>>(),
                    );
                },
                error,
                None,
            )?
        };
    }
    let stream = match default.sample_format() {
        cpal::SampleFormat::F32 => input!(f32),
        cpal::SampleFormat::I16 => input!(i16),
        cpal::SampleFormat::U16 => input!(u16),
        _ => bail!("Unsupported microphone format"),
    };
    stream.play()?;
    Ok((stream, rx, cfg.sample_rate.0 as usize))
}
fn record(model: &trit::Trit, wake: &str, confirm: bool) -> Result<String> {
    let (_stream, rx, rate) = microphone()?;
    let mut audio = Vec::new();
    let mut quiet = 0;
    let mut active = false;
    let mut awake = confirm;
    let start = Instant::now();
    if confirm {
        println!("Say yes or no.")
    } else {
        eprintln!("Say {wake} and your request. Esc cancels.");
    }
    loop {
        crate::check_stop()?;
        if confirm && !active && start.elapsed() > Duration::from_secs(15) {
            return Ok(String::new());
        }
        let data = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => bail!("Microphone disconnected"),
        };
        if data.iter().map(|x| x * x).sum::<f32>() > 0.0001 * data.len() as f32 {
            active = true;
            quiet = 0
        } else {
            quiet += data.len()
        }
        audio.extend(data);
        if !active && audio.len() > rate / 4 {
            audio.drain(..audio.len() - rate / 4);
        }
        ensure!(audio.len() < rate * 90, "Speech exceeded 90 seconds");
        if active && quiet > rate * 9 / 10 {
            let pcm = trit::resample(&audio, rate as u32).map_err(anyhow::Error::msg)?;
            let words = model.transcribe(&pcm);
            active = false;
            audio.clear();
            quiet = 0;
            if let Some(goal) = authorized(&words, wake, awake) {
                if confirm {
                    return Ok(goal.into());
                }
                if goal.is_empty() {
                    awake = true;
                    eprintln!("Listening");
                    continue;
                }
                ensure!(
                    !matches!(goal.to_lowercase().as_str(), "cancel" | "stop"),
                    "Cancelled"
                );
                return Ok(goal.into());
            }
        }
    }
}
pub(super) fn authorized<'a>(words: &'a str, wake: &str, awake: bool) -> Option<&'a str> {
    let text = words.trim_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation());
    if awake {
        return Some(text);
    }
    let lower = text.to_ascii_lowercase();
    let wake = if wake.eq_ignore_ascii_case("opendive") && lower.starts_with("open dive") {
        "open dive"
    } else {
        wake
    };
    let rest = lower.strip_prefix(&wake.to_ascii_lowercase())?;
    if rest.starts_with(char::is_alphanumeric) {
        return None;
    }
    Some(
        text[wake.len()..]
            .trim_start_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation()),
    )
}
pub fn transcribe(model: &trit::Trit, path: &std::path::Path) -> Result<()> {
    let pcm = trit::read_wav(path).map_err(anyhow::Error::msg)?;
    let start = Instant::now();
    let result = model.transcribe(&pcm);
    ensure!(!result.trim().is_empty(), "Empty transcript");
    println!("{result}");
    eprintln!(
        "{} ms for {:.2}s of audio",
        start.elapsed().as_millis(),
        pcm.len() as f64 / 16000.
    );
    Ok(())
}
#[test]
fn wake_required() {
    assert_eq!(
        authorized("Open dive. Open Google Chrome", "OpenDive", false),
        Some("Open Google Chrome")
    );
    assert_eq!(
        authorized("OpenDive, open Chrome.", "opendive", false),
        Some("open Chrome")
    );
    assert_eq!(authorized("OpenDiver", "opendive", false), None);
    assert_eq!(authorized("open Chrome", "opendive", false), None);
}

// The ACP receive loop and each dispatch poll the same bounded microphone queue.
// Only interruption words can affect the current task. Nothing here grants consent.
struct InterruptAudio {
    _stream: cpal::Stream,
    rx: mpsc::Receiver<Vec<f32>>,
    rate: usize,
    model: std::rc::Rc<trit::Trit>,
    samples: Vec<f32>,
    quiet: usize,
    decoded: usize,
}
thread_local! {
    static AUDIO:std::cell::RefCell<Option<InterruptAudio>>=const{std::cell::RefCell::new(None)};
}
pub struct Interrupt;
impl Interrupt {
    pub fn start(model: &std::rc::Rc<trit::Trit>) -> Result<Self> {
        let (_stream, rx, rate) = microphone()?;
        AUDIO.with(|slot| {
            *slot.borrow_mut() = Some(InterruptAudio {
                _stream,
                rx,
                rate,
                model: model.clone(),
                samples: vec![],
                quiet: 0,
                decoded: 0,
            })
        });
        Ok(Self)
    }
}
impl Drop for Interrupt {
    fn drop(&mut self) {
        AUDIO.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}
fn stop_phrase(words: &str) -> bool {
    let s = words
        .trim_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
        .to_lowercase();
    matches!(
        s.as_str(),
        "stop"
            | "stop now"
            | "cancel"
            | "pause"
            | "stop please"
            | "please stop"
            | "open dive stop"
            | "opendive stop"
    )
}
pub fn check_interrupt() -> Result<()> {
    AUDIO.with(|slot| {
        let mut audio = slot.borrow_mut();
        let Some(a) = audio.as_mut() else {
            return Ok(());
        };
        loop {
            let data = match a.rx.try_recv() {
                Ok(data) => data,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => bail!("Voice interruption unavailable"),
            };
            if data.iter().map(|x| x * x).sum::<f32>() > 0.0001 * data.len() as f32 {
                a.quiet = 0
            } else if a.samples.is_empty() {
                continue;
            } else {
                a.quiet += data.len()
            }
            a.samples.extend(data);
            let end = a.quiet >= a.rate / 5 || a.samples.len() >= a.rate * 3;
            if end || a.samples.len() >= a.decoded + a.rate / 2 {
                let pcm = trit::resample(&a.samples, a.rate as u32).map_err(anyhow::Error::msg)?;
                let words = a.model.transcribe(&pcm);
                ensure!(!stop_phrase(&words), "Voice stopped this task");
                a.decoded = a.samples.len();
                if end {
                    a.samples.clear();
                    a.decoded = 0;
                    a.quiet = 0;
                }
            }
        }
    })
}
#[test]
fn interruption_only() {
    assert!(stop_phrase("Stop!"));
    assert!(stop_phrase("Please stop."));
    assert!(!stop_phrase("Open the stop sign image"));
    assert!(!stop_phrase("Yes"));
}
