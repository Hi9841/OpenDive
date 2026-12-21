# Desktop and voice architecture

OpenSkydive uses Rust 2024. The Windows CLI starts a private Cua Driver MCP process over standard input and output. A session shares one connection for primary display screenshots and actions. The client requests full-size PNG images to preserve desktop coordinates.

The client decodes each image, adds an optional pointer marker and applies window masks. It resizes the result, checks for changes and encodes a JPEG. The Rust proxy sends the task, image and recent actions to the configured model. The default local setup uses Qwen2.5-VL 7B through Ollama.

The client parses compact actions and checks safety rules. Guide mode shows hints. Execute mode sends input through Cua Driver. The Rust client still uses Windows APIs for window masks, the overlay, hotkeys and interruption checks.

The separate voice command uses CPAL for audio and whisper.cpp for local transcription. Recognition starts after key release. Four exact navigation phrases bypass vision inference. Other phrases start a single Guide turn. Voice mode has no multi-turn memory, speculative actions or automatic undo.

The HUD uses HTML, CSS and JavaScript. Axum and Tokio provide its HTTP and WebSocket endpoints.
