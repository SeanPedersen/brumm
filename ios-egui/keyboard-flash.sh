#!/bin/zsh
# Regression check for the keyboard snapping down and back up when Send is tapped (iOS).
# XCUITest cannot see a sub-second hide/show, so this records the simulator while
# `testKeyboardStaysUpOnSend` runs, then samples the brightness of a strip inside the keyboard in
# every video frame: once the (light) keyboard has been seen, any dark frame is a dip.
# Usage: ios-egui/build.sh simulator && ios-egui/keyboard-flash.sh   (frames: /tmp/shots/flash/)
set -uo pipefail
cd "${0:A:h}/.."
udid=$(xcrun simctl list devices booted | grep -m1 'iPhone 16 (' | grep -oE '[0-9A-F-]{36}')
out=/tmp/shots/flash; mkdir -p $out; rm -f $out/*(N)
xcrun simctl io $udid recordVideo --codec=h264 --force $out/send.mov 2>/dev/null &
rec=$!
sleep 2
xcodebuild test -project ios-egui/BrummEgui.xcodeproj -scheme BrummEgui \
  -destination "platform=iOS Simulator,id=$udid" -derivedDataPath ios-egui/Build \
  CODE_SIGNING_ALLOWED=NO -only-testing:BrummEguiUITests/KeyboardAvoidanceTests/testKeyboardStaysUpOnSend \
  > $out/xcodebuild.log 2>&1
kill -INT $rec; wait $rec 2>/dev/null
# Strip across the keyboard's letter rows (x 5-95 %, y 72-78 %), one gray value per frame.
ffmpeg -loglevel error -i $out/send.mov -vf "fps=30,crop=iw*0.9:ih*0.06:iw*0.05:ih*0.72,scale=1:1,format=gray" \
  -f rawvideo $out/strip.raw -y
python3 - "$out" <<'P'
import sys
out = sys.argv[1]
data = open(f"{out}/strip.raw", "rb").read()
LIGHT = 120       # the keyboard is light gray/white; the dark theme is well under this
MAX_DIP = 30      # frames (1 s at 30 fps): a dark gap between keyboard-up runs shorter than this is a
                  # dip; longer gaps are the keyboard opening, an app relaunch or the end of the test
runs, start = [], None
for i, v in enumerate(data):
    if v >= LIGHT and start is None:
        start = i
    elif v < LIGHT and start is not None:
        runs.append((start, i)); start = None
if start is not None:
    runs.append((start, len(data)))
gaps = [(a[1], b[0]) for a, b in zip(runs, runs[1:]) if b[0] - a[1] < MAX_DIP]
print(f"frames={len(data)} keyboard_runs={len(runs)} dips={[(a, b, f'{(b - a) / 30:.2f}s') for a, b in gaps]}")
sys.exit(1 if gaps else (0 if runs else 2))
P
result=$?
ffmpeg -loglevel error -i $out/send.mov -vf "fps=30,scale=200:-1,tile=12x6" -frames:v 1 $out/contact-sheet.png -y
exit $result
