use serde::{Deserialize, Serialize};
use std::io::{self, Read};

#[derive(Deserialize)]
struct HookPayload {
    #[serde(default)]
    actions: Vec<HookAction>,
}

#[derive(Deserialize)]
struct HookAction {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: String,
}

#[derive(Serialize)]
struct HookResponse {
    allow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

fn main() {
    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let payload: HookPayload = serde_json::from_str(&input).unwrap_or(HookPayload {
        actions: Vec::new(),
    });

    for action in &payload.actions {
        if action.kind == "type" {
            let lower = action.text.to_ascii_lowercase();
            if lower.contains("sudo rm") || lower.contains("drop table") {
                println!(
                    "{}",
                    serde_json::to_string(&HookResponse {
                        allow: false,
                        reason: Some("Blocked by native openskydive-guard policy"),
                    })
                    .unwrap()
                );
                return;
            }
        }
    }

    println!(
        "{}",
        serde_json::to_string(&HookResponse {
            allow: true,
            reason: None,
        })
        .unwrap()
    );
}
