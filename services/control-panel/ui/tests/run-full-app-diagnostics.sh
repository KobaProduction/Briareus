#!/usr/bin/env bash
# Disposable full-app acceptance: no iframe/component fixtures, no operator browser tabs.
set -euo pipefail
browser=$(command -v google-chrome || command -v chromium)
test -x "$browser"
profile=$(mktemp -d)
api_port=18081 ui_port=5191 cdp_port=9327
export BRIAREUS_DIAG_UI_PORT="$ui_port" BRIAREUS_DIAG_CDP_PORT="$cdp_port"
api_pid='' ui_pid='' chrome_pid=''
cleanup() {
  test -z "$chrome_pid" || kill "$chrome_pid" 2>/dev/null || true
  test -z "$ui_pid" || kill "$ui_pid" 2>/dev/null || true
  test -z "$api_pid" || kill "$api_pid" 2>/dev/null || true
  rm -rf "$profile"
}
trap cleanup EXIT
cd "$(dirname "$0")/.."
# Build the feature-gated native rig first; never touch a deployed Gateway or OIDC provider.
cargo build --locked --manifest-path ../api/Cargo.toml --features local-ui-dev --bin briareus-local-ui-dev
../api/target/debug/briareus-local-ui-dev "$api_port" >"$profile/api.log" 2>&1 & api_pid=$!
VITE_CONTROL_PANEL_DEV_BACKEND="http://127.0.0.1:$api_port" ./node_modules/.bin/vite --host 127.0.0.1 --port "$ui_port" --strictPort >"$profile/vite.log" 2>&1 & ui_pid=$!
for _ in $(seq 1 50); do
  if curl --noproxy '*' -fsS http://127.0.0.1:$api_port/health >/dev/null && curl --noproxy '*' -fsS http://127.0.0.1:$ui_port/admin/ >/dev/null; then break; fi
  sleep 0.2
done
curl --noproxy '*' -fsS http://127.0.0.1:$api_port/health >/dev/null
curl --noproxy '*' -fsS http://127.0.0.1:$ui_port/admin/ >/dev/null
url="http://127.0.0.1:$ui_port/admin/#calls"
"$browser" --headless=new --lang=ru-RU --disable-background-networking --disable-component-update \
  --no-first-run --no-default-browser-check --remote-debugging-address=127.0.0.1 \
  --remote-debugging-port="$cdp_port" --user-data-dir="$profile/chrome" "$url" >"$profile/chrome.log" 2>&1 & chrome_pid=$!
bun tests/full-app-diagnostics-cdp.ts
