# OpenDive for Windows

This Rust workspace ports a subset of [Freefall's line commands](https://github.com/walidboulanouar/freefall/blob/67d375713405aab12cea4bc5eadab121d822af71/src/freefall/commands.py) and its separation of planning, approval and execution. Credit goes to the Freefall contributors. See [their MIT license](third-party/Freefall-LICENSE). OpenDive reuses its Windows pointer overlay.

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

**Run sends your transcript and a JPEG of the foreground window to ChatGPT**, including anything covering that window on the primary display. Keep sensitive content off screen. Audio stays local. Even a dry run consumes subscription usage.

```powershell
.\target\release\opendive.exe run --model gpt-6-luna --reasoning auto
.\target\release\opendive.exe run --wake "Dive" --execute --steps 3
```

Switch to the target window before speaking. The microphone closes after one request. You can also use `--goal "Read the heading"` and switch windows within three seconds. By default OpenDive prints the first proposed action and stops. With `--execute`, review the console and press F8 in the target window for each action. Hold Esc to cancel. Use `--hide-pointer` to hide the target arrow.

The default model is `gpt-6-luna`. Automatic effort chooses `minimal` first and `low` second. A missing model or unsupported explicit effort stops the run. The default limit is four planner turns. Each sends one image up to 1280 pixels wide. The client parses streamed text as each line completes and permits one command per image. It stops on focus changes, including after launching another app. It supports clicks, vertical scrolling, typing, four keys, opening Chrome and text answers. Continuous voice interruption and a separate decision model are outside this build.

## Checks

Run `cargo test --release -- --include-ignored` with a visible Windows desktop. The capture test validates commands locally without injecting input. The ACP test uses simulated replies. Use `probe` to check the installed adapter and `models` to check account access.
