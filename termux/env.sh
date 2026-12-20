# Sourced by desktop/start.sh after the supervisor sets TRD_STATE and DISPLAY.
export HOME="$TRD_STATE/home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_CACHE_HOME="$HOME/.cache"
export XDG_DATA_HOME="$HOME/.local/share"
export XDG_RUNTIME_DIR="$TRD_STATE/run"
export XDG_DATA_DIRS="$TRD_XFCE/share:$PREFIX/share"
export XDG_CONFIG_DIRS="$TRD_XFCE/etc/xdg:$PREFIX/etc/xdg"
export XDG_CURRENT_DESKTOP=XFCE XDG_SESSION_TYPE=x11 XDG_MENU_PREFIX=xfce-
export GDK_BACKEND=x11 GDK_SCALE=1 GTK_THEME=Adwaita:dark NO_AT_BRIDGE=1
export GSETTINGS_BACKEND=keyfile
export GSETTINGS_SCHEMA_DIR="$TRD_XFCE/share/glib-2.0/schemas"
# Termux D-Bus accepts at most 99 bytes, even when viewer.sock fits in 107.
export DBUS_SESSION_BUS_ADDRESS="unix:path=$TRD_STATE/bus"
export SHELL="$PREFIX/bin/bash"
unset SSH_CLIENT SSH_TTY SSH_CONNECTION SSH_AUTH_SOCK SESSION_MANAGER
