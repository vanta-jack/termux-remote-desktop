"""Summarize receiver counters per WebRTC connection and continuous audio route."""

import argparse
import json
import os
import statistics
import sys
from collections import defaultdict
from itertools import groupby
from pathlib import Path


def connections(path):
    sessions = defaultdict(list)
    with path.open() as stream:
        for line_number, line in enumerate(stream, 1):
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                print(
                    f"Skipped incomplete record on line {line_number}", file=sys.stderr
                )
                continue
            if entry["source"] == "receiver":
                data = entry["data"]
                sessions[data["run"], data["seq"]].append(data)
    for events in sessions.values():
        yield sorted(events, key=lambda event: event["ms"])


def summarize(samples):
    seconds = (samples[-1]["ms"] - samples[0]["ms"]) / 1000
    if not seconds:
        return "waiting for a second sample"
    result = [f"{seconds:.1f}s"]
    for key in ("decoded", "presented", "dropped", "lost", "audioPackets", "audioLost"):
        if key not in samples[0] or key not in samples[-1]:
            continue
        count = samples[-1][key] - samples[0][key]
        if key in ("decoded", "presented"):
            result.append(f"{key}={count / seconds:.1f}fps")
        else:
            result.append(f"{key}={count}")
    for key in ("inputRttMs", "receiveToDisplayMs", "audioJitterMs"):
        values = [s[key] for s in samples if key in s]
        if values:
            result.append(f"{key}={statistics.median(values):.1f}")
    playing = [s["audioPlaying"] for s in samples if "audioPlaying" in s]
    if playing:
        result.append(f"audioPlaying={sum(playing)}/{len(playing)}")
    return "  ".join(result)


def report(path):
    for index, events in enumerate(connections(path), 1):
        first = next((e for e in events if e["event"] == "firstFrame"), None)
        print(f"Connection {index}", end="  ")
        if first:
            print(f"{first['width']}x{first['height']}  firstFrame={first['ms']}ms")
        else:
            print(f"last event={events[-1]['event']}")
        samples = (e for e in events if e["event"] == "sample" and e.get("width"))
        for output, group in groupby(
            samples, key=lambda s: s.get("audioOutput", "video")
        ):
            print(f"  {output:<11} {summarize(list(group))}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    state = Path(os.environ.get("TRD_STATE", "~/.local/state/trd")).expanduser()
    parser.add_argument(
        "path", type=Path, nargs="?", default=state / "performance.ndjson"
    )
    try:
        report(parser.parse_args().path)
    except OSError as error:
        parser.error(str(error))
