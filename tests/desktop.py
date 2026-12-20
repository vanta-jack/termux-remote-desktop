"""Start an isolated Termux desktop, exercise both receivers and check cleanup."""

import argparse
import os
import platform
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MONITOR = ROOT / "build" / platform.machine() / "trd-monitor"


def check(display, state, seconds):
    config = state / "test.toml"
    config.write_text(
        f"""[desktop]
display = {display}
width = 1024
height = 768
fps = 60
bitrate_kbps = 4800
display_test = true

[access]
mode = "loopback"
"""
    )
    env = os.environ | {
        "TRD_STATE": str(state),
        "TRD_CONFIG": str(config),
        "DISPLAY": f":{display}",
        "XAUTHORITY": str(state / "Xauthority"),
        "PULSE_SERVER": f"unix:{state}/pulse/native",
    }

    def command(*args):
        return subprocess.check_output(args, env=env, text=True, timeout=150).strip()

    def trd(action):
        result = command(ROOT / "bin/trd", action)
        print(result, flush=True)
        return result

    def active():
        return (state / "watching").exists() or command(
            "pactl", "list", "short", "source-outputs"
        )

    trd("doctor")
    try:
        trd("start")
        if not trd("status").startswith(f"Running :{display} "):
            raise RuntimeError("Wrong display")
        command("xdotool", "search", "--onlyvisible", "--name", "^Display test$")
        command("xdotool", "search", "--onlyvisible", "--class", "Mousepad")
        if "desktop.monitor" not in command("pactl", "list", "short", "sources"):
            raise RuntimeError("Missing desktop audio monitor")
        for options in ([], ["--audio"]):
            subprocess.run(
                [MONITOR, str(seconds), *options],
                cwd=state,
                env=env,
                stdout=subprocess.DEVNULL,
                timeout=seconds + 30,
                check=True,
            )
            deadline = time.monotonic() + 6
            while active():
                if time.monotonic() > deadline:
                    raise RuntimeError("Viewer or audio capture still active")
                time.sleep(0.1)
        if "module-loopback" in command("pactl", "list", "short", "modules"):
            raise RuntimeError("Unexpected phone loopback")
    finally:
        trd("stop")
    for name in ("viewer.sock", "pulse/native", "ready", "Xauthority"):
        if (state / name).exists():
            raise RuntimeError(f"Session left {name} behind")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--display", type=int, default=84)
    parser.add_argument("--seconds", type=int, default=12, help="Duration per receiver")
    args = parser.parse_args()
    if not MONITOR.is_file():
        parser.error("Build and copy trd-monitor with the --loopback option first")
    with tempfile.TemporaryDirectory(dir=Path.home(), prefix=".trd-test-") as folder:
        check(args.display, Path(folder), args.seconds)
