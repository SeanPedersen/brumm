#!/bin/zsh
# Builds Rust for the selected iOS platform and generates the Xcode project.
set -euo pipefail

cd "${0:A:h}/.."
case "${1:-simulator}" in
    simulator) rust_target=aarch64-apple-ios-sim ;;
    device) rust_target=aarch64-apple-ios ;;
    *) print -u2 "Usage: ios/build.sh [simulator|device]"; exit 2 ;;
esac

IPHONEOS_DEPLOYMENT_TARGET=18.0 cargo build --locked -p brumm-ios --lib --target "$rust_target"
cargo build --locked -p brumm-ios --features bindings --bin brumm-swift-bindings
cargo_dir=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')

mkdir -p "ios/Generated/$rust_target"
library="$cargo_dir/$rust_target/debug/libbrumm_ios.a"
"$cargo_dir/debug/brumm-swift-bindings" generate --library "$library" --language swift --out-dir ios/Generated --no-format
cp -c "$library" "ios/Generated/$rust_target/libbrumm_ios.a"
ios/icon.sh
xcodegen generate --spec ios/project.yml
