use crate::config::SafetyConfig;
use crate::protocol::Action;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InterruptReason {
    HumanMouseMoved { dx: i32, dy: i32 },
    DoubleEscapePressed,
    ManualStop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SafetyDecision {
    Allow,
    RequireConfirmation { reason: String },
    Deny { reason: String },
}

pub struct SafetyGate {
    cfg: SafetyConfig,
}

impl SafetyGate {
    pub fn new(cfg: SafetyConfig) -> Self {
        Self { cfg }
    }

    pub fn evaluate_batch(&self, actions: &[Action]) -> SafetyDecision {
        if actions.len() > self.cfg.max_batch_actions {
            return SafetyDecision::Deny {
                reason: format!(
                    "batch has {} actions, exceeding max_batch_actions={}",
                    actions.len(),
                    self.cfg.max_batch_actions
                ),
            };
        }

        for action in actions {
            if let Action::Type { text } = action {
                let lower = text.to_ascii_lowercase();
                for pat in &self.cfg.require_confirmation_patterns {
                    if lower.contains(&pat.to_ascii_lowercase()) {
                        return SafetyDecision::RequireConfirmation {
                            reason: format!("typed text matched safety rule `{pat}`"),
                        };
                    }
                }
            }
        }

        SafetyDecision::Allow
    }
}

/// Sub-millisecond human-in-the-loop interrupt watchdog.
/// Immediately yields control back to the user on physical mouse movement or double-Esc.
pub struct HumanInterruptWatchdog {
    aborted: Arc<AtomicBool>,
    expected_x: Arc<AtomicI32>,
    expected_y: Arc<AtomicI32>,
    tracking_cursor: Arc<AtomicBool>,
    reason: Arc<parking_lot::Mutex<Option<InterruptReason>>>,
    stop_thread: Arc<AtomicBool>,
}

impl HumanInterruptWatchdog {
    pub fn start(mouse_threshold_px: i32, double_esc_window_ms: u64) -> Self {
        let aborted = Arc::new(AtomicBool::new(false));
        let expected_x = Arc::new(AtomicI32::new(0));
        let expected_y = Arc::new(AtomicI32::new(0));
        let tracking_cursor = Arc::new(AtomicBool::new(false));
        let reason = Arc::new(parking_lot::Mutex::new(None));
        let stop_thread = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        {
            let aborted_c = aborted.clone();
            let expected_x_c = expected_x.clone();
            let expected_y_c = expected_y.clone();
            let tracking_c = tracking_cursor.clone();
            let reason_c = reason.clone();
            let stop_c = stop_thread.clone();

            std::thread::Builder::new()
                .name("skydive-interrupt-watchdog".into())
                .spawn(move || {
                    let mut esc_was_down = false;
                    let mut last_esc_press: Option<Instant> = None;

                    while !stop_c.load(Ordering::Relaxed) {
                        if let Some((cx, cy)) = win32_cursor_pos() {
                            if tracking_c.load(Ordering::Relaxed) {
                                let ex = expected_x_c.load(Ordering::Relaxed);
                                let ey = expected_y_c.load(Ordering::Relaxed);
                                let dx = (cx - ex).abs();
                                let dy = (cy - ey).abs();
                                if dx > mouse_threshold_px || dy > mouse_threshold_px {
                                    *reason_c.lock() =
                                        Some(InterruptReason::HumanMouseMoved { dx, dy });
                                    aborted_c.store(true, Ordering::SeqCst);
                                }
                            }
                        }

                        let esc_down = win32_is_esc_down();
                        if esc_down && !esc_was_down {
                            let now = Instant::now();
                            if let Some(prev) = last_esc_press {
                                if now.duration_since(prev)
                                    <= Duration::from_millis(double_esc_window_ms)
                                {
                                    *reason_c.lock() = Some(InterruptReason::DoubleEscapePressed);
                                    aborted_c.store(true, Ordering::SeqCst);
                                }
                            }
                            last_esc_press = Some(now);
                        }
                        esc_was_down = esc_down;

                        std::thread::sleep(Duration::from_millis(4));
                    }
                })
                .ok();
        }

        #[cfg(not(windows))]
        let _ = (mouse_threshold_px, double_esc_window_ms);

        Self {
            aborted,
            expected_x,
            expected_y,
            tracking_cursor,
            reason,
            stop_thread,
        }
    }

    pub fn set_expected_cursor(&self, x: i32, y: i32) {
        self.expected_x.store(x, Ordering::Relaxed);
        self.expected_y.store(y, Ordering::Relaxed);
        self.tracking_cursor.store(true, Ordering::Relaxed);
    }

    pub(crate) fn pause_cursor_tracking(&self) { self.tracking_cursor.store(false, Ordering::SeqCst); }

    pub fn trigger_manual_stop(&self) {
        *self.reason.lock() = Some(InterruptReason::ManualStop);
        self.aborted.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    pub fn abort_flag(&self) -> Arc<AtomicBool> {
        self.aborted.clone()
    }

    pub fn reason(&self) -> Option<InterruptReason> {
        self.reason.lock().clone()
    }

    pub fn reset(&self) {
        self.tracking_cursor.store(false, Ordering::Relaxed);
        *self.reason.lock() = None;
        self.aborted.store(false, Ordering::SeqCst);
    }
}

impl Drop for HumanInterruptWatchdog {
    fn drop(&mut self) {
        self.stop_thread.store(true, Ordering::Relaxed);
    }
}

pub trait InputDriver: Send + Sync {
    fn execute(&self, action: &Action, watchdog: &HumanInterruptWatchdog) -> Result<()>;
    fn driver_name(&self) -> &'static str;
}

/// Safe no-op input driver for dry-run, guide mode, and benchmarks.
pub struct DryRunInputDriver;

impl InputDriver for DryRunInputDriver {
    fn execute(&self, _action: &Action, _watchdog: &HumanInterruptWatchdog) -> Result<()> {
        Ok(())
    }

    fn driver_name(&self) -> &'static str {
        "dry_run"
    }
}

/// Read the pointer for the interrupt watchdog and frame marker.
#[cfg(windows)]
pub(crate) fn win32_cursor_pos() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut pt) != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn win32_is_esc_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    unsafe { (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8000) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_gate_catches_destructive_commands_and_oversized_batches() {
        let gate = SafetyGate::new(SafetyConfig::default());
        let dangerous = vec![Action::Type {
            text: "rm -rf /important".into(),
        }];
        assert!(matches!(
            gate.evaluate_batch(&dangerous),
            SafetyDecision::RequireConfirmation { .. }
        ));

        let safe = vec![Action::Click { x: 100, y: 200 }];
        assert!(matches!(gate.evaluate_batch(&safe), SafetyDecision::Allow));

        let too_many = vec![Action::Click { x: 1, y: 1 }; 10];
        assert!(matches!(
            gate.evaluate_batch(&too_many),
            SafetyDecision::Deny { .. }
        ));
    }
}