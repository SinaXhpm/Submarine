# Builds Submarine.app for the simulator as apple.yml builds it for a phone, but a debug build
# with page.js in its page and the page allowed to talk to run.mjs on this Mac.
set -euo pipefail
npm ci
cp sim-test/page.js public/simtest.js
node -e '
  const fs = require("fs");
  let h = fs.readFileSync("index.html", "utf8");
  if (!h.includes("<head>")) throw new Error("no <head>");
  fs.writeFileSync("index.html", h.replace("<head>", "<head>\n    <script src=\"/simtest.js\"></script>"));
  const csp = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8")).app.security.csp;
  const open = csp.replace("script-src ", "script-src '"'"'unsafe-eval'"'"' ").replace("connect-src ", "connect-src http://127.0.0.1:8787 ");
  if (!/script-src [^;]*unsafe-eval/.test(open) || !/connect-src http:\/\/127/.test(open)) throw new Error("the policy was not changed: " + open);
  fs.writeFileSync("sim-test/conf.json", JSON.stringify({ app: { security: { csp: open } } }));
'
P=src-tauri/Info.ios.plist
/usr/libexec/PlistBuddy -c 'Add :NSAppTransportSecurity dict' -c 'Add :NSAppTransportSecurity:NSAllowsArbitraryLoads bool true' "$P"
command -v xcodegen >/dev/null || brew install xcodegen
mkdir -p src-tauri/gen/apple/Externals src-tauri/gen/apple/assets
(cd src-tauri/gen/apple && xcodegen generate --spec project.yml)
# --no-sign: no Apple account here, and without it Tauri compiles the app twice.
npx tauri ios build --ci --debug --no-sign --target aarch64-sim --config sim-test/conf.json 2>&1 | tee build.log | grep -vE '^\s*(Compiling|Downloaded|Downloading|Fresh)' | tail -150
APP="$(find src-tauri/gen/apple/build ~/Library/Developer/Xcode/DerivedData -name 'Submarine.app' -type d 2>/dev/null | head -1 || true)"
[ -n "$APP" ] || { echo "::error::no Submarine.app"; find src-tauri/gen/apple/build -maxdepth 4; exit 1; }
echo "$APP"; file "$APP/Submarine"; plutil -p "$APP/Info.plist"
codesign -f -s - "$APP"; codesign -dv "$APP" 2>&1 | head -4
tar -C "$(dirname "$APP")" -cf Submarine.app.tar Submarine.app
# The page in the app: vite.config.ts takes viewport-fit=cover out for iOS.
VIEWPORT="$(grep -o '<meta name="viewport"[^>]*>' dist/index.html)"; echo "$VIEWPORT"
case "$VIEWPORT" in *viewport-fit*) echo "::error::viewport-fit is still in the page for iOS"; exit 1;; esac
