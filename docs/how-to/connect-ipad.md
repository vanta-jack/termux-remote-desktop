# Connect an iPad and choose where sound plays

1. Connect the phone and iPad to Tailscale. Use the same Wi-Fi network
   where possible so WebRTC can use the local network.
2. Run `bin/trd status` in the Termux project directory. If the session is
   stopped, run `bin/trd start`.
3. Open the printed HTTPS URL in Safari. Tap **Play** if Safari asks.
4. Tap to click, drag with one finger and scroll with two. **Right click**
   applies to the next tap. Use **Keyboard** after focusing a text field.

## Choose the audio output

Open **Audio** on the viewer toolbar outside Xfce. The selection applies
to the whole desktop, including other connected tabs.

| Output | What happens |
| --- | --- |
| **iPad** | This viewer receives the desktop mix. Leaving Safari ends capture. The tab requests playback again when it returns if the output is free. |
| **Phone** | Android plays the mix through its current media device, including connected headphones. It keeps playing after the viewer disconnects. |
| **Off** | Both outputs are silent. Desktop apps can keep playing. |

Raise the volume on the selected device and tap **Play test sound**.
Listen for two notes. Switch outputs and repeat. If the toolbar changes
to **Resume**, tap it and use **Resume audio** if prompted.

## Restore sound on an existing installation

1. Check **Audio → Audio setup** in the viewer. Install the matching
   streamer build and run `pkg install pulseaudio` in Termux. If using
   Google Chrome, install `libpulse0` inside its Debian system.
2. Save your work. From the project directory in Termux, run
   `bin/trd stop`, then `bin/trd doctor` and `bin/trd start`.
3. Reload Safari. Open the browser or application from **Apps** so it
   inherits the desktop's PulseAudio connection.
4. If only **Phone** is disabled, inspect `~/.local/state/trd/audio.log`
   for the Android output module error. If the test sound works and an
   app stays silent, check its mute control. In **Apps → Terminal**, run
   `pactl list short sink-inputs` during playback to check that the app
   is sending audio to the desktop.

For a connection error, check `tailscale status`, the configured login and
the URL from `bin/trd status`. If Xfce is running and the stream stalls,
tap **Reconnect**. [View performance counters](../reference/a50s-ipad-5.md#measure-a-session).
