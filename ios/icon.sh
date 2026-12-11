#!/bin/zsh
# Renders the iOS app icon from Brumm's single icon source (crates/brumm-app/assets/icon-1024.png)
# into ios/Generated/Assets.xcassets. iOS wants one opaque, square 1024 px image and rounds the
# corners itself (with a larger radius than the source's), so the transparent corners are filled
# with the background blue and the alpha channel dropped.
# Needs magick (`brew install imagemagick`). Skips the work while the output is newer than the source.
set -euo pipefail

cd "${0:A:h}/.."
readonly ICON_PIXELS=1024
readonly source=crates/brumm-app/assets/icon-1024.png
# Fills the corners that iOS's own mask cuts away anyway.
readonly CORNER_FILL='#1e75e6'
readonly iconset=ios/Generated/Assets.xcassets/AppIcon.appiconset
readonly png="$iconset/AppIcon.png"

command -v magick >/dev/null || { print -u2 'magick missing: brew install imagemagick'; exit 1; }
mkdir -p "$iconset"
print '{ "info": { "author": "xcode", "version": 1 } }' > ios/Generated/Assets.xcassets/Contents.json
cat > "$iconset/Contents.json" <<'JSON'
{
  "images": [{ "filename": "AppIcon.png", "idiom": "universal", "platform": "ios", "size": "1024x1024" }],
  "info": { "author": "xcode", "version": 1 }
}
JSON
[[ -f "$png" && "$png" -nt "$source" ]] && exit 0

magick "$source" -resize "${ICON_PIXELS}x${ICON_PIXELS}" -background "$CORNER_FILL" -flatten \
    -alpha off "PNG24:$png"  # Apple rejects an alpha channel even when fully opaque.
