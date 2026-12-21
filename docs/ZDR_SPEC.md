# Privacy limits

Cua Driver sees the full primary display before OpenDive applies masks. The driver sends a PNG through a local pipe. OpenDive checks visible window titles, process names and configured rectangles before it sends a JPEG to the model. These rules can miss sensitive content.

OpenDive clears selected audio and image buffers in memory. The audit counters cover instrumented application buffers and writes only. They cannot verify the behavior of the OS, Cua Driver, Ollama, model providers, terminal history or every temporary copy. A server attestation is a claim by that server.

Voice input uses local Parakeet INT8. Hands-free mode processes microphone audio locally while it waits for the wake phrase. Voice mode does not print each transcript. It prints screen answers and errors. Requests classified as screen questions can send the question and a masked screenshot to the configured model. Unsupported commands do not automatically trigger a screen capture. Remote profiles can transmit data off the device. A local proxy can also forward data to a remote server.

In hands-free mode, partial recognition can start screen capture before speech ends, including in preview. The default local Gemma worker receives masked images and raw microphone audio through private pipes. The queue holds up to eight pairs, plus in-flight buffers. The model retains context in GPU memory between evaluations. It resets this context before the next task. Temporary copies and GPU buffers are outside the memory-clearing audit. The optional Qwen task planner sends selected masked images, text and action history to local Ollama. Both local task paths refuse mandatory server attestation.

Keep the HUD on loopback. Its clients can see session data and control the agent. Close private windows before use. Avoid sensitive accounts and test execute mode in an isolated desktop.
