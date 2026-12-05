#!/bin/bash
set -euo pipefail
test "${BRIAREUS_ISOLATED_BROWSER_TEST:-}" = 1
test "${BROWSER_CDP_URL:-}" = http://127.0.0.1:9222
test "${BROWSER_CONTROL_URL:-}" = http://127.0.0.1:9001/RPC2
# Refuse to use existing persistent browser/workspace files.
for p in /browser /workspace; do
    test -d "$p"
    test -z "$(ls -A "$p")"
done
mkdir -p /browser/profile /browser/config /browser/cache /browser/crash /tmp/briareus-browser-transfers
/usr/bin/supervisord -n -c /etc/supervisor/supervisord.conf > /tmp/supervisor-test.log 2>&1 &
owner=$!
trap 'kill -TERM "$owner" 2>/dev/null || true; wait "$owner" 2>/dev/null || true' EXIT
for i in $(seq 1 100); do
  if curl -fsS --max-time 1 http://127.0.0.1:9222/json/version >/dev/null 2>&1; then break; fi
  sleep 0.2
done
curl -fsS --max-time 2 http://127.0.0.1:9222/json/version >/dev/null || { tail -30 /tmp/supervisor-test.log; exit 1; }
if test -x /native-libs/ld-linux-x86-64.so.2; then
    RUST_BACKTRACE=0 /native-libs/ld-linux-x86-64.so.2 --library-path /native-libs /native-test --ignored --nocapture
else
    RUST_BACKTRACE=0 /native-test --ignored --nocapture
fi
