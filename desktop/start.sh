#!/data/data/com.termux/files/usr/bin/bash
set -euo pipefail
umask 077
source "$TRD_ROOT/termux/env.sh"
settings="$XDG_CONFIG_HOME/xfce4/xfconf/xfce-perchannel-xml"
apps="$XDG_DATA_HOME/applications"
mkdir -p "$HOME"/{Desktop,Documents,Downloads} "$XDG_RUNTIME_DIR" "$XDG_CACHE_HOME" \
    "$settings" "$XDG_CONFIG_HOME"/{gtk-3.0,menus} "$apps"

# Seed the profile once. Xfce writes later panel and window manager changes here.
for name in xfce4-panel.xml xfwm4.xml; do
    if [[ ! -f $settings/$name ]]; then
        cp "$TRD_ROOT/desktop/xfce/$name" "$settings/"
    fi
done
cp "$TRD_ROOT/desktop/xfce/desktop.menu" "$XDG_CONFIG_HOME/menus/xfce-applications.menu"
if [[ ! -f $XDG_CONFIG_HOME/gtk-3.0/settings.ini ]]; then
    cat > "$XDG_CONFIG_HOME/gtk-3.0/settings.ini" <<'INI'
[Settings]
gtk-theme-name=Adwaita
gtk-icon-theme-name=Adwaita
gtk-application-prefer-dark-theme=1
gtk-font-name=DejaVu Sans 10
gtk-enable-animations=0
gtk-primary-button-warps-slider=1
INI
fi

launcher() {
    cat > "$apps/$1.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$2
Icon=$3
Exec=$4
Terminal=false
EOF
}
launcher display-test "Display test" video-display "python \"$TRD_ROOT/tools/display-test.py\""
launcher desk-terminal Terminal org.xfce.terminal "xfce4-terminal --disable-server --hide-menubar"
rm -f "$apps"/trd-{chromium,chrome}.desktop
if [[ -x $TRD_CHROMIUM ]]; then
    launcher trd-chromium Chromium chromium "bash \"$TRD_ROOT/desktop/browser.sh\" chromium"
fi
if [[ -n ${TRD_UPROOT:-} ]]; then
    launcher trd-chrome "Google Chrome" web-browser "bash \"$TRD_ROOT/desktop/browser.sh\" chrome"
fi

cd "$HOME"
bus_socket=${DBUS_SESSION_BUS_ADDRESS#unix:path=}
if [[ -S $bus_socket ]]; then rm -f "$bus_socket"; fi
dbus-daemon --config-file="$TRD_XFCE/share/dbus-1/session.conf" \
    --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile &
bus=$!
for attempt in {1..80}; do
    [[ -S $bus_socket ]] && break
    sleep .05
done
test -S "$bus_socket"
"$TRD_XFCE/lib/xfce4/xfconf/xfconfd" &
sleep .25
xfwm4 --compositor=off --sm-client-disable &
wm=$!
for attempt in {1..80}; do
    if xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'; then break; fi
    sleep .1
done
xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'
thunar --daemon &
xfce4-panel --disable-wm-check --sm-client-disable &
panel=$!
xfdesktop --disable-wm-check --sm-client-disable &
wallpaper=$!
sleep .65
xfce4-terminal --disable-server --geometry=38x15+608+418 --working-directory="$HOME" --hide-menubar &
mousepad --disable-server &
if [[ $TRD_DISPLAY_TEST == 1 ]]; then
    python -u "$TRD_ROOT/tools/display-test.py" &
    timeout 12 xdotool search --onlyvisible --sync --limit 1 --name '^Display test$' >/dev/null
    xdotool search --onlyvisible --limit 1 --class 'Mousepad' windowsize 388 300 windowmove 608 60 || true
    xdotool search --onlyvisible --limit 1 --class 'Xfce4-terminal' windowmove 608 418 || true
    xdotool search --onlyvisible --limit 1 --name '^Display test$' windowsize 565 470 windowmove 14 118 windowactivate
    xdotool mousemove 591 630
fi
timeout 10 xdotool search --onlyvisible --sync --limit 1 --name '^xfce4-panel$' >/dev/null
kill -0 "$bus" "$wm" "$panel" "$wallpaper"
touch "$TRD_STATE/desktop.ready"
wait -n "$bus" "$wm" "$panel" "$wallpaper"
