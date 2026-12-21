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

The check command sends a synthetic window list and a generated red square to the selected model. It uses your subscription and does not capture the desktop.

Test [Trit](https://github.com/Hi9841/trit) with [Parakeet Unified English Q8](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf) locally. Set `$env:OPENDIVE_REDUX=1` before launching to use the smaller [Redux model](https://huggingface.co/moondream/parakeet-redux). Say "OpenDive, open Google Chrome" and pause. Use `--cpu` to disable GPU selection.

```powershell
.\target\release\opendive.exe listen
.\target\release\opendive.exe transcribe sample.wav
```

## Plan and act

From this directory, start voice control with the following command.

```powershell
.\target\release\opendive.exe run --execute
```

Say the wake word followed by your request. You can name an app even when another window is in front. OpenDive returns to the wake word after each task. Hold Esc to exit. Use `--wake "Dive"` to change the name or `--hide-pointer` to hide the Cua arrow.

**Every task uses ChatGPT.** Speech recognition runs locally. OpenDive sends the transcript and a list of running app names with temporary window numbers. The list omits window titles, paths and recognized console hosts. The planner can focus a listed window, request an app by its installed name or ask for clarification. Once the target is active, OpenDive sends images of its visible screen area, including other content covering it. Keep sensitive content off that display. The primary display is supported.

Omit `--execute` for a preview. A preview stops before switching windows or launching an app. Both modes use subscription quota.

```powershell
.\target\release\opendive.exe run --goal "Show me the search button in my browser"
.\target\release\opendive.exe run --model gpt-6-luna --reasoning auto --execute
```

The default model is `gpt-6-luna`. Automatic effort tries `minimal` and then `low`. The planner can stream up to four keyboard commands per image. The default budget is ten commands after target selection. Switching apps or changing the window bounds requires a new image. Moving the mouse or typing can interrupt a task. During voice tasks, say "stop", "cancel" or "pause" to stop pending actions. Input already sent to Windows may finish.

**Only you can approve actions.** The initial app selection, navigation, scrolling and unmodified F11 can run automatically. Some apps use F11 for other purposes. Clicks, drags, typing and shortcuts flagged for review require F8 in a separate notice. Esc cancels. The notice expires after 20 seconds. The planner cannot issue F8, including in a key combination. OpenDive blocks a proposed approval key and gives the planner one retry.

This Windows build supports the Freefall input commands listed above and uses fresh images between action batches. It does not implement continuous video, the full Freefall UI, drawing tools or all accessibility commands.

## Checks

Run `.\test-voice.ps1` with Chrome installed. It checks synthesized speech, Chrome focus, the Cua cursor, keyboard input, window targeting, resizing, and rejection of a simulated F8 proposal. The default tests run locally.

Set `$env:OPENDIVE_TEST_ACP=1` and run `.\test-routing.ps1` to test the signed-in model with synthetic window metadata and an image. This uses subscription quota. The test only allows the expected key in its disposable target window.
