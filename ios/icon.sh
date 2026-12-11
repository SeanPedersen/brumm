#!/bin/zsh
# Renders the iOS app icon from Brumm's single icon source (crates/brumm-app/assets/icon.svg)
# into ios/Generated/Assets.xcassets. iOS wants one opaque, square 1024 px image and rounds the
# corners itself, so the SVG's rounded background is squared off and the alpha channel dropped.
# Needs rsvg-convert and magick (`brew install librsvg imagemagick`). Skips the work while the PNG is newer than the SVG.
set -euo pipefail

cd "${0:A:h}/.."
readonly ICON_PIXELS=1024
readonly svg=crates/brumm-app/assets/icon.svg
readonly iconset=ios/Generated/Assets.xcassets/AppIcon.appiconset
readonly png="$iconset/AppIcon.png"

for tool in rsvg-convert magick; do
    command -v $tool >/dev/null || { print -u2 "$tool missing: brew install librsvg imagemagick"; exit 1; }
done
mkdir -p "$iconset"
print '{ "info": { "author": "xcode", "version": 1 } }' > ios/Generated/Assets.xcassets/Contents.json
cat > "$iconset/Contents.json" <<'JSON'
{
  "images": [{ "filename": "AppIcon.png", "idiom": "universal", "platform": "ios", "size": "1024x1024" }],
  "info": { "author": "xcode", "version": 1 }
}
JSON
[[ -f "$png" && "$png" -nt "$svg" ]] && exit 0

# Square corners: the background is the only <rect> with an rx, which would leave transparent corners.
sed -E 's/(<rect [^>]*) rx="[0-9.]+"/\1/' "$svg" \
    | rsvg-convert --width "$ICON_PIXELS" --height "$ICON_PIXELS" --format png \
    | magick png:- -alpha off "PNG24:$png"  # Apple rejects an alpha channel even when fully opaque.
