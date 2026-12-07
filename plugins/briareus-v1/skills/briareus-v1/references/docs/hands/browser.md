# Playwright Hand — browser

**Catalog:** `playwright`. **Source:** [Playwright README](../../services/hands/web/playwright/README.md). **Public MCP:** `/web/playwright/mcp`.

A single Playwright MCP supports the internal Chromium dependency and an explicitly configured external Playwright upstream.

The separately installable [Briareus Chrome Groups companion](https://github.com/KobaProduction/Briareus/blob/v1/clients/chrome-groups/README.md)
displays Chrome group ownership locally and can safely remove **only the grouping**
of explicitly enrolled disconnected groups after a grace period. It does
not replace Microsoft Playwright Extension, attach to the debugger, inspect
other clients through MCP, or automatically reconnect a lost upstream session. External mode is a **mode of the same Hand**, not a new top-level Web MCP. The Browser Operator shares the managed persistent browser with this Hand; it is not a separate DevTools MCP deployment.

The Hand is native Rust and connects directly to Chromium's private CDP transport, without a Python/Node driver process. Browser downloads are placed in the shared Server workspace; browser profile and transient transfer volumes remain separate. Playwright holds session state and configurable connection/click deadlines; the independent Dependencies resource owns the running Chromium process and its cgroup limits. A Playwright redeploy need not restart Chromium.

## Unified browser contract

The public catalog contains 27 tools regardless of external connection state. Internal
is the default; External is an explicit routing choice, not a second catalog or a
process-global switch. See the [tool contract and limitations](../../services/hands/web/playwright/README.md#backend-routing)
for connection, page handles, capability discovery and backend-specific behavior.

## Failure classification

A blocked click is a caller-action warning when another element intercepts pointer events; the Hand does not force-click through overlays. A disconnected/OOM Chromium, CDP handshake timeout, failed context or transport failure is a **real runtime error**; do not conceal it as caller misuse. Foreground and background reconnects share a single recovery task and bounded backoff; status polling does not initiate attachment. Check Chromium `memory.events` and actual cgroup state before changing timeouts or memory.

See [source settings and behavior](../../services/hands/web/playwright/README.md) and [Chromium dependency](https://github.com/KobaProduction/Briareus/blob/v1/services/dependencies/chromium/README.md). There is no Curl MCP or separate Chrome DevTools MCP.
