use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::Result;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use openskydive_core::{AgentEvent, SessionHandle};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const HUD_HTML: &str = include_str!("../assets/hud.html");
const HUD_HISTORY_CAP: usize = 128;

#[derive(Clone)]
struct HudState {
    handle: SessionHandle,
    history: Arc<Mutex<VecDeque<String>>>,
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum HudCommand {
    Pause,
    Resume,
    Stop,
    Steer { text: String },
    Confirm { allow: bool },
    ToggleCursor { enabled: Option<bool> },
}

pub async fn spawn_hud_server(bind_addr: &str, handle: SessionHandle) -> Result<String> {
    let listener = TcpListener::bind(bind_addr).await?;
    let actual_addr = listener.local_addr()?.to_string();
    let history = Arc::new(Mutex::new(VecDeque::with_capacity(HUD_HISTORY_CAP)));

    // Record serialized events in memory so late-connecting HUD viewers see earlier steps/replies.
    let mut bg_rx = handle.subscribe();
    let bg_history = history.clone();
    tokio::spawn(async move {
        while let Ok(ev) = bg_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&ev) {
                let mut guard = bg_history.lock().await;
                if guard.len() >= HUD_HISTORY_CAP {
                    guard.pop_front();
                }
                guard.push_back(json);
            }
            if matches!(ev, AgentEvent::Completed { .. }) {
                break;
            }
        }
    });

    let app = Router::new()
        .route("/", get(serve_index))
        .route("/ws", get(ws_handler))
        .route("/zdr", get(zdr_status))
        .with_state(HudState { handle, history });

    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            tracing::warn!("HUD server stopped: {err}");
        }
    });

    Ok(format!("http://{actual_addr}"))
}

async fn serve_index() -> Html<&'static str> {
    Html(HUD_HTML)
}

async fn zdr_status(State(state): State<HudState>) -> impl IntoResponse {
    Json(state.handle.zdr_snapshot())
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<HudState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: HudState) {
    let handle = state.handle;
    let (mut sender, mut receiver) = socket.split();
    let mut rx = handle.subscribe();
    let snapshot: Vec<String> = state.history.lock().await.iter().cloned().collect();

    let send_task = tokio::spawn(async move {
        for json in snapshot {
            if sender.send(Message::Text(json.into())).await.is_err() {
                return;
            }
        }
        while let Ok(ev) = rx.recv().await {
            match serde_json::to_string(&ev) {
                Ok(json) => {
                    if sender.send(Message::Text(json.into())).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    tracing::warn!("failed to serialize AgentEvent: {err}");
                }
            }
            if matches!(ev, AgentEvent::Completed { .. }) {
                // Keep socket alive briefly so UI receives final summary
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if let Message::Text(txt) = msg {
            if let Ok(cmd) = serde_json::from_str::<HudCommand>(&txt) {
                match cmd {
                    HudCommand::Pause => handle.set_paused(true),
                    HudCommand::Resume => handle.set_paused(false),
                    HudCommand::Stop => handle.stop(),
                    HudCommand::Steer { text } => handle.steer(text),
                    HudCommand::Confirm { allow } => handle.respond_confirmation(allow),
                    HudCommand::ToggleCursor { enabled } => match enabled {
                        Some(v) => handle.set_cursor_visible(v),
                        None => {
                            handle.toggle_cursor();
                        }
                    },
                }
            }
        }
    }

    send_task.abort();
}
