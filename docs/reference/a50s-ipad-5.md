# Galaxy A50s and iPad 5 measurements

The test phone was a non-rooted Galaxy A50s (SM-A507FN, Exynos 9611,
Android 11, ARM64). Android selected the vendor H.264 hardware encoder
`OMX.Exynos.AVC.Encoder`. The Xvfb desktop used 1024 × 768, half the
iPad's 2048 × 1536 in each dimension.

## Safari video baseline

The iPad negotiated H.264 Level 3.1 at 35 fps and 3600 kbps. Three
sessions from the Xfce preview before audio was added reported frames.
One other connection timed out and another ended when the tab was hidden.

| Sample duration | Presented fps | Dropped frames | Lost video packets | Median input RTT | Median receive to display |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 293.6 s | 34.3 | 0 | 0 | 14 ms | 70 ms |
| 900.4 s | 34.5 | 8 | 0 | 14 ms | 66 ms |
| 558.7 s | 34.4 | 0 | 0 | 14 ms | 88 ms |

## A50s loopback with audio

The native receiver ran on the phone and negotiated Level 3.2 at 60 fps.
The following rates count H.264 frame markers in three consecutive
five-second reporting intervals per run. They measure delivery to the
local receiver. Safari presentation requires a separate measurement.

| 16-second run | H.264 fps by interval | Opus packets | Audio timestamp gaps |
| --- | --- | ---: | ---: |
| Video only | 56.3, 58.6, 57.2 | — | — |
| Video and test sound | 58.0, 58.2, 58.0 | 792 | 0 |

The receiver decoded the two-note test. In separate nine-second runs,
native Chromium and Google Chrome under uProot each played a continuous
523 Hz tone into the desktop mix. The receiver detected signal in 443 of
444 Opus packets with Chromium and 444 of 444 with Chrome. The phone
output test measured both notes at the OpenSL ES sink monitor.

## Measure a session

Run `python tools/summarize-telemetry.py` in Termux from the project
directory. Pass a file path to read a saved session. The viewer submits
samples about every two seconds. Leave each output selected for several
samples to get a rate.

- Each connection and uninterrupted audio selection has a separate row.
  Rates and count changes use the first and last samples in that row.
- `presented` counts frames submitted for display. `decoded` counts
  frames decoded. The viewer reports each counter the browser exposes.
- `inputRttMs` is median data-channel probe time. `receiveToDisplayMs`
  is the median of the viewer's per-sample frame delay medians.
- `audioPlaying` counts samples with a live, unmuted track on a playing
  media element. Use the two-note test to check audible volume.

The phone limits `performance.ndjson` to 24 MiB per file. With the
desktop stopped, move the file aside to start a new recording. Raw logs
belong in the private state directory.

## Repeat the isolated check

Build and transfer both binaries with the [first desktop instructions](../tutorials/first-desktop.md).
In Termux, use a free display and run the following command.

```sh
python tests/desktop.py --display 84 --seconds 16
```

The test starts its own temporary session, drives input and receives
video first, then video with Opus. It checks the audio monitor, test
signal and cleanup. On the build host, Node.js 24 can also exercise the
viewer playback controls with `node --test tests/receiver.cjs`.

To query the phone's hardware capabilities, compile
[`AvcInfo.java`](../../tools/codec-probe/AvcInfo.java) against the Android
SDK. With `android.jar` and the SDK build tools' `d8` available, run
these commands from `tools/codec-probe`.

```sh
javac --release 8 -cp "$ANDROID_JAR" AvcInfo.java
d8 --min-api 30 --lib "$ANDROID_JAR" --output avc-info.jar AvcInfo.class
```

Copy the generated jar to Termux, change to its directory and run
`CLASSPATH="$PWD/avc-info.jar" /system/bin/app_process /system/bin AvcInfo`.
The listed size and frame rates are advertised capabilities. Use the
receiver measurements to assess actual performance.
