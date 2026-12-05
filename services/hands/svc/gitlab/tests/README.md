# GitLab native contracts

From the service directory, run `cargo test --locked`. Provider-owned tests
exercise the actual adapter through the shared native MCP runtime, using
local HTTP fixtures. The catalog and workflow JSON files freeze the public
wire contract; the HTTP replay fixtures in `shared/git/tests/reference`
check provider paths, queries, bodies, authorization and structured results.
See [shared Git tests](../../../../../shared/git/README.md). No retired
runtime or live account credentials are required.

Provisioning fixtures cover the actual bounded REST adapter, exact destination,
phase-specific authorization and HTTP rejection diagnostics, and no mutation
replay. Live provider rights and remote resource creation remain distinct
acceptance boundaries.
Project metadata fixtures also verify runner/import-secret omission and failed import readiness.
