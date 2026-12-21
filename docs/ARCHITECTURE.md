# Desktop and voice architecture

OpenDive uses Rust 2024. The Windows CLI starts a private Cua Driver MCP process over standard input and output. Live voice tasks use a separate Cua connection for screen capture so the input driver can act during capture. The client requests full-size PNG images to preserve desktop coordinates.

The client decodes each image, adds an optional pointer marker and applies window masks. It resizes the result, checks for changes and encodes a JPEG. The Rust proxy sends the task, image and recent actions to the configured model. The image-only profile uses Qwen2.5-VL 7B through Ollama.

The client parses compact actions and checks safety rules. Guide mode shows hints. Execute mode sends input through Cua Driver. The Rust client still uses Windows APIs for window masks, the overlay, hotkeys and interruption checks.

The separate voice command uses CPAL for audio and Parakeet TDT v3 INT8 with ONNX Runtime on the CPU for local transcription. The listener converts microphone samples to mono audio at 16 kHz. It checks 10 ms blocks for speech. After 160 ms of quiet, it drafts a command while the microphone continues to collect audio. More speech invalidates the draft. Push-to-talk waits for key release. In hands-free mode a standalone wake phrase arms one command without a start deadline. The recognizer discards idle audio except for a short lead-in. It processes long utterances in chunks. A command ends after 850 ms of silence by default. The overlay shows an animated badge during listening and hides after a successful action.

The client keeps the Parakeet model and Cua connection open. App launches and named clicks use Cua directly. Live scroll and window commands can start screen capture while OpenDive checks for another clause. Cua supplies the Windows app catalog and launch paths. OpenDive checks the foreground window after a launch or switch. Named clicks query the active window through Cua and use a fresh accessibility token. The client checks the process and window before dispatch. It remembers one inverse action for 30 seconds. Other requests can start a read-only screen question. OpenDive accepts text replies only. With the optional Qwen profile, the app checks Ollama on port 11434 and starts it if necessary. It runs the Rust proxy on an ephemeral loopback port. Voice mode checks model availability again before each question. Custom endpoints use their configured servers.

The voice indicator uses a native Windows layered window and a dedicated render thread. It leaves input focus with the active app. The indicator requests exclusion from screen capture.

The HUD uses HTML, CSS and JavaScript. Axum and Tokio provide its HTTP and WebSocket endpoints.

## Concurrent input and actions

The CPAL stream stays open in hands-free mode. Parakeet TDT v3 INT8 decodes successive audio windows. While the user speaks, the listener checks for a complete clause followed by "then" every 400 ms of incoming audio. Two matching observations can commit a scroll, maximize or restore operation. The final transcript must start with the committed actions. OpenDive drops that prefix to prevent duplicate input. Other operations wait for the end of speech.

The Windows hands-free launcher uses a Rust producer and a C++ llama.cpp worker. After wake detection, a recognized screen task activates a second PCM buffer. The producer takes the first utterance from the listener and subsequent samples directly from the callback. Every 6,400 samples or more, it pairs the next disjoint interval with a masked image of the primary display. A bounded queue holds up to eight pairs. Backpressure slows capture if inference falls behind. A microphone backlog longer than ten seconds ends the stream.

The worker evaluates both encoders and appends the embeddings to a shared 16,384-token context. Each evaluation reports image tokens, audio tokens and the current position. The worker clears the context at a task boundary and after 14,800 positions. A decision request waits for a capture that started after the request. Earlier pairs still enter the context. Decoding and encoding share a single worker. Capture continues while it generates a reply. OpenDive validates the proposed action and checks window focus. It uses a fresh accessibility token for named controls.

With an explicit Qwen profile, the optional Ollama backend retains only the latest masked screenshot for each request and uses structured JSON. This profile has no raw audio input. Both modes can make mistakes. The voice listener monitors for stop and replacement commands during planning.