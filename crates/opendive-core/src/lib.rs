pub mod cua;
pub mod capture;
pub mod config;
pub mod inference;
pub mod input;
pub mod orchestrator;
pub mod overlay;
pub mod plugins;
pub mod protocol;
pub mod zdr;

pub use config::{AppConfig, ExecutionMode, InferenceBackendKind};
pub use orchestrator::{AgentEvent, AgentOrchestrator, SessionHandle, StepTelemetry};
pub use overlay::CursorOverlay;
pub use protocol::{Action, ActionBatch, CoordSpace};
pub use zdr::{EphemeralBuffer, EphemeralText, PrivacyShield, ZdrAuditLedger, ZdrSnapshot};
