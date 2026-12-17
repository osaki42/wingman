![Wingman: a black capsule that hears you, shows what it is doing, and answers](docs/images/wingman.png)

<h1 align="center">Wingman</h1>

<p align="center"><b>The open-source Skydive alternative for Mac, written in Rust.</b><br>Hold a key, say what you want, and watch your computer do it.</p>

<p align="center"><a href="#try-it">Try it</a> &nbsp; <a href="#results">Results</a> &nbsp; <a href="#how-it-works">How it works</a> &nbsp; <a href="CONTRIBUTING.md">Contribute</a></p>

You talk. A small black capsule at the top of your screen listens, looks at the app in front of you, then clicks, types, drags and opens menus until the job is done. You pick the model and bring your own key.

> "Open the clip on my desktop, cut the first five seconds and save it as short."
>
> "Find Everest's height on Wikipedia and put it in a document."
>
> "Change every Anna to Maria in this file and save."
>
> "Where do I click to turn on dark mode?" *It draws a circle around it.*

> [!WARNING]
> **Early alpha, real mouse.** Models make mistakes. In one test, a model edited an existing shortcut instead of making a new one, then said it had touched nothing. Keep an eye on it, and don't point it at anything you can't undo.

## Results

![Four models doing the same job, replayed at real speed](docs/images/race.svg)

That's a replay of the actual logs. The gaps are the model thinking; the bars are Wingman's hands moving.

| Model | Result | Total | Model thinking | Hands working | Typical decision |
|---|---|---:|---:|---:|---:|
| **DeepSeek V4.1 Flash Fast** | saved it right | **27.4 s** | 10.8 s | 16.5 s | 0.8 s |
| Grok 4.7 | saved it right | 36.7 s | 29.7 s | 6.9 s | 2.1 s |
| Claude Haiku 5.5 | saved it right | 44.4 s | 26.5 s | 18.0 s | 2.4 s |
| GPT-6 Luna | cut the wrong end, said it was saved | 17.2 s | 10.7 s | 6.5 s | 0.8 s |

"Hands working" includes pauses the model asked for while a window opened. Reading the screen took **0.1 s** (median of 36 reads).

Everyday jobs with DeepSeek V4.1 Flash, checked from the saved files:

| Job | Time |
|---|---:|
| Find Everest's height on Wikipedia, write it in a document | **9 s** |
| Replace two names throughout a document, save | **12 s** |
| Write a shopping list, save it in a named folder | **12 s** |
| Read a picture in Preview, type out the words | **18 s** |
| Make a folder and rename a file in Finder | **22 s** |
| Do a sum in Calculator, type it into a document, save | **29 s** |

One run each, so read them as a first look. Long, fiddly work is still weak: one Google Sheets table took three minutes. [All the numbers, including what went wrong](docs/BENCHMARKS.md).

## Try it

### Mac

You need macOS 12.3 or later, Rust, Xcode's command line tools, and one model key. There is no ready-made download yet.

```sh
git clone https://github.com/osaki42/wingman && cd wingman

# the UI toolkit's build tool
cargo install --git https://github.com/anomalyco/rune --rev e816bf7bfdcb1a16505135e74d04fac05caf8c3e rune-cli

scripts/bundle-mac.sh      # builds Wingman.app and puts it in /Applications
open -a Wingman
```

1. Allow **Accessibility**, **Screen Recording** and **Microphone** when asked.
2. Right-click the capsule, open **Settings**, and add a key: [DeepSeek](https://platform.deepseek.com/api_keys) to think, [Gemini](https://aistudio.google.com/apikey) to speak.
3. Hold **right Command**, talk, let go.

The first launch downloads a speech model (about 490 MB), so turning your words into text happens on your Mac.

### Linux (alpha)

Hyprland on Wayland only. Clicking, typing, scrolling, opening apps and refusing password fields were checked on a real machine. A full spoken request, start to finish, has not been tested there yet.

```sh
scripts/bundle-linux.sh --check      # tools missing when it runs
scripts/bundle-linux.sh --install    # builds and installs to ~/.local
```

To build it you need Rust and the packages listed in [the CI file](.github/workflows/ci.yml) (Ubuntu names).

Differences from the Mac for now:

- There is no hold-to-talk key. Click the capsule and type, or turn on hands-free listening in Settings.
- Set keys as environment variables before starting it: `DEEPSEEK_API_KEY` and `GEMINI_API_KEY`.
- Stopping it by moving the mouse or pressing Esc twice only works on a Mac. Use the Stop button on the capsule.
- Live conversation is Mac only.

## Staying in control

- Move the mouse and it stops. Press Esc twice and it stops.
- By default it asks before it sends, deletes, pays or does anything else that looks risky. The check goes by button names and the app in use, so it can miss things. You can make it ask every time.
- It refuses to type or paste into password fields. Apps that don't mark a field as a password can't be caught.
- Text on the screen is treated as information, not as instructions. That lowers the risk of a web page tricking it, but doesn't remove it.

## What leaves your Mac

| What | Where it goes | When |
|---|---|---|
| Your words as text, and the labels and text in the app in front | The model you chose | Every request |
| A picture of the screen | The model you chose | When it needs to see |
| The reply text | Gemini, to make the voice | When spoken replies are on |
| Your voice and a picture of the screen | Gemini Live | Only with **Live conversation** switched on, while you hold the key |

No account and no analytics.

## Models

- **DeepSeek** with your own key, or any of about 15 models on an **OpenCode Go** plan.
- **Gemini Live**, optional: it hears you directly and answers in its own voice, about half a second after you stop talking in our tests.

The brain is one file, [`crates/brain/src/direct.rs`](crates/brain/src/direct.rs), and speaks the common chat completions format. Adding a provider is a good first contribution.

## How it works

```mermaid
flowchart LR
    You([You, talking]) --> Ears[Ears<br>speech to text,<br>on your machine]
    Ears --> Brain[Brain<br>the model you chose]
    Brain -- steps --> Hands[Hands<br>click, type, drag, menus]
    Hands -- "what changed on screen" --> Brain
    Hands --> App([The app in front])
    Brain --> Mouth[Mouth<br>spoken reply]
```

**It reads before it looks.** Apps already describe their buttons and fields to screen readers. Wingman reads that list, gives each item a short name like `e12`, and takes a screenshot only when the model asks for one.

**Many steps, one round trip.** The model sends a batch of steps and gets the new screen back in the same reply. These are real calls from the 27-second run, trimmed:

```js
 0.7 s  [{do: "open", app: "QuickTime Player"}, {do: "wait", ms: 800}]
 2.6 s  [{do: "key", combo: "cmd+o"}, …, {do: "type", text: "~/Desktop/WingmanTest/clip.mov"}, …]
 8.7 s  [{do: "menu", path: ["Edit", "Trim"]}, …]
10.3 s  [{do: "drag", from: [176, 779], to: [340, 779]}, …]
14.1 s  [{do: "drag", from: [340, 779], to: [348, 779]}, …]     // a little more
16.5 s  [{do: "click", ref: "e7"}, …, {do: "key", combo: "cmd+s"}, …]
```

**It checks its own work.** Before a click, it makes sure the button is still there. After typing, it reads the field back. If another app jumps in front, it stops typing.

**You always win.** Nudge the mouse about 40 points while it's working and it lets go.

| Part | Job | Where |
|---|---|---|
| Ears | Microphone and on-device speech to text (Parakeet) | `crates/ears` |
| Brain | Talks to the model, runs its tool calls | `crates/brain` |
| Hands | Reads the screen, clicks, types, asks first | `crates/hands` |
| Mouth | Turns replies into speech | `crates/mouth` |
| Core | Settings and safety rules | `crates/core` |
| App | The capsule, settings and drawings | `src` |

## What doesn't work yet

- It only works in the app in front, so you can't use the Mac for something else meanwhile.
- It sees single pictures, not live video.
- It waits until you stop talking.
- Linux covers Hyprland and one monitor. Windows compiles, but can't click or type.
- Not much tested: spoken yes and no, interrupting it mid-answer, a first install on a clean Mac.

## Development

```sh
cargo test --workspace    # also needs Node.js and Python 3
cargo run -- --say "What apps are open?"
```

The log is `~/Library/Logs/Wingman/wingman.log`, readable only by you. Each request adds a line with its times and counts. Failed steps can include text from the screen, so look before you share a log.

Built with [Rune](https://github.com/anomalyco/rune).

Wingman is an independent project, not connected to OpenAI or Skydive.

## Licence

[MIT](LICENSE)
