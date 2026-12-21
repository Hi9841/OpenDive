# OpenSkydive

OpenSkydive is an experimental Windows desktop assistant. Hold Right Ctrl to speak, or type a task in the terminal. Answers appear as text.

[**Cua Driver**](https://github.com/trycua/cua) by the Cua team provides desktop screenshots, mouse input and keyboard input. OpenSkydive uses the [0.82.1 Windows x64 release](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.82.1) through MCP. The driver runs as a separate process.

## Build on Windows x64

Install Rust with the MSVC toolchain, Visual Studio C++ Build Tools, LLVM with libclang, and CMake. Run these commands in PowerShell at the repository root.

```powershell
.\scripts\setup-cua.ps1
cargo build --release --workspace
.\target\release\openskydive.exe doctor
```

The setup script checks the release archive against its SHA-256 digest. It installs Cua under target and leaves the system driver alone. Set CUA_DRIVER_PATH to select another executable.

## Use your voice

Download [ggml-base.en.bin from whisper.cpp](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-base.en.bin). Set the path to the file.

```powershell
$env:WHISPER_MODEL = "$HOME\Downloads\ggml-base.en.bin"
.\target\release\openskydive.exe voice
```

Hold Right Ctrl, speak in English and release the key. Press Esc to cancel or exit. The microphone accepts up to 15 seconds per command. The app discards longer commands.

| Say | Result |
| --- | --- |
| "Scroll down" or "Scroll up" | Preview four wheel ticks |
| "Go back" or "Go forward" | Preview Alt+Left or Alt+Right |
| "What does this screen show?" | Ask the configured vision model for a text reply |

Use **voice --execute** to send the four navigation commands to the desktop. The active app determines what the shortcuts do. Other phrases go to the vision model in Guide mode. Start the model first for screen questions.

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
- [whisper.cpp](https://github.com/ggml-org/whisper.cpp), [whisper-rs](https://codeberg.org/tazz4843/whisper-rs) and OpenAI Whisper provide local speech recognition.
- [Qwen2.5-VL](https://github.com/QwenLM/Qwen2.5-VL) provides vision and language inference through Ollama.

OpenSkydive uses the [MIT license](LICENSE). Each external runtime and model has its own license. This repository contains no driver binaries or model weights. See the [architecture](docs/ARCHITECTURE.md).
