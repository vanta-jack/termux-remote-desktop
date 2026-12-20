# Configuration

The default configuration is `~/.config/trd/desktop.toml`. The installer
copies [the example](../../config/desktop.example.toml) on first use.
Changes take effect at the next desktop start.

## Desktop

| Key under `[desktop]` | Default | Accepted values |
| --- | ---: | --- |
| `display` | 79 | Free X11 display number from 1 to 999 |
| `width` | 1024 | Even integer from 1024 to 1920 |
| `height` | 768 | Even integer from 768 to 1080 |
| `fps` | 60 | Integer from 30 to 60 |
| `bitrate_kbps` | 4800 | Integer from 200 to 10000 |
| `display_test` | true | Launch the motion test at startup |

The combined size limit is `ceil(width / 16) × ceil(height / 16) ≤ 3600`.
The default uses 3072 macroblocks. When a viewer answers a higher-rate
offer with H.264 Level 3.1, the server limits video to 35 fps or the
level's lower macroblock rate limit, and caps the bitrate at 3600 kbps.

## Access

| Key under `[access]` | Default | Meaning |
| --- | --- | --- |
| `mode` | `"tailscale"` | Private HTTPS viewer. `"loopback"` runs the local receiver test through a Unix socket. |
| `viewer_login` | `""` | Required in Tailscale mode. Exact Tailscale login of the viewer. |
| `https_port` | 19448 | Free Tailscale Serve port from 1 to 65535. |

The viewer must use the URL printed by `bin/trd status`. The streamer
checks the login supplied by Serve and checks the HTTPS origin on signaling
and telemetry requests.

## Browsers

**Apps → Chromium** runs the native Termux build. Its profile lives in
`home/.config/trd-chromium` under the session state directory.

**Apps → Google Chrome** appears when both optional `[browser]` keys are
configured. Set `uproot` to the absolute path to the executable and
`chrome_rootfs` to the absolute path to a Debian ARM64 filesystem containing
`/opt/google/chrome/chrome`, its dependencies and `libpulse0`.
Supply the runtime and Debian installation separately.

The launcher runs as guest UID 1000. It creates a temporary profile for
each launch and forwards the X11 and PulseAudio sockets. The guest has
Termux's Android app permissions. See [uProot's isolation notes](https://github.com/wahyuzero/uproot#why-uproot).

## Session state

| Environment variable | Default |
| --- | --- |
| `TRD_CONFIG` | `~/.config/trd/desktop.toml` |
| `TRD_STATE` | `~/.local/state/trd` |
| `TRD_XFCE` | `$PREFIX` |
| `TRD_XKB` | `$PREFIX/share/xkeyboard-config-2` |
| `TRD_CHROMIUM` | `$PREFIX/lib/chromium/chrome` |

Use the same overrides for every management command. The state directory
must be private (mode 700). Keep its full path within 94 bytes for audio.
At 95 bytes the desktop still starts with video and input, and `bin/trd doctor`
reports that the PulseAudio socket path is too long. Longer paths exceed the
viewer socket limit.
It holds the desktop home, service logs, sockets and `performance.ndjson`.
Stopping the session preserves the home and logs. Each desktop start
creates a new X11 authorization cookie and starts with audio off.

`bin/trd doctor` checks the configured desktop dependencies and access
while stopped. During a running session it returns the session status.
