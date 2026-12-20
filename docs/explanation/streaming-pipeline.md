# How the desktop stream works

## Session lifetime

The Termux supervisor owns an Xvfb display, a private D-Bus session,
Xfce and the streamer. Xfce keeps running when a viewer leaves. A new
connection creates a new WebRTC peer attached to the existing X11 display.
Closing Safari releases that peer's capture and encoding work.

Tailscale Serve proxies the viewer, signaling WebSocket and performance
reports to a private Unix socket. WebRTC negotiates the media path
separately. The viewer can use local Wi-Fi or the phone's Tailscale IPv4
address, depending on connectivity.

## Video and input

X11 shared-memory capture reads the visible desktop. libyuv converts pixels
to YUV for Android MediaCodec. Its H.264 output travels over WebRTC to a
muted inline video element. The receiver's negotiated H.264 level limits
the frame rate. Safari's render timing can differ from the rate at which
the phone produces frames.

Key, pointer and scroll events travel through a WebRTC data channel with
a WebSocket fallback. The phone injects them into X11. Input round-trip
time measures a probe and reply. Seeing a character also takes application
rendering, capture, encoding, delivery, decoding and display time.

## Audio routing

Desktop apps play into a private PulseAudio sink called `desktop`.
The source `desktop.monitor` contains the mix sent to that sink. The daemon
loads only the desktop and output modules it needs. It records neither
the microphone nor unrelated Android apps.

- **iPad** reads 48 kHz stereo PCM from the monitor, encodes 20 ms Opus
  frames at a target of 96 kbps and sends them to one WebRTC peer.
  The viewer calls play on a separate audio element during the tap so
  Safari can authorize sound while muted video keeps flowing.
- **Phone** connects that monitor to the Android media sink with a
  PulseAudio loopback. The supervisor tries OpenSL ES first and AAudio
  second. Phone playback belongs to the desktop and survives a tab close.
- **Off** removes the selected route. Applications keep the same sink
  across switches.

The server serializes route changes outside the input and video loops.
Switching away from the iPad drops the recorder. Switching away from the
phone unloads the specific loopback module created for this desktop.
The test plays two notes into the desktop sink so it exercises the selected
route end to end. If PulseAudio is unavailable the viewer can still
negotiate video and input.
