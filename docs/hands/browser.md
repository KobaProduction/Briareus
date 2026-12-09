# Playwright Hand — browser

**Catalog:** `playwright`. **Source:** [Playwright README](../../services/hands/web/playwright/README.md). **Public MCP:** `/web/playwright/mcp`.

One native Rust Hand operates its independent Internal Chromium and explicitly
selected, named External Playwright sessions. Internal is always the default;
External requires `session_id`, selected after the user explicitly mentions
or requests an external browser. The English MCP instruction is editable in
Control Panel and published as the `browser_workflow` prompt and tool descriptions.
A user request to use External is sufficient for Briareus; additional one-shot
administrator approval is not needed while session auto-connect is enabled.

New named sessions grant Read, Navigate, Interact, Developer, Files and Unsafe
Code by default. Operators restrict rights on individual sessions and tabs
through an editable detail dialog in Control Panel. The sessions list is a
table with view/edit and confirmed deletion; deletion releases Briareus's
session connection, never the physical Chrome tabs. Automatic connections are
enabled by default. Operators may disable them and then permit one attempt.

Playwright owns durable session rules in the existing PostgreSQL and records
possible Chrome group attempts in the existing Valkey. Valkey does not
persist an upstream MCP transport, and auto-connect does not bypass Chrome
Extension approval. For browser-side automatic approval the separately
launched `playwright-mcp --extension` upstream must support and be configured
with `PLAYWRIGHT_MCP_EXTENSION_TOKEN`; compatible gray-group resumption
may additionally require `--resume-session --session-name`.

The old unnamed External client and Control Panel lifecycle routes are retired.
Old serialized compatibility metadata is preserved without becoming an active
provider or authority. A missing/stale external tab handle with a restricted
override blocks named-session operations until administrator rebind; the
extension does not expose immutable physical Chrome tab IDs.

The Hand initializes PostgreSQL lazily. Invalid policy or unavailable storage
blocks managed sessions without disrupting Internal Chromium. SigNoz records
bounded named-session MCP routing and attempt stages without URLs, selectors,
credentials or page content. The Browser Operator uses native Chromium CDP;
a Playwright redeploy does not imply restarting Chromium.

See the [source contract](../../services/hands/web/playwright/README.md) for
detailed lifecycle, provider limitations, safety and validation.
