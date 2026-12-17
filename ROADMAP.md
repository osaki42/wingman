# Roadmap

What works now, what is next, and what comes later. For measured results, see [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Now

- **Main brain works on its own.** It talks directly to DeepSeek or OpenCode Go over the chat-completions format in `crates/brain/src/direct.rs`. Pi is optional and off by default.
- **Desktop control on macOS.** Reads the accessibility tree and screenshots, then clicks, types, presses keys, scrolls, drags, uses menus, opens apps and links, and draws on screen.
- **Safety defaults.** Ask for risky things (`askRisky`) is the default. Always ask and Full access are choices. Checks read labels, app names, key combos, and command/path text, so they can miss things.
- **Keys in Settings.** On macOS, keys added in Settings stay in the Keychain. Environment variables and the local vault are fallbacks.
- **Stopping.** On macOS, moving the mouse while it works or pressing Esc twice stops it. The orb, menu Stop, and saying "stop" also work.
- **Linux alpha.** Hyprland/Wayland only: AT-SPI accessibility when available, screenshot fallback, and core actions through `hyprctl`, `grim`, `wtype`, and `ydotool`. The mouse-move and double-Esc stop detectors are not wired on Linux yet.
- **Voice.** Parakeet speech-to-text runs locally. Gemini TTS speaks replies. Gemini Live is optional, off by default, and macOS only.
- **Licence.** MIT.

## Next

- **macOS release readiness:** test a clean install on a fresh account, finish Developer ID signing and notarization, and verify permission, key, and speech-model setup flows.
- **Linux alpha:** test a full spoken request end to end, verify the release package and install paths, add the Linux stop detectors, broaden AT-SPI app coverage, and check multi-monitor behaviour.
- **Windows:** replace the compile-only hands stub with UI Automation, input injection, and screen capture, then test the app shell.
- **Safety:** add prompt-injection, risky-action, focus-change, and stop-path tests and document the remaining gaps.
- **Docs:** keep setup steps, platform support, and limitations matched to the code.

## Later

- **Streaming perception and faster turns:** continuous screen context, earlier first actions, and smoother interruption.
- **More providers and local models:** additional direct model adapters and local/offline speech and model options.
- **Broader desktop support:** Linux desktops beyond Hyprland/Wayland and broader control coverage.
- **Larger benchmark set:** more apps and longer tasks, with repeatable scripts and published failures.
