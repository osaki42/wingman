"""Local Wingman latency report. All durations are milliseconds."""
import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median

INPUTS = {"click", "type", "key", "open", "scroll", "drag"}
TOOLS = {"screen_tool", "action_tool", "command_tool", "other_tool", "live_call"}
END = {"empty", "stt_missing", "ignored", "approval_answer", "control", "done",
       "failed", "aborted", "stop", "superseded"}


def report(lines):
    requests = defaultdict(list)
    for line in lines:
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue  # A live writer may be mid-record.
        if event["request"]:
            requests[event["request"]].append(event)
    times = []
    yield "Milliseconds from release for hold-to-talk, from capture end for hands-free."
    yield " #   source      route   STT   tool   screen   input          voice    end   result"
    for key, events in sorted(requests.items()):
        first = {}
        spans = defaultdict(int)
        starts = {}
        outcome = "pending"
        end = None
        for rec in events:
            name, ms = rec["event"], rec["ms"]
            first.setdefault(name, ms)
            if name in INPUTS and "input" not in first:
                first["input"], first["kind"] = ms, name
            if name in TOOLS:
                first.setdefault("tool", ms)
            if name in END:
                outcome, end = name, ms
            for span in ("screen", "approval"):
                if name == span + "_start":
                    starts[span] = ms
                if name in (span + "_done", span + "_end", span + "_failed") and span in starts:
                    spans[span] += ms - starts.pop(span)
        origin = "release" if "release" in first else "hands-free" if "hands_free" in first else "direct"
        route = "live" if "live_start" in first else "quick+pi" if "quick_start" in first and "pi_submit" in first else "quick" if "quick_start" in first else "pi" if "pi_submit" in first else "-"
        if "correction" in first:
            route = "steer"
        stt = first["stt_done"] - first["stt_start"] if "stt_done" in first and "stt_start" in first else "-"
        action = f"{first['input']} {first['kind']}" if "input" in first else "-"
        if origin == "release" and "input" in first and route != "steer":
            times.append(first["input"])
        if outcome == "done" and ("tool_failed" in first or "step_failed" in first):
            outcome = "ended with errors"
        if "approval" in spans:
            outcome += f" (approval {spans['approval']} ms)"
        if outcome == "empty":
            details = {r["event"]: r["value"] for r in events}
            outcome += f" (clip {details.get('clip_ms','-')} ms, peak {details.get('peak_permille','-')}/1000)"
        yield (f"{key:>2}   {origin:<10} {route:<6} {stt:>5} {first.get('tool','-'):>6} "
               f"{spans.get('screen','-'):>8}   {action:<12} {first.get('audio_queued','-'):>6} "
               f"{end if end is not None else '-':>6}   {outcome}")
    if not requests:
        yield "Waiting for the first request."
    if times:
        yield (f"Release to first desktop input attempt (n={len(times)}): "
               f"median {median(times):g} ms, p95 {sorted(times)[ceil(.95 * len(times)) - 1]} ms")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous", action="store_true")
    args = parser.parse_args()
    file = "timing.prev.jsonl" if args.previous else "timing.jsonl"
    path = Path.home() / "Library/Logs/Wingman" / file
    if not path.is_file():
        raise SystemExit("No timing log for this session yet.")
    with path.open() as stream:
        print(*report(stream), sep="\n")
