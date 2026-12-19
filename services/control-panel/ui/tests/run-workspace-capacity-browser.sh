#!/usr/bin/env bash
# Disposable CI runner only; no live browser profile, real authentication or provider.
set -euo pipefail
browser=$(command -v google-chrome || command -v chromium)
test -x "$browser"
profile=$(mktemp -d)
api_pid="" ui_pid="" chrome_pid=""
cleanup() {
  test -z "$chrome_pid" || kill "$chrome_pid" 2>/dev/null || true
  test -z "$ui_pid" || kill "$ui_pid" 2>/dev/null || true
  test -z "$api_pid" || kill "$api_pid" 2>/dev/null || true
}
trap cleanup EXIT
cargo +1.95.0 run --locked --manifest-path ../api/Cargo.toml \
  --features local-ui-dev --bin briareus-local-ui-dev -- 18093 >"$profile/api.log" 2>&1 &
api_pid=$!
for _ in $(seq 1 540); do
  if curl --noproxy '*' --silent --fail --max-time 1 http://127.0.0.1:18093/health -o "$profile/health.json"; then
    break
  fi
  if ! kill -0 "$api_pid" 2>/dev/null; then
    tail -40 "$profile/api.log"
    exit 1
  fi
  sleep 1
done
grep -q '"mode":"local-ui-dev"' "$profile/health.json"
VITE_CONTROL_PANEL_DEV_BACKEND=http://127.0.0.1:18093 CONTROL_PANEL_UI_PREVIEW=false \
  ./node_modules/.bin/vite --host 127.0.0.1 --port 5193 --strictPort >"$profile/vite.log" 2>&1 &
ui_pid=$!
path='http://127.0.0.1:5193/admin/#settings/workspace-capacity'
curl --noproxy '*' --silent --fail --retry 20 --retry-connrefused --retry-delay 1 "$path" -o /dev/null
"$browser" --headless=new --disable-background-networking --disable-component-update \
  --no-first-run --no-default-browser-check --remote-debugging-address=127.0.0.1 \
  --remote-debugging-port=9328 --user-data-dir="$profile/chrome" \
  --proxy-server=http://127.0.0.1:9 --proxy-bypass-list=127.0.0.1 about:blank >"$profile/chrome.log" 2>&1 &
chrome_pid=$!
cdp='http://127.0.0.1:9328'
if ! curl --noproxy '*' --silent --fail --retry 20 --retry-connrefused --retry-delay 1 "$cdp/json/version" -o /dev/null; then
  echo 'Disposable Chromium did not start its loopback CDP listener' >&2
  exit 1
fi
encoded_path=$(bun -e 'console.log(encodeURIComponent(process.argv[1]))' "$path")
curl --noproxy '*' --silent --show-error --fail --max-time 5 -X PUT \
  "$cdp/json/new?$encoded_path" -o /dev/null
if ! bun tests/workspace-capacity-cdp.ts; then
  curl --noproxy '*' --silent --fail --max-time 2 "$cdp/json/list" | bun -e '
    const pages = (await Bun.stdin.json()).filter(target => target.type === "page");
    console.error("Disposable CDP pages: " + pages.map(target => target.url === process.argv[1]
      ? "fixture" : target.url === "about:blank" ? "blank" : "other").join(","));
  ' "$path" || true
  exit 1
fi
