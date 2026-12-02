#!/usr/bin/env bash
# Build brumm and install it as a macOS app bundle (Brumm.app).
#
# cargo build → target/macos/Brumm.app (Info.plist, binary, .icns) → ad-hoc signature →
# copy into the Applications folder. Rerun after code changes to update the installed app.
#
# The icon is rendered from crates/brumm-app/assets/icon.svg with rsvg-convert
# (`brew install librsvg`). The SVG is full-bleed, so it is padded to Apple's icon grid;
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
icon_svg="$repo_root/crates/brumm-app/assets/icon.svg"
bundle="$repo_root/target/macos/$APP_NAME.app"

fail() {
    echo "mac-build: $*" >&2
    exit 1
}

check_prerequisites() {
    [[ "$(uname -s)" == "Darwin" ]] || fail "macOS only (use scripts/install-desktop.sh on Linux)"
    [[ "$profile" == "release" || "$profile" == "dist" ]] || fail "unknown profile '$profile' (release|dist)"
    command -v rsvg-convert >/dev/null || fail "rsvg-convert not found: brew install librsvg"
}

workspace_version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' "$repo_root/Cargo.toml" | head -n1
}

build_binary() {
    echo "==> cargo build --profile $profile" >&2
    (cd "$repo_root" && cargo build --profile "$profile" -p brumm-app --bin "$BINARY_NAME" >&2)
    echo "$repo_root/target/$profile/$BINARY_NAME"
}

# Widens the SVG's square viewBox so the artwork covers ICON_ARTWORK_PX of ICON_CANVAS_PX.
padded_svg() {
    local side margin padded_side
    side="$(sed -n 's/.*viewBox="0 0 \([0-9.]*\) [0-9.]*".*/\1/p' "$icon_svg" | head -n1)"
    [[ -n "$side" ]] || fail "expected a square 'viewBox=\"0 0 W W\"' in $icon_svg"
    padded_side="$(awk -v s="$side" -v c="$ICON_CANVAS_PX" -v a="$ICON_ARTWORK_PX" 'BEGIN { printf "%.3f", s * c / a }')"
    margin="$(awk -v s="$side" -v p="$padded_side" 'BEGIN { printf "%.3f", (p - s) / 2 }')"
    sed "s|viewBox=\"0 0 $side $side\"|viewBox=\"-$margin -$margin $padded_side $padded_side\"|" "$icon_svg"
}

render_icns() {
    local out_icns="$1" work iconset svg size
    work="$(mktemp -d)"
    iconset="$work/$ICON_NAME.iconset"
    svg="$work/icon.svg"
    mkdir -p "$iconset"
    padded_svg > "$svg"
    for size in "${ICONSET_SIZES[@]}"; do
        rsvg-convert -w "$size" -h "$size" "$svg" -o "$iconset/icon_${size}x${size}.png"
        rsvg-convert -w "$((size * 2))" -h "$((size * 2))" "$svg" -o "$iconset/icon_${size}x${size}@2x.png"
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
