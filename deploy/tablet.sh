#!/usr/bin/env bash
# Cross-builds the native brumm app for an aarch64 Linux device (dist profile, in a Debian
# bookworm container, so no local cross toolchain is needed) and installs it over SSH:
# binary in ~/.local/bin (the previous one kept as brumm.prev), desktop entry and icon.
#
# The device needs only libopus and alsa-lib at runtime. Files are streamed with `ssh … cat`,
# since minimal images often lack sftp-server (scp fails there). A running brumm keeps the
# old binary until it is restarted; the script never stops it (that could cut its drain).
#
# Usage: deploy/tablet.sh [user@host]   (default: TABLET_HOST from deploy/.env)
set -euo pipefail

DEPLOY_DIR_LOCAL="$(cd "$(dirname "$0")" && pwd)"
REPO_DIR="$(dirname "$DEPLOY_DIR_LOCAL")"
ENV_FILE="$DEPLOY_DIR_LOCAL/.env"
TARGET_TRIPLE=aarch64-unknown-linux-gnu
CROSS_DIR="$REPO_DIR/target/cross-$TARGET_TRIPLE"
BUILDER_IMAGE=localhost/brumm-cross-aarch64
BASE_IMAGE=docker.io/library/rust:1-bookworm

[[ -f "$ENV_FILE" ]] && { set -a; source "$ENV_FILE"; set +a; }
TABLET_HOST="${1:-${TABLET_HOST:-}}"
: "${TABLET_HOST:?pass user@host or set TABLET_HOST in deploy/.env}"

CONTAINER="$(command -v podman || command -v docker)" || { echo "needs podman or docker" >&2; exit 1; }

# Same id as crates/brumm-app/build.rs (git is not usable inside the container).
BRUMM_BUILD_ID="$(git -C "$REPO_DIR" rev-list --count HEAD)-$(git -C "$REPO_DIR" rev-parse --short HEAD)"

if ! "$CONTAINER" image exists "$BUILDER_IMAGE" 2>/dev/null \
    && ! "$CONTAINER" image inspect "$BUILDER_IMAGE" >/dev/null 2>&1; then
    echo "→ Creating the builder image $BUILDER_IMAGE"
    "$CONTAINER" build -t "$BUILDER_IMAGE" -f - "$DEPLOY_DIR_LOCAL" <<EOF
FROM $BASE_IMAGE
RUN dpkg --add-architecture arm64 && apt-get update -qq \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
      gcc-aarch64-linux-gnu libc6-dev-arm64-cross pkg-config \
      libasound2-dev:arm64 libopus-dev:arm64 \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add $TARGET_TRIPLE
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    PKG_CONFIG_ALLOW_CROSS=1 \
    PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig \
    PKG_CONFIG_SYSROOT_DIR=/
EOF
fi

echo "→ Building brumm $BRUMM_BUILD_ID for $TARGET_TRIPLE"
mkdir -p "$CROSS_DIR/target" "$CROSS_DIR/registry"
"$CONTAINER" run --rm \
    -v "$REPO_DIR":/src:ro,z \
    -v "$CROSS_DIR/target":/target:z \
    -v "$CROSS_DIR/registry":/usr/local/cargo/registry:z \
    -e CARGO_TARGET_DIR=/target \
    -e BRUMM_BUILD_ID="$BRUMM_BUILD_ID" \
    -w /src "$BUILDER_IMAGE" \
    cargo build --profile dist --target "$TARGET_TRIPLE" -p brumm-app

BINARY="$CROSS_DIR/target/$TARGET_TRIPLE/dist/brumm"
ASSETS="$REPO_DIR/crates/brumm-app/assets"

echo "→ Installing on $TABLET_HOST"
ssh "$TABLET_HOST" 'mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
                    cat > ~/.local/bin/brumm.new' < "$BINARY"
ssh "$TABLET_HOST" 'cat > ~/.local/share/icons/hicolor/256x256/apps/brumm.png' < "$ASSETS/icon.png"
sed "s|^Exec=.*|Exec=/home/__USER__/.local/bin/brumm|" "$ASSETS/brumm.desktop" \
    | ssh "$TABLET_HOST" 'sed "s|/home/__USER__|$HOME|" > ~/.local/share/applications/brumm.desktop'

LOCAL_SUM="$(sha256sum "$BINARY" | cut -d' ' -f1)"
# Rename over the old binary: a running brumm keeps its inode, writing in place would fail (ETXTBSY).
ssh "$TABLET_HOST" "set -e; cd ~/.local/bin
    [ \"\$(sha256sum brumm.new | cut -d' ' -f1)\" = '$LOCAL_SUM' ] || { echo 'checksum mismatch' >&2; rm -f brumm.new; exit 1; }
    chmod 755 brumm.new
    [ -f brumm ] && cp -p brumm brumm.prev
    mv -f brumm.new brumm
    if ldd brumm | grep 'not found'; then echo 'missing runtime libraries (install opus, alsa-lib)' >&2; exit 1; fi
    command -v update-desktop-database >/dev/null && update-desktop-database ~/.local/share/applications || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q --force --ignore-theme-index ~/.local/share/icons/hicolor || true
    if pgrep -x brumm >/dev/null; then echo 'note: brumm is running the old build until it is restarted'; fi"

echo "✓ brumm $BRUMM_BUILD_ID installed on $TABLET_HOST (previous build kept as ~/.local/bin/brumm.prev)"
