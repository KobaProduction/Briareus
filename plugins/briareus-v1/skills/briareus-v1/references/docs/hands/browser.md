# Playwright Hand — browser

**Catalog:** `playwright`. **Source:** [Playwright README](../../services/hands/web/playwright/README.md). **Public MCP:** `/web/playwright/mcp`.

One native Rust Hand operates its independent Internal Chromium and explicitly
selected, named External Playwright sessions. Internal is always the default;
External requires `session_id`, selected only after the user explicitly
mentions or requests an external browser. English MCP instructions are editable
in Control Panel and published as the `browser_workflow` prompt and tool descriptions.

The Hand is native Rust, connects directly to Chromium CDP without a Python/Node driver, and never restarts Chromium on a Playwright redeploy. Browser downloads use the shared Server workspace; Chromium profile and transient transfers retain independent storage.

**Agents create sessions**, not Control Panel users. New named sessions grant
Read, Navigate, Interact, Developer, Files and Unsafe Code by default. Creating
new sessions requires a global operator switch, a time-bounded five-minute
window, or explicit user approval via MCP elicitation (if the client supports
it). Reconnecting an existing named session does not consume any creation
grant. On a client without elicitation support, the five-minute window is the
fallback; unsupported consent never silently creates a session.

Control Panel displays its English agent prompt **first**, global creation
permission/window **second** and the existing sessions table **last**.
The sessions table updates from the Hand's namespaced Valkey change events,
forwarded by Control Panel API through its existing authorized realtime
WebSocket via Gateway. Clients reconcile authoritative Hand-owned PostgreSQL
state on each event and reconnect. There are no manual Create/Reload buttons,
full-page loading transitions or polling. Session modal editing retains labels,
rights and tab overrides, and confirmed deletion never closes Chrome user tabs.

Playwright owns durable session rules in PostgreSQL. Valkey transports bounded
session invalidations and records possible Chrome group attempts, but does not
persist an upstream MCP transport. The extension's own browser approval is
independent: automatic approval requires the separately launched
`playwright-mcp --extension` upstream and supported
`PLAYWRIGHT_MCP_EXTENSION_TOKEN` configuration; gray-group resumption may
require `--resume-session --session-name` and a compatible extension after
an unexpected disconnect, but is not the normal lease lifecycle.

**Accepted lifecycle (2026-12-09; partially implemented, not yet accepted in Chrome):** agent work,
Hand-owned `bs_...` browser sessions, long-lived per-session upstream MCP
connections, and browser-visible Chrome groups are distinct identities.
Multiple authorized agents may reuse one managed session without tearing down
its transport; several such upstream clients may share one running local
NPX server. After configurable inactivity and with no operation in flight,
the Hand must safely release **only its own group** while keeping the user's
tabs and the local NPX/Chrome processes running. Simply disconnecting MCP is
insufficient: the extension may retain a gray group. The Hand now stores the configurable external idle policy in a separate
owner table, checks it on the existing idle tick, and reports
`group_release_pending` without closing the upstream connection if Chrome
cannot acknowledge a non-destructive release. An acknowledged scoped
ungroup capability is still missing, so automatic group dissolution must not
be reported as working yet. The [Playwright owner contract](../../services/hands/web/playwright/README.md#browser-lease-versus-agent-work--operator-decision-2026-12-09)
defines the boundary and acceptance cases.

The old unnamed External client and Control Panel lifecycle routes are retired.
The low-level External adapter's policy client no longer accepts a Control Panel
HTTP origin or service token; the integration tests use owner-local SQLite
policy state instead of the obsolete private runtime-settings endpoint.
Old serialized compatibility fields remain readable without becoming active
authority. A missing/stale external tab handle with a restricted override
blocks named-session operations until administrator rebind; the extension does
not expose immutable physical Chrome tab IDs.

The Hand initializes PostgreSQL lazily. Invalid policy or unavailable storage
blocks managed sessions without disrupting Internal Chromium. SigNoz records
bounded named-session routing and attempt stages without URLs, selectors,
credentials or page content. The Browser Operator uses native Chromium CDP;
a Playwright redeploy does not imply restarting Chromium.

See the [source contract](../../services/hands/web/playwright/README.md) for
detailed lifecycle, provider limitations, safety and validation.
