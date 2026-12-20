#!/data/data/com.termux/files/usr/bin/bash
# The foreground Serve registration belongs to this session's process.
set -eu
exec tailscale serve --https="$1" "unix:$2"
