"""Own one private X11 desktop independently of a viewer or SSH session."""

import argparse
import fcntl
import ipaddress
import json
import os
import platform
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time
import tomllib
from contextlib import ExitStack
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONFIG = (
    Path(os.getenv("TRD_CONFIG", "~/.config/trd/desktop.toml")).expanduser().resolve()
)
STATE = Path(os.getenv("TRD_STATE", "~/.local/state/trd")).expanduser().resolve()
STREAMER = ROOT / "build" / platform.machine() / "trd-streamer"
VIEWER = STATE / "viewer.sock"
READY = STATE / "ready"
STOP = STATE / "stop"
WATCHING = STATE / "watching"
AUTH = STATE / "Xauthority"
PULSE = STATE / "pulse"
AUDIO_TOOLS = ("pulseaudio", "pactl", "parec", "pacat")


def number(table, key, low, high):
    value = table.get(key)
    if type(value) is not int or not low <= value <= high:
        raise ValueError(f"{key} must be an integer from {low} to {high}")
    return value


def settings():
    with CONFIG.open("rb") as config:
        data = tomllib.load(config)
    desktop = data["desktop"]
    number(desktop, "display", 1, 999)
    width = number(desktop, "width", 1024, 1920)
    height = number(desktop, "height", 768, 1080)
    blocks = ((width + 15) // 16) * ((height + 15) // 16)
    if width % 2 or height % 2 or blocks > 3600:
        raise ValueError(
            "Use even dimensions up to 3600 H.264 macroblocks, e.g. 1024x768"
        )
    number(desktop, "fps", 30, 60)
    number(desktop, "bitrate_kbps", 200, 10000)
    if type(desktop.get("display_test")) is not bool:
        raise ValueError("display_test must be a boolean")
    access = data["access"]
    if access["mode"] == "tailscale":
        number(access, "https_port", 1, 65535)
        login = access["viewer_login"]
        if (
            not isinstance(login, str)
            or not login
            or not login.isprintable()
            or login.strip() != login
        ):
            raise ValueError(f"Set access.viewer_login in {CONFIG}")
    elif access["mode"] != "loopback":
        raise ValueError("access.mode must be tailscale or loopback")
    return desktop, access, data.get("browser", {})


def tailscale_status(*args):
    output = subprocess.check_output(
        ["tailscale", *args, "status", "--json"], timeout=10
    )
    return json.loads(output) or {}


def check_port(port, expected=None):
    config = tailscale_status("serve")
    for group in [config, *(config.get("Foreground") or {}).values()]:
        if str(port) not in (group.get("TCP") or {}):
            continue
        if expected is None:
            raise RuntimeError(f"Tailscale Serve port {port} is already in use")
        handler = (
            (group.get("Web") or {}).get(expected, {}).get("Handlers", {}).get("/", {})
        )
        if handler.get("Proxy") == f"unix:{VIEWER}":
            return True
    return False


def network(access):
    if access["mode"] == "loopback":
        return {
            "VIEWER_LOGIN": "trd-loopback",
            "VIEWER_ORIGIN": "https://localhost",
            "TAILNET_IPV4": "127.0.0.1",
        }
    status = tailscale_status()
    if status.get("BackendState") != "Running":
        raise RuntimeError("Start the Termux Tailscale daemon and sign in")
    node = status["Self"]
    hostname = node["DNSName"].rstrip(".")
    ipv4 = next(
        (ip for ip in node["TailscaleIPs"] if ipaddress.ip_address(ip).version == 4),
        None,
    )
    if not hostname or not ipv4:
        raise RuntimeError("Tailscale DNS name and IPv4 address required")
    port = access["https_port"]
    check_port(port)
    origin = f"https://{hostname}" if port == 443 else f"https://{hostname}:{port}"
    env = {
        "TAILNET_IPV4": ipv4,
        "VIEWER_LOGIN": access["viewer_login"],
        "VIEWER_ORIGIN": origin,
    }
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        try:
            interface = fcntl.ioctl(
                sock.fileno(), 0x8915, struct.pack("256s", b"wlan0")
            )
            env["WLAN_ADDR"] = socket.inet_ntoa(interface[20:24])
        except OSError:
            pass
    return env


def environment(desktop, browser):
    prefix = Path(os.environ["PREFIX"])
    xfce = Path(os.getenv("TRD_XFCE", prefix))
    xkb = Path(os.getenv("TRD_XKB", prefix / "share/xkeyboard-config-2"))
    required = [
        "bash",
        "Xvfb",
        "xkbcomp",
        "xprop",
        "xdotool",
        "dbus-daemon",
        "xfwm4",
        "xfce4-panel",
        "xfdesktop",
        "thunar",
        "xfce4-terminal",
        "mousepad",
        "timeout",
    ]
    missing = [program for program in required if not shutil.which(program)]
    for path in [STREAMER, xfce / "lib/xfce4/xfconf/xfconfd", xkb / "rules"]:
        if not os.access(path, os.X_OK):
            missing.append(str(path))
    if missing:
        raise RuntimeError("Missing desktop dependencies: " + ", ".join(missing))
    if desktop["display_test"]:
        subprocess.run(
            [sys.executable, "-c", "from PIL import Image, ImageFont"], check=True
        )
    if len(os.fsencode(VIEWER)) >= 108:
        raise ValueError("Set TRD_STATE to a shorter path for the Unix socket")
    keep = {
        "HOME",
        "USER",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "TZ",
        "PATH",
        "PREFIX",
        "TMPDIR",
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "TERM",
        "EXTERNAL_STORAGE",
    }
    env = {k: v for k, v in os.environ.items() if k in keep or k.startswith("ANDROID_")}
    env.update(
        DISPLAY=f":{desktop['display']}",
        XAUTHORITY=str(AUTH),
        TRD_ROOT=str(ROOT),
        TRD_STATE=str(STATE),
        TRD_XFCE=str(xfce),
        TRD_XKB=str(xkb),
        TRD_DISPLAY_TEST=str(int(desktop["display_test"])),
        TRD_CHROMIUM=os.getenv("TRD_CHROMIUM", str(prefix / "lib/chromium/chrome")),
        PULSE_RUNTIME_PATH=str(PULSE),
        PULSE_STATE_PATH=str(PULSE / "state"),
        PULSE_SERVER=f"unix:{PULSE}/native",
        PULSE_SINK="desktop",
    )
    if "uproot" in browser or "chrome_rootfs" in browser:
        runtime = Path(browser["uproot"]).expanduser()
        guest = Path(browser["chrome_rootfs"]).expanduser()
        for path in [runtime, guest / "opt/google/chrome/chrome"]:
            if not path.is_absolute() or not os.access(path, os.X_OK):
                raise ValueError(f"Expected an executable at {path}")
        env.update(TRD_UPROOT=str(runtime), TRD_CHROME_ROOTFS=str(guest))
    return env


def xauthority(display):
    # FamilyWild matches the same local display in Termux and in the Debian guest.
    with AUTH.open("wb") as out:
        out.write(struct.pack(">H", 65535))
        for field in (
            b"",
            str(display).encode(),
            b"MIT-MAGIC-COOKIE-1",
            secrets.token_bytes(16),
        ):
            out.write(struct.pack(">H", len(field)) + field)


def terminate(proc):
    # Children such as the panel and apps share their launcher's process group.
    try:
        os.killpg(proc.pid, signal.SIGTERM)
        proc.wait(timeout=3)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        pass
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()


def wait_until(test, seconds, message):
    deadline = time.monotonic() + seconds
    while not test():
        if time.monotonic() >= deadline:
            raise RuntimeError(message)
        time.sleep(0.1)


def audio_issue():
    if len(os.fsencode(PULSE / "native")) >= 108:
        return "Set TRD_STATE to a shorter path for the PulseAudio socket."
    if not all(shutil.which(tool) for tool in AUDIO_TOOLS):
        return "Run pkg install pulseaudio."
    return None


def start_audio(env, cleanup):
    # One private mix per desktop. Keep apps attached to the same sink when
    # the viewer switches routes. Only the streamer controls the loopback.
    if issue := audio_issue():
        print(f"Audio unavailable. {issue}", flush=True)
        return
    (PULSE / "state").mkdir(parents=True, exist_ok=True)
    native = PULSE / "native"
    native.unlink(missing_ok=True)
    cleanup.callback(native.unlink, missing_ok=True)
    home = STATE / "home"
    home.mkdir(exist_ok=True)
    audio_env = env | {"HOME": str(home)}
    audio_env.pop("DISPLAY", None)
    with (STATE / "audio.log").open("wb") as log:

        def control(*args):
            subprocess.run(
                ["pactl", *args],
                env=audio_env,
                stdout=log,
                stderr=log,
                check=True,
                timeout=4,
            )

        # Skip the system startup script. The Unix socket is inside a mode-700
        # directory and accepts the Termux UID, including the bound guest socket.
        proc = subprocess.Popen(
            [
                "pulseaudio",
                "-n",
                "--daemonize=no",
                "--exit-idle-time=-1",
                "--use-pid-file=no",
                "--disable-shm=yes",
                "--log-target=stderr",
                "--realtime=no",
                "--high-priority=no",
                "-L",
                # PulseAudio 17 caps the idle block at 50 ms with norewinds.
                # The default two-second block delays the first monitor read.
                "module-null-sink sink_name=desktop format=s16le rate=48000 channels=2 norewinds=true",
                "-L",
                "module-suspend-on-idle timeout=3",
                "-L",
                "module-native-protocol-unix auth-cookie-enabled=no",
            ],
            env=audio_env,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
        cleanup.callback(terminate, proc)
        wait_until(
            lambda: native.is_socket() or proc.poll() is not None,
            6,
            "Timed out starting PulseAudio",
        )
        if proc.poll() is not None:
            raise RuntimeError("PulseAudio exited")
        control("set-default-sink", "desktop")
        env["TRD_AUDIO"] = "client"
        for module in ("module-sles-sink", "module-aaudio-sink"):
            try:
                control(
                    "load-module", module, "sink_name=phone", "rate=48000", "latency=40"
                )
            except subprocess.CalledProcessError:
                continue
            env["TRD_AUDIO"] = "both"
            return
        print("Phone output unavailable. See audio.log.", flush=True)


def supervise():
    desktop, access, browser = settings()
    env = environment(desktop, browser)
    route = network(access)
    number = desktop["display"]
    tmp = Path(env["TMPDIR"])
    x_socket = tmp / f".X11-unix/X{number}"
    if x_socket.exists() or (tmp / f".X{number}-lock").exists():
        raise RuntimeError(f"Display :{number} is in use")
    children = {}

    def check():
        if STOP.exists():
            raise SystemExit(0)
        for name, proc in children.items():
            if proc.poll() is not None:
                raise RuntimeError(
                    f"{name} exited ({proc.returncode}), see {STATE}/{name}.log"
                )

    def start(name, args, ready, extra=None):
        with (STATE / f"{name}.log").open("wb") as out:
            proc = subprocess.Popen(
                args,
                stdout=out,
                stderr=subprocess.STDOUT,
                env=env | (extra or {}),
                start_new_session=True,
            )
        cleanup.callback(terminate, proc)
        children[name] = proc

        def started():
            check()
            return ready()

        wait_until(started, 30, f"Timed out starting {name}, see {STATE}/{name}.log")

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, lambda *_: STOP.touch())
    with ExitStack() as cleanup:
        marker = STATE / "desktop.ready"
        for path in [marker, WATCHING, VIEWER, AUTH]:
            path.unlink(missing_ok=True)
            cleanup.callback(path.unlink, missing_ok=True)
        xauthority(number)
        try:
            start_audio(env, cleanup)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            print(f"Audio unavailable: {error}. See audio.log.", flush=True)
        screen = f"{desktop['width']}x{desktop['height']}x24"
        start(
            "xserver",
            [
                "Xvfb",
                env["DISPLAY"],
                "-nolisten",
                "tcp",
                "-auth",
                AUTH,
                "-screen",
                "0",
                screen,
                "-noreset",
                "-xkbdir",
                env["TRD_XKB"],
                "-extension",
                "GLX",
            ],
            x_socket.is_socket,
        )
        start("desktop", ["bash", ROOT / "desktop/start.sh"], marker.is_file)
        start(
            "streamer",
            [
                STREAMER,
                "--display",
                env["DISPLAY"],
                "--framerate",
                str(desktop["fps"]),
                "--bitrate",
                str(desktop["bitrate_kbps"]),
            ],
            VIEWER.is_socket,
            route,
        )
        endpoint = str(VIEWER)
        if access["mode"] == "tailscale":
            port = access["https_port"]
            endpoint = route["VIEWER_ORIGIN"] + "/"
            hostname = endpoint.split("/")[2].split(":")[0]
            start(
                "serve",
                ["bash", ROOT / "termux/tailscale.sh", str(port), VIEWER],
                lambda: check_port(port, f"{hostname}:{port}"),
            )
        check()
        STATE.joinpath("ready.tmp").write_text(f"{env['DISPLAY']} {endpoint}")
        STATE.joinpath("ready.tmp").replace(READY)
        cleanup.callback(READY.unlink, missing_ok=True)
        while True:
            check()
            time.sleep(0.25)


def acquire(lock):
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def run(command):
    os.umask(0o077)
    if command == "_supervise":
        lock_fd = int(os.environ.pop("TRD_LOCK_FD"))
        if not os.path.samestat(os.fstat(lock_fd), (STATE / "session.lock").stat()):
            raise RuntimeError("Missing session lock")
        fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        supervise()
        return
    STATE.mkdir(parents=True, exist_ok=True, mode=0o700)
    if STATE.stat().st_mode & 0o077:
        raise ValueError(f"State directory must be private (mode 700): {STATE}")
    with (STATE / "session.lock").open("a") as lock:
        idle = acquire(lock)
        if command == "stop":
            if not idle:
                STOP.touch()
                wait_until(lambda: acquire(lock), 25, "Timed out stopping session")
            print("Stopped")
            return
        if not idle:
            print(
                "Running " + READY.read_text()
                if READY.exists()
                else "Session changing state"
            )
            return
        if command == "status":
            print("Stopped")
            return
        if command == "doctor":
            desktop, access, browser = settings()
            env = environment(desktop, browser)
            network(access)
            subprocess.run([STREAMER, "--version"], check=True)
            print("Desktop dependencies and access configuration OK")
            print(
                "Chromium:",
                "ready" if os.access(env["TRD_CHROMIUM"], os.X_OK) else "unavailable",
            )
            print("Google Chrome:", "configured" if "TRD_UPROOT" in env else "optional")
            if issue := audio_issue():
                print(f"Audio unavailable. {issue}")
            else:
                print("Audio: PulseAudio tools installed")
            return
        for path in [READY, STOP]:
            path.unlink(missing_ok=True)
        log = STATE / "session.log"
        with log.open("wb") as output:
            # The child holds the same open file description until all services exit.
            proc = subprocess.Popen(
                [sys.executable, __file__, "_supervise"],
                cwd=STATE,
                env=os.environ
                | {
                    "TRD_LOCK_FD": str(lock.fileno()),
                    "TRD_STATE": str(STATE),
                    "TRD_CONFIG": str(CONFIG),
                },
                stdin=subprocess.DEVNULL,
                stdout=output,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                pass_fds=(lock.fileno(),),
            )
        try:
            wait_until(
                lambda: proc.poll() is not None or READY.exists(),
                135,
                "Startup timed out",
            )
        except (RuntimeError, KeyboardInterrupt):
            STOP.touch()
            raise
        if proc.poll() is not None:
            raise RuntimeError(log.read_text().strip() or "Startup cancelled")
        print("Running " + READY.read_text())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(prog="trd")
    parser.add_argument(
        "command",
        choices=["start", "status", "doctor", "stop", "_supervise"],
        metavar="{start,status,doctor,stop}",
    )
    try:
        run(parser.parse_args().command)
    except (
        KeyError,
        ValueError,
        RuntimeError,
        OSError,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"trd: {error}")
