# OpenDive

**[Start with the new Rust version](restart/README.md)** for ChatGPT through ACP and local Parakeet speech recognition through Trit. The rest of this page documents the earlier Windows prototype.

OpenDive is an experimental Windows desktop assistant. Say "OpenDive" or hold Right Ctrl to speak. A floating indicator shows when the app listens, reads your screen or has an answer. It leaves your active window in focus.

[**Cua Driver**](https://github.com/trycua/cua) by the Cua team provides desktop screenshots, mouse input and keyboard input. OpenDive uses the [0.82.1 Windows x64 release](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.82.1) through MCP. The driver runs as a separate process.

## Build on Windows x64

Install Rust with the MSVC toolchain and Visual Studio C++ Build Tools. Run these commands in PowerShell at the repository root.

```powershell
.\scripts\setup-cua.ps1
cargo build --release --workspace
.\target\release\opendive.exe doctor
```

The setup script checks the release archive against its SHA-256 digest. It installs Cua under target and leaves the system driver alone. Set CUA_DRIVER_PATH to select another executable.

## Use your voice

Run one of these commands from the repository root. The launcher checks for a local copy of [Parakeet TDT v3 0.6B INT8](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx). It downloads missing model files (about 667 MB) and ONNX Runtime for Windows x64. It checks SHA-256 digests before use.

```powershell
.\scripts\voice.ps1
.\scripts\voice.ps1 -Execute
.\scripts\voice.ps1 -HandsFree -Execute
.\scripts\voice.ps1 -HandsFree -Execute -WakeWord "Nova"
```

Without -Execute, OpenDive previews actions. Hold Right Ctrl to speak and release it to finish. Press Esc to exit.

With **-HandsFree**, say "OpenDive, open Google Chrome" or say "OpenDive" and wait for the listening badge. Take as long as you need to start speaking. The next command ends after 850 ms of silence. Use -SilenceMs 1200 for longer pauses (range 300 to 5000). Say "cancel" to dismiss the badge. Each command needs a new wake phrase. The microphone stays active and checks speech locally while the indicator is hidden.

The default also recognizes "Skydive". A custom wake phrase replaces both names. Set OPENDIVE_WAKE_WORD to reuse your choice across launches.

| Say | With -Execute |
| --- | --- |
| "Open Google Chrome" or "Switch to Spotify" | Launch an installed app or focus a running app |
| "Maximize this window", "Minimize window" or "Restore window" | Change the active window |
| "Open settings", "Open File Explorer" or "Show desktop" | Send the Windows shortcut |
| "Snap left" or "Snap right" | Dock the active window |
| "Volume up", "Volume down", "Toggle mute", "Toggle playback" or "Next track" | Use system media controls |
| "New tab", "Next tab", "Refresh" or "Zoom in" | Send the shortcut to the active app |
| "Select all", "Copy", "Paste" or "Type Hello World" | Edit the focused field |
| "Scroll down" or "Scroll up" | Send four wheel ticks to the active window |
| "Go back" or "Go forward" | Send Alt+Left or Alt+Right |
| "Click Settings" | Find one enabled control with that exact name and invoke it |
| "Undo that" | Send the opposite scroll or navigation command in the same window within 30 seconds |
| "What does this screen show?" | Ask the configured vision model for a text reply in Guide mode |

Voice commands use the window that had focus when speech started. A focus change cancels the action. Clicks require a unique accessible control. Undo cannot restore arbitrary app state or reverse clicks. An opposite scroll can overshoot at a page boundary.

**Test on harmless windows first.** Speech recognition can mishear a command. The wake phrase does not identify the speaker. Named controls can have side effects. Use preview mode for sensitive apps.

Direct controls use local rules. OpenDive never passes speech to a shell. Use -Model to select a Parakeet INT8 directory. Push-to-talk and read-only PCM replay use the configured screen question server. With the default settings, install Ollama and run `ollama pull qwen2.5vl:7b` once for these questions.

Run .\scripts\test-voice-chrome.ps1 to test hands-free app control with synthesized speech. It opens or focuses Chrome after a standalone wake phrase and a nine-second pause.

### Live control on Windows

The hands-free launcher defaults to [Gemma 4 E2B](https://huggingface.co/google/gemma-4-E2B-it) with [llama.cpp](https://github.com/ggml-org/llama.cpp/releases/tag/b13578) and Vulkan. Use a Windows x64 computer with Visual Studio C++ tools and a Vulkan-capable GPU. First use downloads about 3.4 GB of [quantized model files](https://huggingface.co/ggml-org/gemma-4-E2B-it-GGUF) plus the runtime. The installer checks SHA-256 hashes and compiles the C++ worker. Review the upstream model terms before use.

```powershell
.\scripts\setup-omni.ps1
.\scripts\voice.ps1 -HandsFree -Execute
```

Wait for the microphone status before speaking. The worker warms up with synthetic data. After you update OpenDive, rerun setup-omni.ps1 to rebuild the worker. For the optional image-only path, install Ollama, pull qwen3-vl:4b-instruct and add -VisionModel qwen3-vl:4b-instruct to the launcher.
- Say "OpenDive, maximize this window then restore this window then scroll down." A complete scroll, maximize or restore instruction before "then" can run while you speak. OpenDive checks two partial transcripts before it acts. A correction can stop the remaining steps. It cannot reverse an action that already ran.
- Say "OpenDive, open Google Chrome then open a new tab." App launches, clicks and typing wait for the end of your instruction. Use up to 12 direct steps. An app switch changes the target for the next step.
- Say "OpenDive, take over and open Settings in this app and tell me which options are visible." The local model checks the screen after each action. It can request installed apps, named buttons, text entry, scrolling and navigation. Some apps do not expose accessible controls. Check the final result, especially when the app changes slowly.
- Say "stop" during a running task, use Esc, or move the mouse while the model plans. A new wake phrase interrupts the task and starts another request. Cancellation cannot undo input already sent. Press F8 to approve one proposed input when the badge asks. OpenDive stops if approval expires.

During live tasks a single Gemma session processes consecutive microphone segments and every captured screen image. It processes input between actions and generates text when OpenDive requests a decision. Parakeet still handles wake detection, interruptions and early reversible commands. Capture cadence follows audio and GPU throughput. A new task starts with a fresh model context. See [privacy limits](docs/ZDR_SPEC.md).

Run these checks one at a time. The first alternates an audio transcription request and an image reading request in one live model session. The desktop checks use synthetic speech and a temporary Windows test app. Leave it in front. They verify mid-speech window changes, concurrent inference, spoken cancellation, two changing buttons and a random result.

```powershell
.\scripts\test-omni.ps1
.\scripts\test-voice-task.ps1 -Live
.\scripts\test-voice-task.ps1
```

### Measure a voice command

Run this test on an unlocked Windows desktop. Keep the test window in front. It has a Settings button that changes the window title on each click.

```powershell
.\scripts\benchmark-voice.ps1
.\scripts\benchmark-voice.ps1 -HandsFree
```

The test uses a synthetic speech clip. It measures transcription, command selection, accessibility lookup, click dispatch and the title check. It excludes model startup, microphone capture and pause detection. The first run warms the model. The next five runs measure repeated commands.

### Test a spoken screen question

Run `.\scripts\test-voice-question.ps1 -WakeWord Nova -Color Green -ReadWord` on an unlocked test desktop. The script opens a temporary full-screen window with a random word. It replays synthetic speech through voice mode and checks the answer against the word. It bypasses the physical microphone. The replay option cannot execute desktop actions.

## Start the local vision model for typed tasks

Install [Ollama](https://ollama.com). Start Ollama, then run these commands in a separate terminal.

```powershell
ollama pull qwen2.5vl:7b
.\target\release\opendive-server.exe --engine upstream_proxy --upstream http://127.0.0.1:11434
```

Only the standalone server uses a test stub if you omit the engine option. In another terminal, try a read-only task.

```powershell
.\target\release\opendive.exe run "Explain the active window" --mode guide --max-steps 1
```

Open the local HUD address that the terminal prints. The HUD supports typed instructions, pause, stop and cursor controls. Use the terminal for local voice input.

**Use a test desktop for run --mode execute.** This mode gives the vision model general mouse and keyboard control. It has more permissions than voice mode. It can act on incorrect instructions or select the wrong control. Review the [privacy limits](docs/ZDR_SPEC.md) first.

## Tests

Run cargo test --workspace after the Cua setup script. Desktop tests need an unlocked Windows session. The separate user workflow script changes the clipboard and controls real apps. Use a disposable desktop for it.

## Credits

[Skydive by OpenAI](https://openai.com/index/meet-skydive/) inspired the floating voice interface. OpenDive is an independent project.

- [Cua and its contributors](https://github.com/trycua/cua) maintain Cua Driver.
- [Nosedive by stepupgaming](https://github.com/stepupgaming/nosedive) inspired the push-to-talk controls and short voice commands.
- [NVIDIA Parakeet](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), [istupakov's ONNX export](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx), [parakeet-rs](https://github.com/altunenes/parakeet-rs) and [ONNX Runtime](https://github.com/microsoft/onnxruntime) provide local speech recognition.
- [Google DeepMind Gemma 4](https://huggingface.co/google/gemma-4-E2B-it) and [llama.cpp](https://github.com/ggml-org/llama.cpp) provide the live audio and image model and native runtime.
- [Qwen2.5-VL](https://github.com/QwenLM/Qwen2.5-VL) provides vision and language inference through Ollama.

OpenDive uses the [MIT license](LICENSE). Each external runtime and model has its own license. This repository contains no driver binaries or model weights. See the [architecture](docs/ARCHITECTURE.md).
