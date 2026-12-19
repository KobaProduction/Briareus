#!/usr/bin/env bash
# Only a disposable CI runner. No live browser profile, navigator or control plane.
set -euo pipefail
browser=$(command -v google-chrome || command -v chromium)
test -x "$browser"
profile=$(mktemp -d)
ui_pid="" chrome_pid=""
cleanup() {
  test -z "$chrome_pid" || kill "$chrome_pid" 2>/dev/null || true
  test -z "$ui_pid" || kill "$ui_pid" 2>/dev/null || true
}
trap cleanup EXIT
./node_modules/.bin/vite --host 127.0.0.1 --port 5187 --strictPort \
  --config tests/dashboard-calls-vcs-598.vite.ts >"$profile/vite.log" 2>&1 &
ui_pid=$!
path='http://127.0.0.1:5187/tests/check-dashboard-calls-vcs-598.html?only=calls'
curl --noproxy '*' --silent --fail --retry 20 --retry-connrefused --retry-delay 1 "$path" -o /dev/null
"$browser" --headless=new --disable-background-networking --disable-component-update \
  --no-first-run --no-default-browser-check --remote-debugging-address=127.0.0.1 \
  --remote-debugging-port=9327 --user-data-dir="$profile/chrome" "$path" >"$profile/chrome.log" 2>&1 &
chrome_pid=$!
bun tests/call-details-cdp.ts
