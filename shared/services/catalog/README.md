# Shared service catalog

The sole built-in provider catalog is
[`src/briareus_service_catalog/catalog.json`](src/briareus_service_catalog/catalog.json).
Each entry carries a stable service ID, display name and MCP route group.
Python's `ServiceDefinition` and the native `briareus-service-catalog` crate
validate this same file, including reserved route groups and unique IDs.
There is no Gateway-local copy and no generated runtime inventory.
The unsuffixed Analyzer-R identity is retired; inventory consumers exclude it
so a persistent old discovery entry cannot recreate the old MCP endpoint.

Gateway, Control Panel API and native Hand consumers depend on this owner; Python catalog consumers support development tooling and compatibility tests. Runtime
leases and private readiness probes still determine which Hands are available.
Built-in identities take precedence over stale inventory in Gateway and
Control Panel; runtime inventory extends the catalog with unknown providers.
Skills Manager owns the independent `knowledge` group and
`/knowledge/skills-manager/mcp` route.
Catalog inclusion never grants authorization or implies a deployment.
