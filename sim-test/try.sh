# Boots the simulator, installs the app and runs the driver.
set -euo pipefail
mkdir -p out
# The Xcode the app is built with too, and one duoctl is tried with.
export DEVELOPER_DIR="$(ls -d /Applications/Xcode_27.2*.app | sort -V | head -1)/Contents/Developer"; xcodebuild -version
tar -xf Submarine.app.tar
if [ "$STRIP" = yes ]; then
  /usr/libexec/PlistBuddy -c 'Delete :UIApplicationSceneManifest' -c 'Delete :UIUserInterfaceStyle' Submarine.app/Info.plist
  codesign -f -s - --preserve-metadata=entitlements Submarine.app
fi
plutil -p Submarine.app/Info.plist | grep -A14 -E 'UIApplicationSceneManifest|UIUserInterfaceStyle' || echo "no scene manifest, no fixed style"
xcrun simctl list runtimes; xcrun simctl list devicetypes | grep -i duo || true
# There can be two iOS 27.2: one is for the iPhone Duo alone. The order differs by machine.
UDID=""
for RT in $(xcrun simctl list runtimes -j | python3 -c 'import json,sys,os
for r in json.load(sys.stdin)["runtimes"]:
    if r["version"].startswith(os.environ["RUNTIME"]) and r["platform"]=="iOS": print(r["identifier"])'); do
  UDID="$(xcrun simctl create sim-test "$TYPE" "$RT" 2>/dev/null)" && break || UDID=""
done
[ -n "$UDID" ] || { echo "::error::no iOS $RUNTIME takes an $TYPE"; exit 1; }
export UDID; echo "$TYPE $RT $UDID"
xcrun simctl boot "$UDID"; xcrun simctl bootstatus "$UDID" -b | tail -3
xcrun simctl ui "$UDID" appearance dark || true
xcrun simctl install "$UDID" Submarine.app
(mkdir -p mod && cd mod && npm init -y >/dev/null && npm install --ignore-scripts --no-audit --no-fund ssh2@2.0.0)
ssh-keygen -q -t ed25519 -N '' -f hostkey
export DUOCTL="$PWD/duoctl/skills/duoctl/scripts/duoctl" MODULES="$PWD/mod" HOSTKEY="$PWD/hostkey" VARIANT="$NAME"
chmod +x "$DUOCTL"
xcrun simctl spawn "$UDID" log stream --style compact --predicate 'process == "Submarine" AND (eventType == logEvent) AND (messageType == error OR messageType == fault)' > out/app.log 2>&1 & LOG=$!
node sim-test/run.mjs "$PHONE" out || echo "::error::the driver failed"
kill $LOG || true; tail -c 200000 out/app.log > out/app-tail.log; rm out/app.log
cp ~/Library/Logs/DiagnosticReports/Submarine* out/ 2>/dev/null || true
