use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use openskydive_core::{
    Action, AppConfig, ExecutionMode,
    capture::{NativeScreenCapturer, ScreenCapturer},
    input::HumanInterruptWatchdog,
};
use std::{
    sync::{Arc, Mutex},
    thread::sleep,
    time::Duration,
};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_RCONTROL};
use zeroize::Zeroizing;

fn held(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key as i32) < 0 }
}
fn record<T: cpal::SizedSample + cpal::Sample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
) -> Result<Zeroizing<Vec<f32>>>
where
    f32: cpal::FromSample<T>,
{
    let audio = Arc::new(Mutex::new(Zeroizing::new(Vec::new())));
    let dest = audio.clone();
    let channels = config.channels as usize;
    let limit = config.sample_rate.0 as usize * 15;
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut v = dest.lock().unwrap();
            for frame in data.chunks_exact(channels) {
                if v.len() == limit {
                    break;
                }
                v.push(frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32);
            }
        },
        |e| eprintln!("Microphone error: {e}"),
        None,
    )?;
    stream.play()?;
    println!("Listening...");
    while held(VK_RCONTROL) {
        if held(VK_ESCAPE) || audio.lock().unwrap().len() >= limit {
            drop(stream);
            while held(VK_RCONTROL) {
                sleep(Duration::from_millis(10))
            }
            return Ok(Zeroizing::new(vec![]));
        }
        sleep(Duration::from_millis(8));
    }
    drop(stream);
    let v = audio.lock().unwrap();
    let rate = config.sample_rate.0 as usize;
    let mut mono = Zeroizing::new(Vec::with_capacity(v.len() * 16000 / rate));
    for i in 0..v.len() * 16000 / rate {
        let start = i * rate / 16000;
        let end = ((i + 1) * rate / 16000).max(start + 1);
        mono.push(v[start..end].iter().sum::<f32>() / (end - start) as f32);
    }
    Ok(mono)
}
fn transcribe(ctx: &WhisperContext, audio: &[f32]) -> Result<String> {
    if audio.len() < 3200 || audio.iter().all(|s| s.abs() < 0.01) {
        return Ok(String::new());
    }
    let mut state = ctx.create_state()?;
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    p.set_language(Some("en"));
    p.set_no_context(true);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_timestamps(false);
    state.full(p, audio)?;
    Ok(state
        .as_iter()
        .map(|s| s.to_string())
        .collect::<String>()
        .trim()
        .to_owned())
}
fn shortcut(text: &str) -> Option<Action> {
    let cmd = text
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .to_ascii_lowercase();
    match cmd.as_str() {
        "scroll down" | "scroll up" => Some(Action::Scroll {
            dx: 0,
            dy: if cmd.ends_with("down") { -480 } else { 480 },
        }),
        "go back" | "go forward" => Some(Action::Key {
            chord: if cmd.ends_with("back") {
                "alt+left"
            } else {
                "alt+right"
            }
            .into(),
        }),
        _ => None,
    }
}
pub async fn listen(mut cfg: AppConfig, model: String, execute: bool) -> Result<()> {
    let ctx = WhisperContext::new_with_params(&model, WhisperContextParameters::default())?;
    let mic = cpal::default_host()
        .default_input_device()
        .context("No default microphone")?;
    let format = mic.default_input_config()?;
    let config = format.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 >= 16000,
        "Select a microphone with a sample rate of at least 16 kHz"
    );
    let mut desktop = NativeScreenCapturer::new()?;
    let driver = desktop.input_driver().unwrap();
    cfg.general.mode = ExecutionMode::Guide;
    cfg.general.max_steps = 1;
    println!("Hold Right Ctrl to talk. Esc cancels or exits. Navigation enabled: {execute}");
    loop {
        while !held(VK_RCONTROL) {
            if held(VK_ESCAPE) {
                return Ok(());
            }
            sleep(Duration::from_millis(10))
        }
        let audio = match format.sample_format() {
            cpal::SampleFormat::F32 => record::<f32>(&mic, &config)?,
            cpal::SampleFormat::I16 => record::<i16>(&mic, &config)?,
            cpal::SampleFormat::U16 => record::<u16>(&mic, &config)?,
            _ => anyhow::bail!("Unsupported microphone sample format"),
        };
        let text = transcribe(&ctx, &audio)?;
        drop(audio);
        if text.is_empty() {
            continue;
        }
        println!("You: {text}");
        if let Some(action) = shortcut(&text) {
            if execute {
                let watchdog = HumanInterruptWatchdog::start(
                    cfg.safety.human_mouse_interrupt_px,
                    cfg.safety.double_esc_window_ms,
                );
                drop(desktop.capture_rgba(true, None)?);
                driver.execute(&action, &watchdog)?;
                println!("Sent {action:?}");
            } else {
                println!("Preview: {action:?}")
            }
        } else {
            let task =
                format!("Answer in text with say then done. Do not take any action. User: {text}");
            if let Err(e) = super::run_command(cfg.clone(), task, true, false, false).await {
                eprintln!("Screen question failed: {e}")
            }
        }
    }
}
#[test]
fn only_exact_navigation_can_act() {
    assert_eq!(
        shortcut("Scroll down."),
        Some(Action::Scroll { dx: 0, dy: -480 })
    );
    for s in [
        "scroll down, no wait",
        "press enter",
        "delete",
        "buy",
        "go back and send",
    ] {
        assert!(shortcut(s).is_none())
    }
}
#[test]
#[ignore = "requires a local Whisper model and 16 kHz mono signed PCM fixture"]
fn speech_fixture() {
    let ctx = WhisperContext::new_with_params(
        &std::env::var("WHISPER_MODEL").unwrap(),
        WhisperContextParameters::default(),
    )
    .unwrap();
    let bytes = std::fs::read(std::env::var("VOICE_PCM").unwrap()).unwrap();
    let samples: Vec<_> = bytes
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
        .collect();
    let text = transcribe(&ctx, &samples).unwrap();
    assert_eq!(
        shortcut(&text),
        Some(Action::Scroll { dx: 0, dy: -480 }),
        "{text}"
    );
}
