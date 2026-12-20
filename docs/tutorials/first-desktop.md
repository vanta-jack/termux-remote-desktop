# Start your first desktop

This walkthrough uses an ARM64 phone running Android 11, a Linux x86-64
build machine and an iPad. The phone needs Termux with a signed-in Tailscale
daemon that the Termux `tailscale` command can reach. Use a tailnet with
HTTPS certificates enabled and permission for the iPad to connect to the
configured Serve port. Check [Tailscale Serve](https://tailscale.com/kb/1312/serve)
for the network prerequisites.

## Build on Linux

Install a current stable Rust toolchain with rustup, Git, CMake, Make,
NASM, libclang and the Android NDK. The tested build used NDK r30 and
Rust 1.100. Set `ANDROID_NDK_HOME` to the extracted NDK directory and,
if needed, `LIBCLANG_PATH` to the directory containing libclang.

From the repository root, build the streamer and local test receiver.

```sh
rustup target add aarch64-linux-android
tools/build-android.sh aarch64 --loopback
```

The first build downloads Cargo packages and the native libyuv and
libjpeg-turbo sources. The streamer embeds the viewer and links Opus
statically. Rebuild after changing anything under `viewer/` or `streamer/`.

Package the runtime, tests and notices. This command includes the two
executables even though Git ignores the build directory.

```sh
tar -czf trd.tar.gz bin config/desktop.example.toml desktop termux tools tests \
  build/aarch64/trd-streamer build/aarch64/trd-monitor LICENSE THIRD_PARTY_NOTICES.md
```

Transfer the archive to the Termux home directory. For an Android x86-64
emulator, substitute `x86_64` for `aarch64` throughout the build and archive
commands.

## Install in Termux

Keep the installation in Termux's private home so it can run executables and
create Unix sockets. Start in the Termux home directory.

```sh
mkdir -p termux-remote-desktop
tar -xzf trd.tar.gz -C termux-remote-desktop
cd termux-remote-desktop
termux/install.sh
tailscale status
```

The installer enables the X11 repository, installs desktop packages,
PulseAudio and native Chromium, and creates `~/.config/trd/desktop.toml`
on the first run. In that file, set `viewer_login` to the exact Tailscale
login of the person using the iPad. This login controls a desktop with
the Termux account's file and terminal access.

## Start the session

```sh
bin/trd doctor
bin/trd start
```

Open the printed URL in Safari on the iPad with Tailscale connected. You
should see the Xfce panel, Mousepad, Terminal and a moving **Display test**
window. Drag the window by its title bar. Click in Mousepad, choose
**Keyboard** and type a few characters.

Open **Audio → iPad → Play test sound**. Listen for two ascending notes.
[Try phone playback and reconnect](../how-to/connect-ipad.md).

Switch away from Safari and reopen the viewer. The text in Mousepad should
still be there. Keep Termux running for as long as you want to use the desktop.
To end the session, save open files and run `bin/trd stop` in Termux.
