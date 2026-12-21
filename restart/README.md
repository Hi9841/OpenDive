# OpenDive for Windows

OpenDive uses the [Freefall Rust crates](https://github.com/walidboulanouar/freefall/tree/67d375713405aab12cea4bc5eadab121d822af71/clients) directly. Cargo pins the command grammar, safety rules, event planner, Windows input backend and user takeover monitor to the same revision. Credit goes to the Freefall contributors under [their MIT license](third-party/Freefall-LICENSE). [Cua Driver](https://github.com/trycua/cua) provides the agent cursor and app lookup. The controller uses Rust and runs without a Python service.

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

Test [Trit](https://github.com/Hi9841/trit) with [Parakeet Unified English Q8](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf) locally. Set `$env:OPENDIVE_REDUX=1` before launching to use the smaller [Redux model](https://huggingface.co/moondream/parakeet-redux). Say "OpenDive, open Google Chrome" and pause. Use `--cpu` to disable GPU selection.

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

Say "OpenDive, make Google Chrome full screen" to focus Chrome and request full screen. OpenDive checks the window bounds before and after F11. If a phrase sounds similar but the target is ambiguous, it asks for spoken confirmation. This operation stays local.

For a screen task, focus the target window before speaking. Freefall checks each command. Navigation and scrolling can run automatically. Clicks, dragging, typing and other actions flagged for review require F8. Esc cancels. Manual input interrupts the current plan. During voice-driven screen tasks, say "stop", "cancel" or "pause" to stop pending actions. The controller checks speech while waiting for ACP responses and before dispatch. An action already sent to Windows may finish.

The default model is `gpt-6-luna`. Automatic effort tries `minimal` and then `low`. The planner has a ten-command budget and can stream up to four independent keyboard commands per image. A pointer or app change needs a fresh image. Images are up to 1280 pixels wide. This Windows build does not yet port the full Freefall UI, the task queue, drawing tools, all accessibility commands or continuous video.

## Checks

Run `.\test-voice.ps1` with Chrome installed. It synthesizes a voice command, focuses Chrome, verifies the Cua cursor and tests Tab in a temporary Windows form. The default suite runs locally. Set `$env:OPENDIVE_TEST_ACP=1` to have the Tab test request its command from the signed-in model with a synthetic image. This uses subscription quota.
