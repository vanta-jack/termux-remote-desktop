#!/data/data/com.termux/files/usr/bin/bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
if [[ -z ${PREFIX:-} || ! -x $PREFIX/bin/pkg ]]; then
    echo "Run this installer inside Termux." >&2
    exit 1
fi
case "${1:-}" in
    "")
        pkg install -y x11-repo
        pkg update
        pkg install -y python python-pillow ttf-dejavu dbus pulseaudio xorg-server-xvfb \
            xorg-xkbcomp xkeyboard-config xorg-xprop xdotool xfconf xfwm4 \
            xfce4-panel xfce4-appfinder xfce4-terminal xfdesktop thunar mousepad chromium
        ;;
    --skip-packages) ;;
    *) echo "Usage: $0 [--skip-packages]" >&2; exit 2 ;;
esac
config=${TRD_CONFIG:-$HOME/.config/trd/desktop.toml}
mkdir -p "$(dirname "$config")"
if [[ ! -e $config ]]; then
    cp config/desktop.example.toml "$config"
fi
binary="build/$(uname -m)/trd-streamer"
if [[ ! -x $binary ]]; then
    echo "Copy the matching Android build to $binary and make it executable." >&2
    exit 1
fi
"$binary" --version
echo "Set access.viewer_login in $config, then run bin/trd doctor."
