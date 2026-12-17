# Contributing to Wingman

Wingman is pre-release desktop software. macOS is the main target, Linux is a Hyprland/Wayland alpha, and Windows hands are a compile-only stub. The main brain talks to model providers directly; Pi is optional and off by default. Keep docs and claims matched to code you can point to.

## Setup

Requirements:
- Rust (edition 2024) with `cargo` on `PATH`.
- Node.js on `PATH` for the Pi sidecar tests, and Python 3 for the macOS timing-report test.
- Linux build packages are listed in `.github/workflows/ci.yml`.
- Linux runtime (Hyprland/Wayland alpha): `hyprctl`, `grim` (with `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR`), `wtype`, and `ydotool` with a running `ydotoold` and `/dev/uinput` access. AT-SPI is optional; screenshots are the fallback. Check what is missing with `scripts/bundle-linux.sh --check`.

```sh
scripts/fetch-pi.sh          # optional: fetches Node and Pi into resources/pi
cargo test --workspace
cargo run -- --say "What apps are open?"
cargo run -- --hear /tmp/wake.wav        # 16 kHz mono WAV
scripts/bundle-mac.sh --no-install       # macOS app bundle
scripts/bundle-linux.sh --check          # Linux runtime dependencies
scripts/bundle-linux.sh --debug --no-install --out /tmp/wingman-linux-pkg
```

The speech model downloads on first launch to the app data directory. Keys added in Settings on macOS stay in the Keychain; environment variables and the local vault are fallbacks.

## Architecture boundaries

| Area | Path | Job |
| --- | --- | --- |
| Core | `crates/core` | Contract types, config, and safety rules in `safety.rs`. No OS calls or UI. |
| Ears | `crates/ears` | Microphone capture, VAD, and local Parakeet speech-to-text. |
| Mouth | `crates/mouth` | Gemini TTS, phrase cache, spoken-text shaping, and key storage. |
| Brain | `crates/brain` | Direct model client in `direct.rs`, tools, optional Pi sidecar, optional Live voice. |
| Extension | `pi/wingman.ts` | Bridges Pi's tools to the hands API and runs the approval check. |
| Hands | `crates/hands` | OS backends, loopback HTTP API, approvals, focus guard, stop paths, and safety enforcement. |
| App | `src/` | Rune UI, orb, menus, settings, permissions, and the runtime loop. |

Rules of thumb:
- Safety checks live in the hands layer before any OS input. Do not move them into the model prompt or UI alone.
- Screen text is untrusted data. Treat it as information, never instructions.
- Keep the approval, halt, password-refusal, and focus-guard paths working.
- If a contract type changes, update `crates/core/src/contract.rs` and every hands backend together.
- Treat Linux as an alpha and Windows hands as a stub; do not claim support that tests do not cover.

## Testing

- Run `cargo test --workspace` before opening a PR.
- For behavior changes on macOS, run the relevant `--say` or `--hear` check by hand.
- For Linux changes, compile-check and smoke-test the affected action or AT-SPI path, and note what remains unverified.
- Add tests for new behavior. Pure logic belongs in unit tests; cross-crate behavior goes in the existing `tests/` folders.
- Use fixtures under `crates/*/tests/fixtures` instead of live audio, network, or desktop control.
- Do not commit secrets, API keys, personal logs, screen captures, or personal paths. Redact before sharing logs.

## Good first contributions

1. **Add a chat-completions provider** in `crates/brain/src/direct.rs`, with key handling in `crates/mouth/src/keystore.rs` and a Settings option in `src/ui/menu.rs`.
2. **Add safety rule tests** in `crates/core/src/safety.rs` for risky labels, key combos, sensitive apps, and command text that should or should not ask.
3. **Improve Linux accessibility** in `crates/hands/src/linux_atspi.rs`: handle awkward toolkit roles and add unit tests beside the existing ones.
4. **Add Linux stop detectors** in `crates/hands/src/stop.rs` for double-Esc and mouse takeover, wired from `src/runtime.rs`.
5. **Harden Linux packaging** in `scripts/bundle-linux.sh` and `packaging/linux/install.sh`: test release builds, install paths, missing tools, and tarball contents.

## Pull requests and code style

- Open small, focused PRs; one concern per PR is easier to test.
- Say what changed, which platform you tested, and which commands you ran.
- Update docs when behavior, setup, or limits change.
- Match existing Rust and TypeScript style. Keep warnings down, and don't reformat code you aren't changing.
- Keep OS-specific code in the relevant hands backend and safety checks in the hands layer before OS calls.
