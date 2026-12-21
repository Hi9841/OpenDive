# OpenDive for Windows

This Rust workspace ports a subset of [Freefall's line commands](https://github.com/walidboulanouar/freefall/blob/67d375713405aab12cea4bc5eadab121d822af71/src/freefall/commands.py) and its separation of planning, approval and execution. Credit goes to the Freefall contributors. See [their MIT license](third-party/Freefall-LICENSE). OpenDive uses [Cua Driver 0.82.1](https://github.com/trycua/cua) for its agent cursor, app catalog, launch and focus. Windows SendInput delivers the approved mouse and keyboard input.

## Start

Use Windows x64 with the Codex CLI on PATH, Rust, Forge and the Visual Studio C++ build tools. Run these commands from this directory.

```powershell
.\setup.ps1
.\target\release\opendive.exe probe
.\login.ps1
.\target\release\opendive.exe models
.\target\release\opendive.exe check
```

The [Codex ACP adapter](https://github.com/baldaworks/codex-acp) opens ChatGPT sign-in in your browser. It uses a separate profile in `%LOCALAPPDATA%\OpenDive\codex`. The adapter receives no OpenAI or Codex API key from your shell. Model availability depends on the signed-in account and adapter.

If the browser does not open, run `.\login.ps1 -DeviceCode` from this directory in your own terminal with the Codex CLI installed. Follow the displayed instructions and keep the code private. Both sign-in paths check access by opening an ACP session and listing available models.

The check command sends a generated red square to the selected model. It uses your subscription and does not capture the desktop.

Test [Trit](https://github.com/Hi9841/trit) with [Parakeet Redux](https://huggingface.co/moondream/parakeet-redux) locally. Say "OpenDive, open Google Chrome" and pause. Use `--cpu` to disable GPU selection.

```powershell
.\target\release\opendive.exe listen
.\target\release\opendive.exe transcribe sample.wav
```

## Plan and act

Exact app launches use the local Windows app catalog. **Screen tasks send your request and a JPEG of the foreground window to ChatGPT**, including anything covering that window on the primary display. Keep sensitive content off screen. Audio stays local. Even a dry run consumes subscription usage.

```powershell
.\target\release\opendive.exe run --model gpt-6-luna --reasoning auto
.\target\release\opendive.exe run --wake "Dive" --execute --steps 3
```

Run the voice assistant from this directory.

```powershell
.\target\release\opendive.exe run --execute
```

Say "OpenDive, open Google Chrome" or "OpenDive, switch to Notepad". OpenDive prints what it heard and acts on exact app matches without F8. It listens for the wake word again after each task. Hold Esc to exit. Use `--hide-pointer` to disable the Cua arrow.

For a screen task, focus the target window before speaking. The planner can propose clicks, double-clicks, right-clicks, scrolling, pointing, motion, typing, keyboard shortcuts and app launches. Review the proposal in the console and press F8 in the target window to approve it. An approved launch can continue on the new app. Unexpected focus changes stop the task. Omit `--execute` for a preview. Use `--goal "Read the heading"` for a single typed request with a three-second window switch delay.

The default model is `gpt-6-luna`. Automatic effort chooses `minimal` first and `low` second. A missing model or unsupported explicit effort stops the run. The default limit is ten planner turns. Each sends one image up to 1280 pixels wide. OpenDive parses streamed text as each line completes and permits one command per image. The microphone pauses during execution.

## Checks

Run `.\test-voice.ps1` on a visible Windows desktop with Chrome installed. It synthesizes a wake phrase and command, transcribes the WAV with Trit, focuses Chrome and checks the Cua cursor window. It also runs command validation and simulated ACP tests. Use `check` to verify live model access with a generated image.
