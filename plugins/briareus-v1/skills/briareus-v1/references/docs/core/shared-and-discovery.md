# Shared packages, discovery and dependency boundaries

The `shared/` tree is a **library tree**, not a fourth runtime subsystem or a separate backend. Services import only the explicit packages they consume. Each image copies only its required owned build inputs; CI derives direct/transitive dependencies from imports and Cargo manifests. Shared libraries and backend tooling/test owners use native Rust; UI validation remains TypeScript/Bun. Issue #597 completed removal of the last Briareus-owned Python sources. Python belonging to an independently maintained upstream provider is outside this tree. Coolify watches only the owner directory; changes in shared packages require explicit deployment of their consumers.

## Service catalog and discovery

- `shared/services/catalog` owns the single built-in provider catalog JSON and its native Rust consumers (identity, group and MCP path metadata).
- `shared/service-discovery` is the native Rust discovery/lease library consumed by **Control Panel API, Gateway and Hands** (directly or through shared crates); it is not a discovery container. The retired Python discovery implementation and its tests have been removed after native acceptance.
- MCP Hands advertise bounded, environment-scoped leases in the existing Valkey.
- Private readiness/identity metadata and node environment must agree before a provider is treated as connected.
- The UI distinguishes an available Hand from a known-but-unavailable source catalog item.
- This availability mechanism does **not** replace OIDC validation, node-role checks or provider authorization.

## Reuse boundaries

Common transport, caching, telemetry, typed JSON/accounts and HTTP/MCP contracts belong to focused shared packages. Current account persistence, provider secrets and caller audit in Control Panel API are transitional coupling, tracked by [#594](https://github.com/KobaProduction/Briareus/issues/594). Follow the binding [runtime independence contract](runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07): move authority to its capability owners and use focused shared libraries, not a generic management runtime. A Hand never imports another Hand's source implementation or opens another owner's private persistence directly.

Runtime variables and special policies belong to the capability that uses them; no omnibus `common` package or root-level runtime that makes independent owners rebuild together. A high-level group name such as `shared/contracts` is a **category**, not permission to Watch/COPY all children.

## Verification

Source imports, build-context generation and directory ownership can be checked with `cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --catalog-check`. They cannot prove the **saved Coolify** Watch Path configuration, live Valkey leases, actual TLS/OIDC authorization or the provider's tool behavior.

See [runtime](runtime.md), [service owners](../services/README.md), [Hands](../hands/README.md), and [build/Watch Paths](../operations/build-and-watch-paths.md).
