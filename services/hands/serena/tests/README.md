# Serena Hand native contracts

The production Hand is **Rust-only**. Its native tests cover durable registry,
project isolation, catalog filtering, owner authorization and precise rejected
edit classification. The private multi-project runtime is now independently
owned by [`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp).
No upstream Python supervisor, Dockerfile, wheel downloader or test harness is
kept in the Briareus repository.

The `contract-fixture` tests run real native HTTP/stdio Hand behavior against
the fork's private supervisor in an **isolated disposable workspace and state**.
The upstream Python executable under test is supplied by the fork, not by the
Briareus production image. Select the reviewed checkout explicitly:

```sh
export SERENA_MANAGED_ENGINE_SCRIPT=/workspace/projects/serena-mcp/src/serena/managed_engine.py
cargo test --locked --features contract-fixture --manifest-path services/hands/serena/Cargo.toml
cargo clippy --locked --all-targets --features contract-fixture --manifest-path services/hands/serena/Cargo.toml -- -D warnings
```

GitHub's dedicated `serena.yaml` checks out `KobaProduction/serena-mcp` for
these tests. Fork-owned Python admission and multi-project contracts run in its
own workflow; none of those tests or implementation files live in Briareus.
A synthetic Rust stdio fixture is not proof of real language-server behavior.

For integration, set `SERENA_TEST_WORKSPACE` (defaults to `/workspace`) and
optionally `SERENA_TEST_TEMP_ROOT` to a disposable writable directory beneath
it. Its operator-owned `toolchains/bin` and `toolchains/serena/serena_config.yml`
are read-only; CI provisions a separate fixture. Do not change production
workspace permissions, state volume or trust patterns to make tests pass.

The real upstream symbols/references/edit test additionally requires the
approved, installed executable from the **same reviewed fork revision** and
operator-provisioned language servers:

```sh
SERENA_REAL_COMMAND=/absolute/path/to/serena \
  cargo test --locked --features contract-fixture \
  --manifest-path services/hands/serena/Cargo.toml --test mcp_contracts \
  real_upstream_symbols_references_and_edit -- --ignored --nocapture
```

The real test verifies Rust symbols, cross-crate references, Pyright symbols,
an accepted edit, rejected replacement and project shutdown. Container health,
unit fixtures and repo CI are not production consumer acceptance. The old
Engine must be stopped before starting the fork provider on existing volumes.
