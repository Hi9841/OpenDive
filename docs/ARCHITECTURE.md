# Desktop and voice architecture

OpenDive uses Rust 2024. The Windows CLI starts a private Cua Driver MCP process over standard input and output. A session shares one connection for primary display screenshots and actions. The client requests full-size PNG images to preserve desktop coordinates.

The client decodes each image, adds an optional pointer marker and applies window masks. It resizes the result, checks for changes and encodes a JPEG. The Rust proxy sends the task, image and recent actions to the configured model. The default local setup uses Qwen2.5-VL 7B through Ollama.

The client parses compact actions and checks safety rules. Guide mode shows hints. Execute mode sends input through Cua Driver. The Rust client still uses Windows APIs for window masks, the overlay, hotkeys and interruption checks.

The separate voice command uses CPAL for audio and Parakeet TDT v3 INT8 with ONNX Runtime on the CPU for local transcription. The listener converts microphone samples to mono audio at 16 kHz. It checks 10 ms blocks for speech. After a 70 ms pause it prepares a command while the microphone continues to collect audio. More speech invalidates that draft. Push-to-talk waits for key release. Hands-free mode requires a wake phrase and 280 ms of silence. A standalone wake phrase opens an eight-second window for a single follow-up. The listener keeps the same audio stream and target window. These thresholds do not include time for transcription.

The client keeps the Parakeet model and Cua connection open. Navigation commands bypass screenshots. Named clicks query the active window through Cua and use a fresh accessibility token. The client checks the process and window before dispatch. It remembers one inverse action for 30 seconds. Other requests can start a read-only screen question. OpenDive accepts text replies only. With the default Qwen profile, the app checks Ollama on port 11434 and starts it if necessary. It runs the Rust proxy on an ephemeral loopback port. Voice mode checks model availability again before each question. Custom endpoints use their configured servers.

The voice indicator uses a native Windows layered window and a dedicated render thread. It leaves input focus with the active app. The indicator requests exclusion from screen capture.

The HUD uses HTML, CSS and JavaScript. Axum and Tokio provide its HTTP and WebSocket endpoints.
