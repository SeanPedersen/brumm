#!/usr/bin/env bash
# Install the desktop entry, icon and a copy of the `brumm` binary for the current user.
#
# The binary is copied (not symlinked) into ~/.local/bin, so cleaning or rebuilding
# `target/` never breaks the installed app. Rerun this script to update it.
#
# Wayland compositors never look at the icon a client sets on its window; they match the
# window's app_id against an installed `<app_id>.desktop` and load that entry's `Icon=`
# from the icon theme. So without this step a native Wayland window always shows the
# generic fallback icon.
#
# Usage: scripts/install-desktop.sh [path-to-binary]
# Default: the most recently built of target/dist/brumm and target/release/brumm.
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"

# Newest existing build wins, so the install follows whichever profile was built last.
newest_build() {
    local candidate newest=""
    for candidate in "$repo_root/target/dist/brumm" "$repo_root/target/release/brumm"; do
        [[ -x "$candidate" ]] || continue
        if [[ -z "$newest" || "$candidate" -nt "$newest" ]]; then
            newest="$candidate"
        fi
    done
    echo "${newest:-$repo_root/target/release/brumm}"
}

binary="${1:-$(newest_build)}"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
bin_dir="${BRUMM_BIN_DIR:-$HOME/.local/bin}"
apps_dir="$data_home/applications"
icon_dir="$data_home/icons/hicolor/256x256/apps"

if [[ ! -x "$binary" ]]; then
    echo "install-desktop: no executable at $binary — run 'cargo build --release' first" >&2
    exit 1
fi

installed_binary="$bin_dir/brumm"

# Copy to a temp file and rename: overwriting a running binary in place fails with ETXTBSY,
# while a rename leaves the running process on the old inode.
mkdir -p "$bin_dir"
install -m755 -- "$binary" "$installed_binary.new"
mv -f -- "$installed_binary.new" "$installed_binary"

# `Exec=` gets the absolute path: the shell's PATH is the session's, not the login shell's,
# so a bare `Exec=brumm` is unlikely to resolve and GNOME will then neither show nor launch
# the entry. The repo asset stays `Exec=brumm` for real packaging.
mkdir -p "$apps_dir"
sed "s|^Exec=.*|Exec=$installed_binary|" \
    "$repo_root/crates/brumm-app/assets/brumm.desktop" > "$apps_dir/brumm.desktop"
chmod 644 "$apps_dir/brumm.desktop"
install -Dm644 "$repo_root/crates/brumm-app/assets/icon.png" "$icon_dir/brumm.png"

# Refresh the caches the shell reads; both tools are optional.
command -v update-desktop-database >/dev/null && update-desktop-database "$apps_dir"
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache --force --ignore-theme-index "$data_home/icons/hicolor"

echo "installed: $apps_dir/brumm.desktop, $icon_dir/brumm.png, $installed_binary (copied from $binary)"

if [[ ":$PATH:" != *":$bin_dir:"* ]]; then
    echo "note: $bin_dir is not on PATH; the copy is only reachable by name from a shell once it is, the entry uses the absolute path" >&2
fi
