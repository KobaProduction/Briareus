# Shared packages, discovery and dependency boundaries

The `shared/` tree is a **library tree**, not a fourth runtime subsystem or a separate backend. Services import only the explicit packages they consume. Each image copies only its required owned build inputs; CI derives direct/transitive dependencies from imports and Cargo manifests. Shared libraries and backend tooling/test owners use native Rust; UI validation remains TypeScript/Bun. Issue #597 completed removal of the last Briareus-owned Python sources. Python belonging to an independently maintained upstream provider is outside this tree. The Coolify runtime profile follows each image's actual inputs. Review shared changes against the [generated Watch Paths](../operations/build-and-watch-paths.md).

## Service catalog and discovery

- `shared/services/catalog` protects established routes. Add new Hands through their own identity, Valkey registration and readiness probe. Gateway and Control Panel refresh live candidates on demand after five seconds. Invalid records are skipped individually. Registry failures deny access.
- `shared/hand-required/service-discovery` is the native Rust discovery/lease library consumed by **Control Panel API, Gateway and Hands** (directly or through shared crates); it is not a discovery container. The retired Python discovery implementation and its tests have been removed after native acceptance.
- MCP Hands advertise bounded, environment-scoped leases in the existing Valkey.
- Private readiness/identity metadata and node environment must agree before a provider is treated as connected.
- The UI distinguishes an available Hand from a known-but-unavailable source catalog item.
- This availability mechanism does **not** replace OIDC validation, node-role checks or provider authorization.

## Reuse boundaries

Common transport, caching, telemetry, typed provider-account and HTTP/MCP contracts belong to focused shared libraries. Provider accounts are stored in separate Hand schemas in the node's shared PostgreSQL database through [shared/provider-accounts](https://github.com/KobaProduction/Briareus/blob/v1/shared/provider-accounts/README.md); the Control Panel administers them through authenticated private Hand APIs. Gateway owns the public MCP invocation journal. The accepted [runtime independence contract](runtime.md#runtime-independence-from-control-panel) keeps execution and policy authority with their owners. A Hand never imports another Hand's source implementation or opens another owner's private schema directly.

Runtime variables and special policies belong to the capability that uses them; no omnibus `common` package or root-level runtime that makes independent owners rebuild together. A high-level group name such as `shared/contracts` is a **category**, not permission to Watch/COPY all children.

## Verification

Source imports, build-context generation and directory ownership can be checked with `cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --catalog-check`. They cannot prove the **saved Coolify** Watch Path configuration, live Valkey leases, actual TLS/OIDC authorization or the provider's tool behavior.

See [runtime](runtime.md), [service owners](../services/README.md), [Hands](../hands/README.md), and [build/Watch Paths](../operations/build-and-watch-paths.md).
