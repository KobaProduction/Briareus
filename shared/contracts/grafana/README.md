# Grafana policy contract
Shared typed policy and lightweight catalog projection for Grafana Hand and its
Control Panel administrator. This crate owns no persistence or HTTP client. Grafana Hand owns the policy and the management endpoint; the panel is its typed client.
The catalog contains tool name, category, conservative read-only annotation and
declared discovery dependencies, not full MCP schemas. The native Hand checks
the entire projection against its registered tools and upstream inventory on
startup; changed capabilities require updating this catalog and its contract
tests. The same predicate drives discovery and invocation. The UI preview is
advisory; the Hand enforces current authority. Existing account resolution and audit ownership transfer remains tracked in #594.
