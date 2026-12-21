# Privacy limits

Cua Driver sees the full primary display before OpenSkydive applies masks. The driver sends a PNG through a local pipe. OpenSkydive checks visible window titles, process names and configured rectangles before it sends a JPEG to the model. These rules can miss sensitive content.

OpenSkydive clears selected audio and image buffers in memory. The audit counters cover instrumented application buffers and writes only. They cannot verify the behavior of the OS, Cua Driver, Ollama, model providers, terminal history or every temporary copy. A server attestation is a claim by that server.

Voice input uses local Parakeet INT8. Hands-free mode processes microphone audio locally while it waits for the wake phrase. The terminal can show control names and actions. A phrase outside the local command list can send the transcript and a masked screenshot to the configured model. Remote profiles can transmit data off the device. A local proxy can also forward data to a remote server.

Keep the HUD on loopback. Its clients can see session data and control the agent. Close private windows before use. Avoid sensitive accounts and test execute mode in an isolated desktop.
