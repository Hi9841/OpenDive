# OpenSkydive

OpenSkydive is an experimental Windows desktop assistant. Hold Right Ctrl to speak, or type a task in the terminal. Answers appear as text.

[**Cua Driver**](https://github.com/trycua/cua) by the Cua team provides desktop screenshots, mouse input and keyboard input. OpenSkydive uses the [0.82.1 Windows x64 release](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.82.1) through MCP. The driver runs as a separate process.

## Build on Windows x64

Install Rust with the MSVC toolchain, and Visual Studio C++ Build Tools. Run these commands in PowerShell at the repository root.

```powershell
.\scripts\setup-cua.ps1
cargo build --release --workspace
.\target\release\openskydive.exe doctor
```

The setup script checks the release archive against its SHA-256 digest. It installs Cua under target and leaves the system driver alone. Set CUA_DRIVER_PATH to select another executable.

## Use your voice

Run one of these commands from the repository root. The launcher checks for a local copy of [Parakeet TDT v3 0.6B INT8](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx). It downloads missing model files (about 667 MB) and ONNX Runtime for Windows x64. It checks SHA-256 digests before use.

```powershell
.\scripts\voice.ps1
.\scripts\voice.ps1 -Execute
.\scripts\voice.ps1 -HandsFree -Execute
```

Start in preview mode. Hold Right Ctrl, speak in English and release the key. Press Esc to exit. With **-HandsFree**, the microphone stays active between commands. Say "Skydive" and wait for the Listening banner. Start your command within eight seconds. You can also say "Skydive, scroll down" in one phrase. Say "cancel" to dismiss the banner. The app discards commands that exceed 15 seconds.

| Say | With -Execute |
| --- | --- |
| "Scroll down" or "Scroll up" | Send four wheel ticks to the active window |
| "Go back" or "Go forward" | Send Alt+Left or Alt+Right |
| "Click Settings" | Find one enabled control with that exact name and invoke it |
| "Undo that" | Send the opposite scroll or navigation command in the same window within 30 seconds |
| "What does this screen show?" | Ask the configured vision model for a text reply in Guide mode |

Voice commands use the window that had focus when speech started. A focus change cancels the action. Clicks require a unique accessible control. Undo cannot restore arbitrary app state or reverse clicks. An opposite scroll can overshoot at a page boundary.

**Test on harmless windows first.** Speech recognition can mishear a command. The wake phrase does not identify the speaker. Named controls can have side effects. Use preview mode for sensitive apps.

Navigation, undo and named clicks need no vision model. Other phrases can start a screen question. For those, start the model below. Use -Model to select a local Parakeet INT8 directory with the encoder, joint decoder, vocabulary and config.

### Measure a voice command

Run this test on an unlocked Windows desktop. Keep the test window in front. It has a Settings button that changes the window title on each click.

```powershell
.\scripts\benchmark-voice.ps1
.\scripts\benchmark-voice.ps1 -HandsFree
```

The test uses a synthetic speech clip. It measures transcription, command selection, accessibility lookup, click dispatch and the title check. It excludes model startup, microphone capture and pause detection. The first run warms the model. The next five runs measure repeated commands.

## Start the local vision model

Install [Ollama](https://ollama.com). Start Ollama, then run these commands in a separate terminal.

```powershell
ollama pull qwen2.5vl:7b
.\target\release\openskydive-server.exe --engine upstream_proxy --upstream http://127.0.0.1:11434
```

The server uses a test stub if you omit the engine option. In another terminal, try a read-only task.

```powershell
.\target\release\openskydive.exe run "Explain the active window" --mode guide --max-steps 1
```

Open the local HUD address that the terminal prints. The HUD supports typed instructions, pause, stop and cursor controls. Use the terminal for local voice input.

**Use a test desktop for run --mode execute.** This mode gives the vision model general mouse and keyboard control. It has more permissions than voice mode. It can act on incorrect instructions or select the wrong control. Review the [privacy limits](docs/ZDR_SPEC.md) first.

## Tests

Run cargo test --workspace after the Cua setup script. Desktop tests need an unlocked Windows session. The separate user workflow script changes the clipboard and controls real apps. Use a disposable desktop for it.

## Credits

- [Cua and its contributors](https://github.com/trycua/cua) maintain Cua Driver.
- [Nosedive by stepupgaming](https://github.com/stepupgaming/nosedive) inspired the push-to-talk controls and short voice commands.
- [NVIDIA Parakeet](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), [istupakov's ONNX export](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx), [parakeet-rs](https://github.com/altunenes/parakeet-rs) and [ONNX Runtime](https://github.com/microsoft/onnxruntime) provide local speech recognition.
- [Qwen2.5-VL](https://github.com/QwenLM/Qwen2.5-VL) provides vision and language inference through Ollama.

OpenSkydive uses the [MIT license](LICENSE). Each external runtime and model has its own license. This repository contains no driver binaries or model weights. See the [architecture](docs/ARCHITECTURE.md).
