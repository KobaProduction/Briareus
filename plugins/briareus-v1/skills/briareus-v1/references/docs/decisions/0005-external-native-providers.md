# ADR 0005: External native providers are not Briareus service owners

**Status: Accepted.** Briareus V1 owns its core services and Rust MCP Hands, not the independently maintained native provider runtimes they may consume.

## Context

Some capabilities depend on substantial upstream engines or tools with their own language, storage, lifecycle and release cadence. Embedding those runtimes in Briareus would duplicate their ownership and couple unrelated service updates.

## Decision

1. Briareus does not maintain a separate `engines/` service family or deployable Engine application.
2. A Hand may use an independently maintained provider, including the Serena provider ([KobaProduction/serena-mcp](https://github.com/KobaProduction/serena-mcp)), Java Ghidra provider ([KobaProduction/ghidra-mcp](https://github.com/KobaProduction/ghidra-mcp)) or radare2 ([KobaProduction/radare2](https://github.com/KobaProduction/radare2)).
3. The Hand owns its public MCP authorization, capability catalog, project selection and routing. The provider owns its native engine/runtime, internal state and release lifecycle. A provider is not another Briareus MCP catalog entry unless it is explicitly exposed as one by its owner.
4. Briareus-owned backend, Hands, CLI and native tooling use Rust. UI uses TypeScript/Vue. External providers may use their own implementation languages; the Server Hand may execute user-owned Python projects without making them Briareus source.
5. Do not copy external provider Compose or runtime configuration into Briareus. Link to the authoritative provider deployment contract and verify its actual consumer requirements.

## Consequences

Removing or replacing a provider affects the consuming Hand and requires an owner-level compatibility decision. Keep provider storage, credentials, native project databases and deployment lifecycle separate from Briareus-owned data. See [Core runtime](../core/runtime.md), [Serena](../hands/semantic.md) and [Analysis Hands](../hands/analysis.md).
