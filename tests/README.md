# Briareus V1 native validation

The active test harnesses are implemented in Rust beside their owners under
`services/*/tests`, `scripts/{compose-native,local-native,quality-native,brand-native}`
and the respective Hand crates. Shared behavior and deployment isolation are
exercised with native Rust tests and disposable in-memory/loopback fixtures.

Focused examples (repository root):

```sh
cargo test --locked --manifest-path scripts/compose-native/Cargo.toml
cargo test --locked --manifest-path scripts/local-native/Cargo.toml
cargo test --locked --manifest-path scripts/quality-native/Cargo.toml
cargo test --locked --manifest-path services/gateway/Cargo.toml
```

The `scripts/local-native` suite validates bootstrap, isolated owner Compose,
retired credential rejection, build inputs, safe mounts and image packaging.
The Compose crate owns Coolify topology, inventory, dependency closure and
Watch Paths. Gateway/API cross-process acceptance is implemented in
`services/gateway/tests/native_control_panel_runtime.rs`, and the aggregate
builds actual native Gateway, API and GitLab executables before running it
with the real isolated service processes and RSA/OIDC fixtures. Owner-focused
Rust suites cover deployment boundaries, provenance, skill marketplace,
quality receipts, identity and hand routing without Python glue.

At the final review boundary run the one mandatory aggregate receipt:

```sh
BRIAREUS_TEST_DATABASE_BACKEND=sqlite \
  cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

Pre-commit checks staged Rust; pre-push runs offline static checks without
requiring an aggregate receipt. Full native quality runs on the exact SHA in
the [isolated CI workflow](../.github/workflows/full-quality.yaml). Passing local
checks does not authorize deployment before the exact CI result.
Briareus has no Python sources or root Python quality environment. The
independent `KobaProduction/serena-mcp` fork owns the upstream Python runtime,
its multi-project supervisor, language servers and admission tests. The Rust
Hand's cross-process tests use that explicitly selected external source.

SQLite local acceptance does not prove PostgreSQL. To exercise PostgreSQL,
provide the explicit disposable PostgreSQL binary toolchain and run:

```sh
BRIAREUS_TEST_DATABASE_BACKEND=both \
  cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

Live Coolify deployment, real OIDC client permissions, PostgreSQL state and
consumer MCP acceptance require independent production evidence; see
[operations testing](../docs/operations/testing.md) and
[database tests](../services/control-panel/api/tests/README.md).
