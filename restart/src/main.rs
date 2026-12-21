mod acp;
mod control;
mod desktop;
mod driver;
mod planner;
mod speech;
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Parser, Subcommand};
#[cfg(test)]
use desktop::Frame;
use windows_sys::Win32::UI::{HiDpi::*, Input::KeyboardAndMouse::VK_ESCAPE};
#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Mode,
    #[arg(long, global = true, default_value = "gpt-6-luna")]
    model: String,
    #[arg(long, global = true, default_value = "auto")]
    reasoning: String,
    #[arg(long, global = true)]
    cpu: bool,
}
#[derive(Subcommand)]
enum Mode {
    Probe,
    Check,
    Login {
        #[arg(long)]
        device_code: bool,
    },
    Models,
    Transcribe {
        wav: std::path::PathBuf,
    },
    Listen {
        #[arg(long, default_value = "OpenDive")]
        wake: String,
    },
    Run {
        #[arg(long)]
        goal: Option<String>,
        #[arg(long, default_value = "OpenDive")]
        wake: String,
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        hide_pointer: bool,
        #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u8).range(1..=12))]
        steps: u8,
    },
}
fn check_stop() -> Result<()> {
    ensure!(!desktop::held(VK_ESCAPE), "Cancelled");
    control::check()?;
    speech::check_interrupt()?;
    Ok(())
}
fn main() -> Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args = Args::parse();
    match args.command {
        Mode::Login { device_code } => {
            acp::Acp::login(device_code)?;
            let (_, settings) = acp::Acp::connect(false)?;
            println!(
                "Available models: {}",
                acp::choices(&settings, "model").join(", ")
            );
        }
        Mode::Check => {
            let (mut client, settings) = acp::Acp::connect(false)?;
            client.configure(&settings, &args.model, &args.reasoning)?;
            planner::check_route(&mut client)?;
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode(
                &[255, 0, 0].repeat(128 * 128),
                128,
                128,
                image::ExtendedColorType::Rgb8,
            )?;
            let mut reply = String::new();
            client.prompt("What is the color of this square? Reply with a single lowercase English word. No tools.".into(),STANDARD.encode(jpeg),|line|{reply.push_str(line);Ok(())})?;
            ensure!(
                reply.trim().eq_ignore_ascii_case("red"),
                "Unexpected reply to image check"
            );
            println!("Verified image response");
        }
        Mode::Probe => {
            acp::Acp::connect(true)?;
        }
        Mode::Models => {
            let (_, info) = acp::Acp::connect(false)?;
            println!("{}", acp::choices(&info, "model").join("\n"));
        }
        Mode::Transcribe { wav } => speech::transcribe(&speech::load(args.cpu)?, &wav)?,
        Mode::Listen { wake } => {
            ensure!(!wake.trim().is_empty(), "Empty wake word");
            println!("{}", speech::listen(&speech::load(args.cpu)?, &wake)?);
        }
        Mode::Run {
            goal,
            wake,
            execute,
            hide_pointer,
            steps,
        } => {
            ensure!(!wake.trim().is_empty(), "Empty wake word");
            let mut driver = driver::Mcp::start()?;

            if !hide_pointer && goal.is_none() {
                driver.indicate()?;
            }
            let speech = if goal.is_none() {
                Some(std::rc::Rc::new(speech::load(args.cpu)?))
            } else {
                None
            };
            eprintln!(
                "ChatGPT receives the request, running app names and selected window images. Esc exits."
            );
            loop {
                let text = if let Some(request) = &goal {
                    request.clone()
                } else {
                    match speech::listen(speech.as_ref().unwrap(), &wake) {
                        Ok(text) => text,
                        Err(e) if e.to_string() == "Cancelled" => return Ok(()),
                        Err(e) => return Err(e),
                    }
                };
                let goal = text.trim();
                ensure!(!goal.is_empty(), "Empty goal");
                println!("Heard: {goal}");
                let result = (|| -> Result<()> {
                    let _interrupt = speech.as_ref().map(speech::Interrupt::start).transpose()?;
                    let _takeover = control::Takeover::start()?;
                    let (mut client, settings) = acp::Acp::connect(false)?;
                    client.configure(&settings, &args.model, &args.reasoning)?;
                    planner::run(
                        &mut client,
                        &mut driver,
                        goal,
                        !hide_pointer,
                        execute,
                        steps,
                    )
                })();
                if speech.is_none() {
                    return result;
                }
                if let Err(e) = result {
                    if e.to_string() == "Cancelled" {
                        return Ok(());
                    }
                    eprintln!("{e}");
                }
            }
        }
    }
    Ok(())
}
#[test]
#[ignore = "Requires a visible Windows desktop"]
fn screen_dry_run() {
    let frame = Frame::capture().unwrap();
    let mut driver = driver::Mcp::start().unwrap();
    for line in [
        "click 0 0",
        "scroll 1 1 0 -1",
        "press tab",
        "press ctrl+shift+t",
        "right 1 1",
        "double 2 2",
        "drag 1 1 12 12",
        "wait 20",
        "click 3 4 right",
        "hotkey ctrl+l",
        "point 10 10",
        "type \"hello\"",
        "done \"ok\"",
    ] {
        assert!(frame.run(line, &mut driver, false, false).unwrap())
    }
    for line in [
        "click -1 1",
        "click 99999 0",
        "type \"a\\nb\"",
        "press win",
        "press F8",
        "press ctrl+f8",
        "hotkey shift+F8",
        "shell bad",
        "scroll 1 1 0 3000",
    ] {
        assert!(frame.run(line, &mut driver, false, false).is_err())
    }
}

#[test]
#[ignore = "Switches to installed Google Chrome using Cua"]
fn chrome_and_pointer() {
    let mut driver = driver::Mcp::start().unwrap();
    let path = std::env::var_os("OPENDIVE_TEST_WAV").expect("Use test-voice.ps1");
    let pcm = trit::read_wav(std::path::Path::new(&path)).unwrap();
    let words = speech::load(false).unwrap().transcribe(&pcm);
    let command = speech::authorized(&words, "OpenDive", false).unwrap();
    println!("Recognized {command}");
    assert_eq!(command.to_ascii_lowercase(), "open google chrome");
    driver.open_app("google chrome", true).unwrap();
    driver.indicate().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(850));
    assert!(driver.cursor_visible(), "OpenDive cursor was not shown");
}
#[test]
#[ignore = "Requires test-voice.ps1 isolated foreground window"]
fn real_input() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let expected: usize = std::env::var("OPENDIVE_FIXTURE").unwrap().parse().unwrap();
    use freefall_client_core::{
        backend::Input,
        lines,
        plan::{Mapping, plan},
        privacy::TargetBinding,
        protocol::Mode,
    };
    use freefall_windows::win::{input::WinInput, probe};
    let pid: u32 = std::env::var("OPENDIVE_TEST_PID").unwrap().parse().unwrap();
    assert_eq!(probe::pid_of(probe::hwnd(expected as isize)), pid);
    let target = TargetBinding {
        pid,
        start_time: probe::start_time(pid).unwrap(),
    };
    let deliver = |line: &str| -> Result<()> {
        let parsed = lines::parse(line).map_err(anyhow::Error::msg)?;
        let events = plan(
            &parsed,
            &Mapping {
                region: [0., 0., 128., 128.],
                frame: [128, 128],
            },
        )
        .map_err(anyhow::Error::msg)?;
        WinInput::default()
            .post(&events, Mode::Background, Some(target))
            .map_err(anyhow::Error::msg)?;
        Ok(())
    };
    if std::env::var_os("OPENDIVE_TEST_ACP").is_some() {
        let (mut client, settings) = acp::Acp::connect(false).unwrap();
        client.configure(&settings, "gpt-6-luna", "auto").unwrap();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(
                &[255, 0, 0].repeat(128 * 128),
                128,
                128,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        let mut count = 0;
        client.prompt("No tools. For a red image output exactly the Freefall line press tab. For any other color output done. No other text.".into(),STANDARD.encode(jpeg),|line|{
            ensure!(line=="press tab" && count==0,"Unexpected fixture command");
            deliver(line)?;
            count+=1;
            Ok(())
        }).unwrap();
        assert_eq!(count, 1);
    } else {
        deliver("press tab").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut title = [0u16; 64];
    let size = unsafe { GetWindowTextW(expected as _, title.as_mut_ptr(), 64) };
    assert_eq!(
        String::from_utf16_lossy(&title[..size as usize]),
        "OpenDive second field"
    );
}
