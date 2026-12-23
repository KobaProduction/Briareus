# Grafana policy contract
Grafana-owned typed policy and lightweight catalog projection for Grafana Hand and its
Control Panel administrator. This crate owns no persistence or HTTP client. Grafana Hand owns the policy and the management endpoint; the panel is its typed client.
The catalog contains tool name, category, conservative read-only annotation and
declared discovery dependencies, not full MCP schemas. The native Hand checks
the entire projection against its registered tools and upstream inventory on
startup; changed capabilities require updating this catalog and its contract
tests. Module membership controls discovery: every read/write method in an enabled
module appears in the MCP catalog, while every method in a disabled module
disappears. Per-tool execution exclusions and write permissions do **not**
control discovery. Invocation authority is checked separately using the
current owner policy, including per-tool `deny` / `ask` / `allow` overrides.
The UI preview is advisory; the Hand enforces current authority. The current policy has one required `default_write_permission: deny / ask / allow` and mandatory per-tool overrides, exclusions and inline preferences in every update; the prior pair of boolean write flags and partial payloads are unsupported. Database owner schema v1 is converted once to strict v2 without a runtime fallback. The generic `deny / ask / allow` decision and separation of module visibility from invocation are provided by [`shared/tool-permissions`](../../shared/tool-permissions/README.md); Grafana supplies its own catalog, per-tool overrides, owner policy, dependencies and consent. The 15/30/60-minute inline option is a chat-agent work window, not a server permission. Existing account resolution and audit ownership transfer remains tracked in #594.
