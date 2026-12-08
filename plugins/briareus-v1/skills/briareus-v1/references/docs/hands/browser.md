# Playwright Hand — browser

**Catalog:** `playwright`. **Source:** [Playwright README](../../services/hands/web/playwright/README.md). **Public MCP:** `/web/playwright/mcp`.

A single Playwright MCP supports the internal Chromium dependency and an explicitly configured external Playwright upstream. External mode is a **mode of the same Hand**, not a new top-level Web MCP. The Browser Operator shares the managed persistent browser with this Hand; it is not a separate DevTools MCP deployment.

The Hand is native Rust and connects directly to Chromium's private CDP transport, without a Python/Node driver process. Browser downloads are placed in the shared Server workspace; browser profile and transient transfer volumes remain separate. Playwright holds session state and configurable connection/click deadlines; the independent Dependencies resource owns the running Chromium process and its cgroup limits. A Playwright redeploy need not restart Chromium.

## Unified browser contract

The public catalog contains 29 tools regardless of external connection state. Internal
is the default; External is an explicit routing choice, not a second catalog or a
process-global switch. See the [tool contract and limitations](../../services/hands/web/playwright/README.md#backend-routing)
for connection, page handles, capability discovery and backend-specific behavior.

For named External sessions, see the [session, rights and English-prompt
contract](../../services/hands/web/playwright/README.md#named-managed-sessions-and-english-agent-guidance).
These sessions are selected explicitly by `session_id`, not by a global mode.
The legacy unnamed External connector is retained for compatibility; it does
not inherit managed-session permissions. Managed tab-specific grants keep their
opaque page handles across verified Hand-owned navigation. If an external tab
changes identity without proof of continuity, all agent operations in that
named session fail closed until the administrator rebinds or removes the stale
override. The upstream does not supply immutable physical Chrome tab IDs.

The Hand initializes its existing PostgreSQL policy schema lazily when a
named-session operation first needs it. Invalid persisted policy, unavailable
database or failed schema migration blocks managed-session access with a
specific error and fixed OTLP failure classification; it never broadens
permissions. The administrator's one-shot connection approval is durable in
PostgreSQL and the attempted Chrome connection is recorded in existing node
Valkey. A Hand restart cannot silently mint another Chrome group: disconnected
managed sessions need a fresh operator arm and legacy External creation is
blocked when named sessions exist. Valkey records group history but does not
restore the upstream MCP transport. The V1 RAM-only Valkey can lose its markers
on its own restart, but PostgreSQL grants remain consumed and default to deny.
No additional environment variables are introduced.

SigNoz records "Playwright MCP flow" events and stage spans with a per-call
mcp.flow.id, route (internal, managed, legacy_external), bounded session ID,
tool name, Valkey admission, upstream initialization, catalog/tab-list stages
and final outcomes. No page content, URL, selector or credential is exported. Internal Chromium and the legacy unnamed External connector
remain available independently of managed policy storage. This isolates
policy failures from basic browser availability without a separate feature
flag or new database.

## Failure classification

A blocked click is a caller-action warning when another element intercepts pointer events; the Hand does not force-click through overlays. A disconnected/OOM Chromium, CDP handshake timeout, failed context or transport failure is a **real runtime error**; do not conceal it as caller misuse. Foreground and background reconnects share a single recovery task and bounded backoff; status polling does not initiate attachment. Check Chromium `memory.events` and actual cgroup state before changing timeouts or memory.

See [source settings and behavior](../../services/hands/web/playwright/README.md) and [Chromium dependency](https://github.com/KobaProduction/Briareus/blob/v1/services/dependencies/chromium/README.md). There is no Curl MCP or separate Chrome DevTools MCP.
