#!/data/data/com.termux/files/usr/bin/bash
# Runs with the desktop's private HOME and display from termux/env.sh.
set -eu
umask 077

common=(--ozone-platform=x11 --no-first-run --no-default-browser-check
        --disable-gpu --disable-dev-shm-usage --start-maximized)

case "$1" in
    chromium)
        exec "${TRD_CHROMIUM:-$PREFIX/lib/chromium/chrome}" "${common[@]}" \
            --user-data-dir="$XDG_CONFIG_HOME/trd-chromium" "${@:2}"
        ;;
    chrome)
        # A second uProot process would create an unrelated guest profile.
        if window=$(xdotool search --onlyvisible --limit 1 --class '^Google-chrome$' 2>/dev/null); then
            xdotool windowactivate "$window"
            exit
        fi
        # Keep Termux's loader and GTK paths out of the Debian environment.
        unset LD_LIBRARY_PATH LD_PRELOAD
        exec "$TRD_UPROOT" -r "$TRD_CHROME_ROOTFS" -i 1000:1000 -w /tmp \
            -b "$TMPDIR/.X11-unix:/tmp/.X11-unix" -e DISPLAY="$DISPLAY" \
            -b "$XAUTHORITY:/tmp/trd-xauth" -e XAUTHORITY=/tmp/trd-xauth \
            -e USER=guest -e LANG=C.UTF-8 --kill-on-exit -- /bin/sh -ec '
                umask 077
                # uProot 0.3.4 stores guest ownership for this invocation.
                # Create the private profile as the same guest that uses it.
                HOME=$(mktemp -d /tmp/trd-chrome-XXXXXX)
                cleanup() {
                    cd /tmp
                    rm -rf -- "$HOME"
                }
                trap cleanup EXIT
                export HOME XDG_RUNTIME_DIR=$HOME/run XDG_CONFIG_HOME=$HOME/config TMPDIR=$HOME/tmp
                mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$TMPDIR"
                cd "$HOME"
                /opt/google/chrome/chrome --user-data-dir="$HOME/profile" "$@"
            ' chrome "${common[@]}" "${@:2}"
        ;;
    *)
        echo "Expected chromium or chrome" >&2
        exit 2
        ;;
esac
