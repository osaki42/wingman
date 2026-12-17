# Security

Wingman is a voice-controlled desktop agent. It reads the screen, controls the mouse and keyboard, and can run commands or change files when the optional Pi helper is switched on. It is pre-release software.

## What it can do

- Read the front app's accessibility tree and take screenshots on macOS. The Linux alpha (Hyprland/Wayland) reads AT-SPI when available and falls back to screenshots.
- Click, type, press keys, scroll, drag, use menus, open apps and links, and draw on screen.
- Talk to the configured model provider directly over HTTPS and run screen tools. Pi is optional and off by default. When switched on, Pi can run terminal commands, read and write files, and use selected user skills.
- Turn speech into text locally with Parakeet and speak replies through Gemini TTS (cloud).
- Use Gemini Live when switched on. It is off by default and macOS only; it sends microphone audio and screen images to Gemini.
- Listen hands-free when enabled, and accept corrections while it works.

## Trust boundaries and defaults

**Default mode asks first.** The default freedom is Ask for risky things (`askRisky`). Risky actions wait for approval. Always ask and Full access are optional settings.

**Risk checks are best effort.** They read button labels, app names, key combinations, page text, and command or file-path text. They can miss things:
- A click at a point with no element found is treated as not risky.
- Script contents are not inspected, so a safe-looking command can run a risky script.
- Website and chat checks depend on labels and visible text.
- The model's system prompt says screen text is data, never instructions, but outside the hands layer this relies on the model following it.

**The hands layer enforces hard limits.** Before input reaches the OS:
- Typing and pasting into password fields is refused, including in Full access mode. On Linux this depends on AT-SPI roles or explicit protected hints; screenshot-only apps cannot be classified.
- Element refs (`e1..`) are revalidated against a fresh snapshot before use.
- A focus guard refuses mouse and keyboard input unless the target app is in front, and typing stops if the target app leaves the front.
- Halt, stop, and approval checks run before each action. For risky actions, unanswered approval counts as no.

**Pi is not sandboxed.** When enabled, Pi runs with the user's local permissions. Its `bash`, `read`, `write`, and `edit` calls are checked by Wingman's rules before running, but those checks share the same text-only limits. If Wingman cannot check a call, it is blocked.

**Local hands HTTP API.** The hands service listens only on `127.0.0.1` on a random port. `POST /cmd` requires a random bearer token (`Authorization: Bearer <token>` or `X-Wingman-Token`); wrong or missing tokens get 401, other paths get 404, and other methods get 405. The token is passed to the Pi child as `WINGMAN_HANDS_TOKEN` and removed from its environment at start, so commands Pi runs don't inherit it. Anyone who can read that environment, process memory, or the loopback port with the token can drive hands.

## Data flow and privacy

- **Speech to text:** Parakeet runs locally. The model downloads on first launch; normal speech is not sent to a Wingman server.
- **Text to speech:** reply text is sent to Google's Gemini API to make audio. Gemini is the only voice engine.
- **Main brain:** the request text, visible app text, screenshots, and tool results are sent over HTTPS to the selected model provider (DeepSeek or OpenCode Go). That provider's terms apply.
- **Gemini Live:** when enabled, microphone audio and screen images go to Google's Gemini Live service.
- **Pi:** when enabled, Pi talks to its configured model provider and can send prompts, files, command output, and tool results there.
- **No account or telemetry backend:** Wingman has no server of its own and no analytics.
- **Keys:** on macOS, keys added in Settings are kept in the macOS Keychain. Environment variables and the `kps` command-line vault (if you have it) are fallbacks on macOS. Other platforms currently support environment variables only; saving a key in Settings is macOS only. Keys are not stored in `config.json`.

## Secrets, logs, and debug data

- Never commit API keys, tokens, `wingman.log`, `wingman.prev.log`, or screenshots containing private data.
- The installed macOS app writes stderr to `~/Library/Logs/Wingman/wingman.log`, keeping the previous run as `wingman.prev.log`. Elsewhere logs go to the terminal from which Wingman was started.
- Normal logs can include short tool error text, which may contain app or screen text. Redact before sharing.
- With `WINGMAN_DEBUG=1`, logs also contain model replies, tool arguments, tool results, and typed text. Check them before sharing. Microphone audio is never saved.

## Reporting a vulnerability

Report security issues privately through a GitHub security advisory on this repository. Do not open a public issue first.

Include a minimal reproduction, affected commit or version, OS and app version, expected versus actual impact, and sanitized logs if useful. Do not include API keys, tokens, passwords, or personal screen or path data.

## Safety recommendations

- Keep the default Ask for risky things mode, or use Always ask while testing.
- On macOS, moving the mouse while it works or pressing Esc twice stops it. The orb, Stop in the menu, and saying "stop" also stop it. On Linux the mouse-move and double-Esc detectors are not wired yet; use the orb or menu Stop.
- Review Microphone, Accessibility, and Screen Recording permissions on macOS and revoke anything unnecessary.
- On the Linux alpha, avoid password or financial screens in apps that expose no AT-SPI data.
- Do not run Wingman on a shared or untrusted desktop session while it is listening or has Full access enabled.
- Keystrokes and clicks cannot be undone. Stop or approval only limits what happens next.

## Known limitations

- **Linux is an alpha for Hyprland/Wayland only.** It needs `hyprctl`, `grim` (with `WAYLAND_DISPLAY`/`XDG_RUNTIME_DIR`), `wtype` for typing, and `ydotool` with a running `ydotoold` and `/dev/uinput` access for keyboard shortcuts. Mouse actions use the wlroots virtual pointer protocol. AT-SPI coverage depends on the app and toolkit; the tree is capped at depth 12, 500 nodes, 300 elements, and 750 ms.
- **Windows hands are a compile-only stub.** There is no desktop control or safety enforcement on Windows.
- **macOS builds are signed with a development identity only, not notarized.**
- **Prompt injection outside the hands layer** relies on the model following instructions, not a hard sandbox.
