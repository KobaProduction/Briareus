# ADR 0005: Briareus V1 owns core services and Hands, not engines

**Status: Accepted and verified on Tambov (operator decision, 2026-12-08).**

## Context

Briareus V1 previously shipped `engines/serena`, a Briareus-owned Python
supervisor, downloader, Compose image and tests. The Python-to-Rust migration
[#597](https://github.com/KobaProduction/Briareus/issues/597) and Serena
provider cutover [#589](https://github.com/KobaProduction/Briareus/issues/589)
removed this source owner. Earlier #589 acceptance text required a separate
external HTTP/Streamable MCP transport with TLS; its later accepted and deployed
multi-project fork design instead uses a private Unix socket. That older
transport requirement is superseded, not an outstanding release gate.

## Decision

1. **Only four core service owners and optional Rust MCP Hands belong to the
   Briareus V1 service catalog and Compose inventory.** There is no `engines/`
   source family, Briareus-owned Engine service, or public Engine MCP identity.
2. A Hand may depend on a separately maintained native provider. Upstream
   Serena runs under [`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp),
   Ghidra's Java headless workers under [`KobaProduction/ghidra-mcp`](https://github.com/KobaProduction/ghidra-mcp),
   and radare2 under [`KobaProduction/radare2`](https://github.com/KobaProduction/radare2).
   Their application containers, languages, storage, and release lifecycles are
   outside Briareus source ownership and **not counted** as extra V1 Hands/core
   services. Deleting a required provider would disable its Hand; do not remove
   it merely to eliminate the retired Briareus Engine role.
3. For Serena, the independently built fork owns upstream Python, language
   servers and bounded per-project stdio sessions. The Rust Serena Hand owns
   public MCP authorization, registry, project selection and routing. Their
   private communication uses the existing state volume, a Unix domain socket
   and same-UID peer verification. No public second MCP endpoint or extra
   secret is introduced. Preserve existing project registrations and writable
   upstream state; do not run two process owners against the same volume.
4. Briareus V1 contains **zero tracked `.py` files**, no root Python lock or
   Briareus Python CI/test harness. The general-purpose Server Hand may still
   work on users' Python projects. The existing native aggregate Quality Gate
   retains its small Python-source inventory check: it is part of normal Rust
   validation, not a new CI pipeline or enforcement framework. This acceptance
   supersedes #597's earlier prohibition on an additional Rust language guard.

## Consequences and acceptance

The active owner contracts are [Core runtime](../core/runtime.md),
[Serena Hand](../hands/semantic.md), [Analysis Hands](../hands/analysis.md)
and [deployment](../operations/deployment.md). Do not implement the superseded
#589 external HTTP/TLS client solely to satisfy the old checklist. Preserve
native provider authentication, bounded requests, durable jobs, fail-closed
error semantics and real per-project acceptance. Briareus has no owned analysis
Engine Dockerfile. **Source-language acceptance is not image/runtime acceptance:**
its Debian Chromium dependency currently runs Python 3.11 as PID 1 to host
Supervisor's authenticated XML-RPC process-control API. Unlike upstream Serena
or the general-purpose Server toolchain, this is a Briareus-owned infrastructure
runtime dependency and remains to be replaced before claiming Python-free V1
containers. Do not delete the live Supervisor or its persistent browser profile
without a compatible process manager and authenticated lifecycle acceptance.

On 2026-12-08, published `v1` `9762e37a` had zero tracked Python files and no
`engines/serena`, passed the native SQLite aggregate Quality Gate and all eight
GitHub checks. The independent Serena provider and native Serena Hand were
healthy and served a real Rust symbol request. The independent Ghidra provider
and Rust Ghidra Hand were healthy after exact escaping reconciliation, with
37 retained projects and successful Analyzer-G project open, read and close.
These are scoped Tambov evidence; they do not prove every project, tool,
PostgreSQL mode or another V1 node. Runtime independence from Control Panel
continues under [#594](https://github.com/KobaProduction/Briareus/issues/594)
and is **not** implied by this decision.
