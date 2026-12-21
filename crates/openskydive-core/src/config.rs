use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub capture: CaptureConfig,
    pub privacy: PrivacyConfig,
    pub inference: InferenceConfig,
    pub safety: SafetyConfig,
    pub plugins: PluginsConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            capture: CaptureConfig::default(),
            privacy: PrivacyConfig::default(),
            inference: InferenceConfig::default(),
            safety: SafetyConfig::default(),
            plugins: PluginsConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn from_toml_file(path: impl AsRef<Path>) -> Result<Self> {
        let content = std::fs::read_to_string(path.as_ref())
            .with_context(|| format!("failed to read config file {}", path.as_ref().display()))?;
        let cfg: Self = toml::from_str(&content)
            .with_context(|| format!("failed to parse TOML config {}", path.as_ref().display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.capture.target_width >= 320 && self.capture.target_height >= 240,
            "capture target dimensions must be at least 320x240"
        );
        anyhow::ensure!(
            (10..=100).contains(&self.capture.jpeg_quality),
            "jpeg_quality must be in 10..=100"
        );
        anyhow::ensure!(
            self.capture.tile_size >= 8 && self.capture.tile_size <= 256,
            "tile_size must be in 8..=256"
        );
        anyhow::ensure!(
            self.safety.max_batch_actions >= 1 && self.safety.max_batch_actions <= 20,
            "max_batch_actions must be in 1..=20"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Execute,
    Guide,
    DryRun,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub profile_name: String,
    pub mode: ExecutionMode,
    pub hud_bind: String,
    pub max_steps: usize,
    pub show_cursor_overlay: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            profile_name: "turbo-zdr".to_string(),
            mode: ExecutionMode::Guide,
            hud_bind: "127.0.0.1:47821".to_string(),
            max_steps: 40,
            show_cursor_overlay: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureConfig {
    pub target_width: u32,
    pub target_height: u32,
    pub jpeg_quality: u8,
    pub tile_size: u32,
    pub change_threshold: f32,
    pub poll_interval_ms: u64,
    pub settle_timeout_ms: u64,
    pub settle_stable_ms: u64,
    pub enable_roi_crop: bool,
    pub capture_cursor: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            target_width: 1280,
            target_height: 720,
            jpeg_quality: 72,
            tile_size: 32,
            change_threshold: 0.002,
            poll_interval_ms: 10,
            settle_timeout_ms: 120,
            settle_stable_ms: 25,
            enable_roi_crop: true,
            capture_cursor: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaticMaskRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    pub zero_data_retention: bool,
    pub require_server_zdr_attestation: bool,
    pub zeroize_memory: bool,
    pub forbid_disk_writes: bool,
    pub blocked_processes: Vec<String>,
    pub blocked_title_keywords: Vec<String>,
    pub static_masks: Vec<StaticMaskRect>,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            zero_data_retention: true,
            require_server_zdr_attestation: false,
            zeroize_memory: true,
            forbid_disk_writes: true,
            blocked_processes: vec![
                "1password",
                "bitwarden",
                "keepass",
                "keepassxc",
                "lastpass",
                "dashlane",
                "enpass",
                "protonpass",
                "gpg",
                "credentialuibroker",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            blocked_title_keywords: vec![
                "inprivate",
                "incognito",
                "private browsing",
                "password",
                "vault",
                "keychain",
                "banking",
                "credit card",
                "secret",
                ".env",
                "authenticator",
                "2fa",
                "recovery phrase",
                "seed phrase",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            static_masks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceBackendKind {
    BinaryWs,
    OpenaiCompat,
    MockFast,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct InferenceConfig {
    pub backend: InferenceBackendKind,
    pub endpoint: String,
    pub http_endpoint: String,
    pub model: String,
    pub api_key_env: String,
    pub max_context_frames: usize,
    pub use_compact_sap: bool,
    pub max_tokens: u32,
    pub temperature: f32,
    pub request_timeout_ms: u64,
    /// OpenAI-compat vision detail level: "low", "high", or "auto"
    pub vision_detail: String,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            backend: InferenceBackendKind::BinaryWs,
            endpoint: "ws://127.0.0.1:8787/ws/v1/stream".to_string(),
            http_endpoint: "http://127.0.0.1:8787/v1/chat/completions".to_string(),
            model: "qwen2.5vl:7b".to_string(),
            api_key_env: "OPENSKYDIVE_API_KEY".to_string(),
            max_context_frames: 3,
            use_compact_sap: true,
            max_tokens: 128,
            temperature: 0.0,
            request_timeout_ms: 15_000,
            vision_detail: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub human_mouse_interrupt_px: i32,
    pub double_esc_window_ms: u64,
    pub require_confirmation_patterns: Vec<String>,
    pub max_batch_actions: usize,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            human_mouse_interrupt_px: 18,
            double_esc_window_ms: 450,
            require_confirmation_patterns: vec![
                "rm -rf",
                "format ",
                "del /s",
                "Remove-Item -Recurse",
                "purchase",
                "checkout",
                "wire transfer",
                "delete account",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            max_batch_actions: 6,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub before_action_hooks: Vec<Vec<String>>,
    pub after_action_hooks: Vec<Vec<String>>,
}
