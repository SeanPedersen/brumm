#!/bin/zsh
# Builds the egui UI as an iOS staticlib and generates the Xcode project (spike for #31).
# Usage: ios-egui/build.sh [simulator|device]   (then build the scheme in Xcode / xcodebuild)
set -euo pipefail

cd "${0:A:h}/.."
profile=${BRUMM_PROFILE:-dev}
case "${1:-simulator}" in
    simulator) rust_target=aarch64-apple-ios-sim ;;
    device) rust_target=aarch64-apple-ios ;;
    *) print -u2 "Usage: ios-egui/build.sh [simulator|device]"; exit 2 ;;
esac
case $profile in
    dev) cargo_flags=(); out=debug ;;
    release) cargo_flags=(--release); out=release ;;
    *) cargo_flags=(--profile "$profile"); out=$profile ;;
esac

# Opus is built with CMake; its CMakeLists predates CMake 4's minimum policy version.
export CMAKE_POLICY_VERSION_MINIMUM=3.5
IPHONEOS_DEPLOYMENT_TARGET=18.0 cargo build --locked -p brumm-app --lib --target "$rust_target" $cargo_flags
metadata=$(cargo metadata --locked --format-version 1 --no-deps)
cargo_dir=$(print -r -- "$metadata" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
# The app version comes from the Cargo workspace (read by project.yml).
export BRUMM_VERSION=$(print -r -- "$metadata" | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "brumm-app"))')

# Universal links: the web client's host from PUBLIC_URL in the gitignored deploy/.env (the
# core compiles the same URL into invite links, crates/brumm-core/build.rs).
public_url=${BRUMM_WEB_URL:-$(sed -n 's/^PUBLIC_URL=//p' deploy/.env 2>/dev/null || true)}
export BRUMM_LINK_DOMAIN=${${public_url#*://}%%/*}
[[ -n $BRUMM_LINK_DOMAIN ]] || print -u2 "warning: no PUBLIC_URL in deploy/.env, invite links stay brumm://"

mkdir -p "ios-egui/Generated/$rust_target"
cp -c "$cargo_dir/$rust_target/$out/libbrumm_app.a" "ios-egui/Generated/$rust_target/libbrumm_app.a"
xcodegen generate --spec ios-egui/project.yml
