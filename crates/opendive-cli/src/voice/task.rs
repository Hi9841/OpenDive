//! Bounded voice tasks. Model text is never sent directly to the input driver.
use super::{Plan, held};
use crate::{pill, vision::Vision};
use anyhow::{Result, bail, ensure};
use opendive_core::{
    Action, AppConfig,
    cua::{CuaDesktop, VoiceWindow},
    input::{SafetyDecision, SafetyGate},
};
use std::time::Duration;
use tokio::time::{sleep, timeout};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Input::KeyboardAndMouse::{VK_ESCAPE, VK_F8},
        WindowsAndMessaging::GetCursorPos,
    },
};

fn guard(window: VoiceWindow) -> Result<()> {
    ensure!(!held(VK_ESCAPE), "Cancelled");
    ensure!(
        VoiceWindow::current()? == window,
        "The active window changed"
    );
    Ok(())
}

fn pointer() -> Result<POINT> {
    let mut p = POINT { x: 0, y: 0 };
    ensure!(
        unsafe { GetCursorPos(&mut p) } != 0,
        "Cannot track the pointer"
    );
    Ok(p)
}

async fn observe(
    vision: &mut Vision,
    cfg: &mut AppConfig,
    desktop: &mut CuaDesktop,
    window: VoiceWindow,
    question: &str,
    video: Option<&mut super::live::Video>,
) -> Result<String> {
    guard(window)?;
    let origin = pointer()?;
    let limit = cfg.safety.human_mouse_interrupt_px.max(1);
    pill::show("Reading screen", "", 90);
    let answer = async {
        if let Some(video) = video {
            if video.is_native() {
                let buttons = desktop.has_buttons(window)?;
                if !buttons {
                    return video.infer(format!("Use the LAST frame only. {question} No clickable buttons remain. If the goal is met reply finished followed by the visible text copied exactly from the current screen. Otherwise reply blocked and the reason.")).await;
                }
                let guidance = "The active window has clickable buttons. A button label is NOT a result. If a button is the next step, respond click followed by its exact visible label. Do not finish until the goal is satisfied.";
                return video.infer(format!("{question} Output ONE command only. Allowed forms: click LABEL, open APP, switch to APP, type TEXT, scroll down, scroll up, go back, new tab, finished RESULT, blocked REASON. Use the most recent image only. {guidance}")).await;
            }
            for _ in 0..3 {
                let frame = video.fresh(std::time::Instant::now()).await?;
                let scene = video.scene();
                let reply = vision.suggest(cfg, desktop, question, &frame).await?;
                if scene == video.scene() {
                    return Ok(reply);
                }
            }
            bail!("Screen kept changing during planning")
        } else {
            vision.answer(cfg, desktop, question).await
        }
    };
    tokio::pin!(answer);
    loop {
        tokio::select! {
            result = &mut answer => {guard(window)?;return result},
            _ = sleep(Duration::from_millis(25)) => {
                guard(window)?;
                let p=pointer()?;
                ensure!((p.x-origin.x).abs().max((p.y-origin.y).abs()) < limit,"You moved the mouse");
            }
        }
    }
}

async fn observe_answer(
    video: &super::live::Video,
    window: VoiceWindow,
    prompt: String,
) -> Result<String> {
    let inference = video.infer(prompt);
    tokio::pin!(inference);
    loop {
        tokio::select! {
            reply=&mut inference=>{guard(window)?;return reply},
            _=sleep(Duration::from_millis(25))=>guard(window)?
        }
    }
}

async fn approve(window: VoiceWindow, action: &str) -> Result<()> {
    ensure!(
        action.chars().count() <= 105 && !action.contains(char::is_control),
        "Cannot safely display this action"
    );
    pill::show("F8 to allow once   /   Esc to stop", action, 30);
    timeout(Duration::from_secs(30), async {
        let mut released = false;
        loop {
            guard(window)?;
            if !held(VK_F8) {
                released = true
            } else if released {
                return Ok(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("Approval expired"))?
}

// Only low-impact navigation is automatic when a model chose the step.
fn review(plan: &Plan, goal: Option<&str>, cfg: &AppConfig) -> Result<Option<String>> {
    Ok(match plan {
        Plan::Dictate(text) => {
            ensure!(!text.contains(char::is_control), "Invalid text");
            let decision = SafetyGate::new(cfg.safety.clone())
                .evaluate_batch(&[Action::Type { text: text.clone() }]);
            ensure!(
                !matches!(decision, SafetyDecision::Deny { .. }),
                "Typing blocked"
            );
            if goal.is_some() || !matches!(decision, SafetyDecision::Allow) {
                Some(format!("Type {text}"))
            } else {
                None
            }
        }
        Plan::App(name, _) if goal.is_some_and(|g| !g.contains(name)) => {
            Some(format!("Open {name}"))
        }
        Plan::Click(label)
            if goal.is_some()
                && !matches!(
                    label.as_str(),
                    "next"
                        | "back"
                        | "previous"
                        | "settings"
                        | "view"
                        | "help"
                        | "details"
                        | "expand"
                        | "more"
                        | "show more"
                        | "home"
                        | "search"
                        | "about"
                        | "general"
                        | "appearance"
                        | "display"
                ) =>
        {
            Some(format!("Click {label}"))
        }
        Plan::Shortcut("ctrl+v" | "ctrl+c" | "ctrl+shift+t") if goal.is_some() => {
            bail!("Clipboard and history shortcuts require a direct command")
        }
        Plan::SystemKeys(_) if goal.is_some() => bail!("Use a direct command for system keys"),
        Plan::Arrange(s) if s == "minimize" => bail!("Minimize would change the target window"),
        Plan::App(..)
        | Plan::Arrange(_)
        | Plan::Click(_)
        | Plan::Shortcut(_)
        | Plan::Scroll(_)
        | Plan::History(_)
        | Plan::SystemKeys(_) => None,
        _ => bail!("No safe desktop action matched"),
    })
}

async fn apply(
    desktop: &CuaDesktop,
    cfg: &AppConfig,
    window: VoiceWindow,
    plan: &Plan,
    goal: Option<&str>,
) -> Result<VoiceWindow> {
    if let Some(action) = review(plan, goal, cfg)? {
        approve(window, &action).await?;
    }
    guard(window)?;
    pill::show("Reading screen", "", 90);
    plan.dispatch(desktop, window, true)?;
    let next = if matches!(plan, Plan::App(..)) {
        VoiceWindow::current()?
    } else {
        window
    };
    sleep(Duration::from_millis(250)).await;
    guard(next)?;
    Ok(next)
}

pub(super) async fn run(
    vision: &mut Vision,
    cfg: &mut AppConfig,
    desktop: &mut CuaDesktop,
    mut window: VoiceWindow,
    plan: Plan,
    mut active_video: Option<super::live::Video>,
) -> Result<Option<String>> {
    let steps = match plan {
        Plan::Sequence(v) => v,
        single => vec![single],
    };
    let mut budget = cfg.general.max_steps.min(40);
    ensure!(steps.len() <= budget, "Task exceeds configured step limit");
    for step in steps {
        match step {
            Plan::Question(question) => {
                if let Some(v) = active_video.as_ref().filter(|v| v.is_native()) {
                    return v.infer(question).await.map(Some);
                }
                return observe(vision, cfg, desktop, window, &question, None)
                    .await
                    .map(Some);
            }
            Plan::Task(goal) => {
                let mut video = match active_video.take() {
                    Some(v) => v,
                    None => super::live::Video::start(cfg)?,
                };
                let mut history = Vec::new();
                let mut last = None;
                let mut repeated_scrolls = 0;
                while budget > 0 {
                    budget -= 1;
                    let prompt = format!(
                        "Goal: {goal}. Action history: {history:?}. Inspect this fresh screenshot. Select the next operation. Only finish when the requested result is visible. If blocked explain why. Never repeat failed actions."
                    );
                    let reply =
                        observe(vision, cfg, desktop, window, &prompt, Some(&mut video)).await?;
                    let reply = reply.trim().trim_matches('"').trim_end_matches('.');
                    #[cfg(test)]
                    eprintln!("Proposal: {reply}");
                    let lower = reply.to_ascii_lowercase();
                    if lower.starts_with("finished ") {
                        ensure!(last.is_some(), "No task action verified");
                        if video.is_native() {
                            // Verify the outcome independently from the action grammar.
                            let query = format!(
                                "Read the latest screen. User goal: {goal}. Give the actual visible answer in plain text. Copy any displayed result exactly, including its value. No command or placeholder."
                            );
                            let answer = observe_answer(&video, window, query).await?;
                            ensure!(
                                !matches!(
                                    answer.trim().to_ascii_lowercase().as_str(),
                                    "" | "result" | "finished result" | "finished"
                                ),
                                "Could not verify a visible result"
                            );
                            return Ok(Some(answer));
                        }
                        return Ok(Some(reply[9..].trim().to_owned()));
                    }
                    if lower.starts_with("blocked ") {
                        bail!("{}", &reply[8..]);
                    }
                    let action = Plan::parse(reply, false);
                    if last.as_ref() == Some(&action) {
                        ensure!(
                            matches!(action, Plan::Scroll(_)) && repeated_scrolls < 3,
                            "Repeated action stopped"
                        );
                        repeated_scrolls += 1;
                    } else {
                        repeated_scrolls = 0;
                    }
                    match apply(desktop, cfg, window, &action, Some(&goal)).await {
                        Ok(next) => {
                            window = next;
                            history.push(format!("{reply} executed"));
                            last = Some(action);
                        }
                        Err(e)
                            if matches!(action, Plan::Click(_))
                                && e.to_string() == "No exact enabled control"
                                && history.len() < 6 =>
                        {
                            history.push(format!("{reply} failed: no such enabled control"));
                        }
                        Err(e) => return Err(e),
                    }
                }
                bail!("Task step limit reached")
            }
            other => {
                budget -= 1;
                window = apply(desktop, cfg, window, &other, None).await?;
            }
        }
    }
    Ok(None)
}

#[test]
fn task_boundaries() {
    let cfg = AppConfig::default();
    assert_eq!(Plan::parse("Take over, click Next", true), Plan::Ignore);
    assert!(matches!(
        Plan::parse("OpenDive, take over, click Next", true),
        Plan::Task(_)
    ));
    assert_eq!(
        Plan::parse("OpenDive, open Chrome and then type Hello", true),
        Plan::Sequence(vec![
            Plan::App("chrome".into(), false),
            Plan::Dictate("Hello".into())
        ])
    );
    assert_eq!(
        Plan::parse("OpenDive, open Chrome then click Send", true),
        Plan::Unsupported
    );
    assert!(review(&Plan::parse("click Send", false), Some("send"), &cfg).is_err());
    assert!(
        review(&Plan::parse("type Hello", false), Some("hello"), &cfg)
            .unwrap()
            .is_some()
    );
    assert!(
        review(&Plan::parse("click Export", false), Some("export"), &cfg)
            .unwrap()
            .is_some()
    );
    assert!(
        review(&Plan::parse("click Next", false), Some("next"), &cfg)
            .unwrap()
            .is_none()
    );
}
