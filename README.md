# Termux remote desktop

Run a headless Xfce desktop on Android and control it from iPad Safari.
Xvfb, Xfce, Chromium and the H.264 streamer run directly in Termux.
Closing the tab leaves the desktop and its applications running on the phone.

[Start your first desktop](docs/tutorials/first-desktop.md) ·
[Connect an iPad and choose audio](docs/how-to/connect-ipad.md) ·
[Configuration](docs/reference/configuration.md)

## Using the desktop

After installation, run these commands from the project directory in Termux.

```sh
bin/trd doctor
bin/trd start
```

Open the printed HTTPS URL over Tailscale. **Audio** in the viewer toolbar
switches between **iPad**, **Phone** and **Off**. Expand **Audio setup**
for installation and playback steps. Use **Apps → Chromium** for the native
browser. Google Chrome is an [optional Debian launcher](docs/reference/configuration.md#browsers).

Use `bin/trd status` to recover the URL. Save open work before running
`bin/trd stop`, which closes the whole desktop.

## Measurements and implementation

- [Galaxy A50s and iPad 5 measurements](docs/reference/a50s-ipad-5.md)
- [How video, input and audio travel](docs/explanation/streaming-pipeline.md)
- [Third-party notices](THIRD_PARTY_NOTICES.md)
