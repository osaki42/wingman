# Results

Measured on 17 Dec 2026 on one Apple silicon MacBook, through the signed app, controlling real apps.
**One run per row unless it says otherwise.** They show what Wingman can do, not how often it manages it.

## Trimming a video

> In QuickTime Player, open clip.mov, cut off the first 5 seconds, and save it as short.mov. Leave clip.mov as it is.

Checked from the saved file: its length, its first frame, and that the original is unchanged. What the model said didn't count.

| Model | Result | Time | Tool calls (failed) |
|---|---|---:|---:|
| DeepSeek V4.1 Flash Fast | pass | 27 s | 10 (0) |
| Grok 4.7 | pass | 37 s | 12 (0) |
| Claude Haiku 5.5 | pass | 44 s | 9 (1) |
| GPT-6 Luna | **fail**: cut the end instead of the start, then said it was saved | 17 s | 10 (2) |

Where the time went, from the app's own timing log:

| Model | Model thinking | Hands working | Typical decision |
|---|---:|---:|---:|
| DeepSeek V4.1 Flash Fast | 10.8 s | 16.5 s | 0.8 s |
| Grok 4.7 | 29.7 s | 6.9 s | 2.1 s |
| Claude Haiku 5.5 | 26.5 s | 18.0 s | 2.4 s |
| GPT-6 Luna | 10.7 s | 6.5 s | 0.8 s |

"Hands working" includes pauses the model asked for. A typical decision is the median wait for the model before each tool call. Reading the screen took 0.1 s (median of 36 reads, 0.7 s at worst).

Four more models were started, but the runs were interrupted or began with windows left over from the one before, so they aren't counted.
To try it yourself, use a 30-second clip whose first 5 seconds are a solid colour, then check that the colour is gone and 25 seconds are left.

## Everyday tasks

DeepSeek V4.1 Flash. The saved files and folders were checked afterwards. All six also passed in an earlier full run.

| Task | Time |
|---|---:|
| Work out a sum in Calculator, type it into a document, save | 29 s |
| Replace two names throughout a document, save | 12 s |
| Find Everest's height on Wikipedia, write it in a document | 9 s |
| Make a folder and rename a file in Finder | 22 s |
| Read a picture in Preview and type out the words | 18 s |
| Write a shopping list and save it in a named folder | 12 s |

## Live conversation

Gemini Live 1, computer-made speech and a pretend screen: the voice started 0.5 s after the end of a simple question.
Not yet measured on real tasks.

## What went wrong

- **Google Sheets:** one request took 179 s and 37 rounds. A second gave up after 139 s. Wingman now tells the model to fill a table in one go; that hasn't been timed on a real sheet.
- **Shortcuts:** asked for a new shortcut, a model edited and renamed an existing one, then said it had touched nothing.
- **Its own Stop button:** the capsule covered the spot Wingman wanted to click, so it stopped itself. Its own clicks now pass through the capsule.

## Compared with Skydive

We haven't run Skydive, so there is no comparison here. OpenAI reports about 2 minutes per task on OSWorld 2.1, whose tasks are far longer than these.
