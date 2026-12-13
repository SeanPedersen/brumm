#!/bin/zsh
# Archives the iOS egui app with the shipping Rust profile and uploads it to App Store Connect
# (TestFlight). Needs an Apple account signed in under Xcode's settings and an App Store Connect
# app record for the bundle ID in project.yml.
# Usage: ios-egui/testflight.sh [upload|archive]   (archive: local dry run, nothing leaves the Mac)
set -euo pipefail

cd "${0:A:h}/.."
mode=${1:-upload}
if [[ $mode != (upload|archive) ]]; then
    print -u2 "Usage: ios-egui/testflight.sh [upload|archive]"; exit 2
fi
build_dir=ios-egui/Build
archive=$build_dir/BrummEgui.xcarchive
export_options=$build_dir/ExportOptions.plist
# App Store Connect rejects a build number it has seen before.
build_number=$(date -u +%Y%m%d%H%M)

BRUMM_PROFILE=dist ios-egui/build.sh device
# Unsigned on purpose: signing happens once, at export, and needs no registered device.
xcodebuild archive -quiet -project ios-egui/BrummEgui.xcodeproj -scheme BrummEgui \
    -configuration Release -destination 'generic/platform=iOS' -derivedDataPath $build_dir \
    -archivePath $archive CURRENT_PROJECT_VERSION=$build_number CODE_SIGNING_ALLOWED=NO
print "Archived build $build_number: $archive"
[[ $mode == upload ]] || exit 0

team=$(awk '$1 == "DEVELOPMENT_TEAM:" { print $2 }' ios-egui/project.yml)
cp ios-egui/ExportOptions.plist $export_options
plutil -insert teamID -string "$team" $export_options
xcodebuild -exportArchive -archivePath $archive -exportPath $build_dir/export \
    -exportOptionsPlist $export_options -allowProvisioningUpdates
