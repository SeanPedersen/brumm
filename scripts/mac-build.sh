#!/usr/bin/env bash
# Build brumm and install it as a macOS app bundle (Brumm.app).
#
# cargo build → target/macos/Brumm.app (Info.plist, binary, .icns) → ad-hoc signature →
# copy into the Applications folder. Rerun after code changes to update the installed app.
#
# The icon is rendered from crates/brumm-app/assets/icon-1024.png with ImageMagick
# (`brew install imagemagick`). The PNG is full-bleed, so it is padded to Apple's icon grid;
# otherwise it looks larger than every other app in the Dock and Launchpad.
#
# Usage: scripts/mac-build.sh [release|dist]
#   release (default): fast local build, no LTO → target/release/brumm
#   dist:              fat-LTO shipping build    → target/dist/brumm
# Env: BRUMM_APP_DIR   install folder (default /Applications)
set -euo pipefail

readonly APP_NAME="Brumm"
readonly BUNDLE_ID="io.github.seanpedersen.brumm"
readonly BINARY_NAME="brumm"
readonly ICON_NAME="AppIcon"
# Apple's macOS icon grid: the artwork spans 824 of the 1024 px canvas.
readonly ICON_CANVAS_PX=1024
readonly ICON_ARTWORK_PX=824
readonly ICONSET_SIZES=(16 32 128 256 512)
readonly LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
profile="${1:-release}"
install_dir="${BRUMM_APP_DIR:-/Applications}"
icon_png="$repo_root/crates/brumm-app/assets/icon-1024.png"
bundle="$repo_root/target/macos/$APP_NAME.app"

fail() {
    echo "mac-build: $*" >&2
    exit 1
}

check_prerequisites() {
    [[ "$(uname -s)" == "Darwin" ]] || fail "macOS only (use scripts/install-desktop.sh on Linux)"
    [[ "$profile" == "release" || "$profile" == "dist" ]] || fail "unknown profile '$profile' (release|dist)"
    command -v magick >/dev/null || fail "magick not found: brew install imagemagick"
}

workspace_version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' "$repo_root/Cargo.toml" | head -n1
}

build_binary() {
    echo "==> cargo build --profile $profile" >&2
    (cd "$repo_root" && cargo build --profile "$profile" -p brumm-app --bin "$BINARY_NAME" >&2)
    echo "$repo_root/target/$profile/$BINARY_NAME"
}

# Shrinks the artwork to ICON_ARTWORK_PX and centres it on a transparent ICON_CANVAS_PX canvas.
padded_png() {
    local out="$1"
    magick "$icon_png" -filter Lanczos -resize "${ICON_ARTWORK_PX}x${ICON_ARTWORK_PX}" \
        -background none -gravity center -extent "${ICON_CANVAS_PX}x${ICON_CANVAS_PX}" "PNG32:$out"
}

render_icns() {
    local out_icns="$1" work iconset padded size
    work="$(mktemp -d)"
    iconset="$work/$ICON_NAME.iconset"
    padded="$work/icon.png"
    mkdir -p "$iconset"
    padded_png "$padded"
    for size in "${ICONSET_SIZES[@]}"; do
        magick "$padded" -filter Lanczos -resize "${size}x${size}" "PNG32:$iconset/icon_${size}x${size}.png"
        magick "$padded" -filter Lanczos -resize "$((size * 2))x$((size * 2))" "PNG32:$iconset/icon_${size}x${size}@2x.png"
    done
    iconutil -c icns "$iconset" -o "$out_icns"
    rm -r -- "$work"
}

write_info_plist() {
    local plist="$1" version="$2"
    cat > "$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>                 <string>$APP_NAME</string>
    <key>CFBundleDisplayName</key>          <string>$APP_NAME</string>
    <key>CFBundleIdentifier</key>           <string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key>           <string>$BINARY_NAME</string>
    <key>CFBundleIconFile</key>             <string>$ICON_NAME</string>
    <key>CFBundlePackageType</key>          <string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key>   <string>$version</string>
    <key>CFBundleVersion</key>              <string>$version</string>
    <key>LSApplicationCategoryType</key>    <string>public.app-category.social-networking</string>
    <key>NSHighResolutionCapable</key>      <true/>
</dict>
</plist>
EOF
    plutil -lint -s "$plist" || fail "invalid Info.plist"
}

assemble_bundle() {
    local binary="$1"
    echo "==> assembling $bundle" >&2
    rm -rf -- "$bundle"
    mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
    install -m755 -- "$binary" "$bundle/Contents/MacOS/$BINARY_NAME"
    write_info_plist "$bundle/Contents/Info.plist" "$(workspace_version)"
    render_icns "$bundle/Contents/Resources/$ICON_NAME.icns"
    # Ad-hoc signature seals Info.plist + resources; Apple Silicon refuses unsigned code.
    codesign --force --sign - "$bundle"
}

install_bundle() {
    local target="$install_dir/$APP_NAME.app"
    echo "==> installing $target" >&2
    mkdir -p "$install_dir"
    rm -rf -- "$target"
    ditto "$bundle" "$target"
    # Re-register so Finder, Dock and Spotlight pick up a changed icon or version right away.
    "$LSREGISTER" -f "$target"
    echo "installed: $target (from target/$profile/$BINARY_NAME)"
}

check_prerequisites
assemble_bundle "$(build_binary)"
install_bundle
