# Validation and acceptance — V1

Tests answer different questions; do not treat a single green check as production acceptance.

1. **Source/static:** native service catalog/Dockerfile/Compose consistency, Rustfmt, Clippy, Rust tests, UI type/build checks and independent fork-owned upstream Serena runtime checks.
2. **Local contracts:** service-owned native Rust tests, cross-service Gateway/API/Hand process integration and UI behavior; no Docker needed for the default local suite.
3. **Database:** local tests use explicitly selected SQLite by default; PostgreSQL is separately tested (e.g. native PostgreSQL in CI). SQLite does **not** prove PostgreSQL advisory locks, concurrency or production migration safety.
4. **Deployment:** Coolify saved configuration, real network aliases, persistence, secrets, Watch Paths, image revision and health on the target node.
5. **Consumer acceptance:** authenticated MCP calls, OIDC renewal, browser operations, Git/GitLab account permissions and native analysis backend behavior.

Compose generation, template resolution and portable validation share one native Rust implementation; its tests and generated-file checks are included in the aggregate gate. Install the supported Rust toolchain for the local gate.

Native documentation and per-owner dependency-lock checks are provided by the
existing Rust quality CLI (`--check-docs` and `--validate-locks`); no Python
validator or compatibility launcher is needed.

For the final source review, use the established quality gate:

```sh
BRIAREUS_TEST_DATABASE_BACKEND=sqlite cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

The Server binary's native wire contract uses a **disposable real PostgreSQL**
owner-policy fixture even when other services are tested with SQLite. Provide
`BRIAREUS_TEST_PG_BIN_DIR` (directory containing `initdb` and `pg_ctl`) or
an installed `pg_config` on PATH; no production DB credentials are used.
The native gate owns source/index SHA-256 fingerprints, atomic receipts and
both Git hooks. Receipts from the former Python gate are not accepted.
The hooks require an exact full-suite receipt for the selected database
backend and never bootstrap the Python environment themselves.

For isolated Rust component development, run:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --native-only services/hands/ghidra/Cargo.toml
```

This runs format, Clippy and tests without Python or uv. It does not issue
an aggregate release receipt. The aggregate is native Rust/TypeScript only; the upstream Python runtime,
its private supervisor and its multi-project tests belong to
`KobaProduction/serena-mcp` and are validated in the fork's separate CI.
It builds the required native Gateway, API, GitLab and Server executables with their
owner locks before running native Rust cross-process acceptance using the
Cargo-reported artifact paths; a missing or failed fixture prevents a receipt. The Control Panel API
and its database acceptance are native Rust checks, with an additional
mandatory PostgreSQL test for the `postgresql` and `both` modes. The CI selection planner and local validation receipts are implemented in
native Rust; no Python or uv toolchain is installed by Briareus's main CI.
Do not skip the full suite merely because native checks succeed.

See [test README](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API database modes](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md), [source workflows](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/ci.yaml), and [deployment](deployment.md). Do not claim CI checks or a running container prove browser login or database contents.

## Native implementation language

The binding [AGENTS.md language rule](../../AGENTS.md#implementation-language--mandatory-operator-decision-2026-12-07) prohibits new Briareus-owned Python tooling and test harnesses. The native Compose crate owns deployment auditing and its Rust contract tests. The former Briareus-owned Serena Engine supervisor and Python sources were
transferred to the external `KobaProduction/serena-mcp` fork as a separately
versioned multi-project provider. The source migration [#597](https://github.com/KobaProduction/Briareus/issues/597)
is evidenced by the published zero-Python V1 source tree, native aggregate receipts,
GitHub CI and external provider/Hand acceptance on Tambov. The native gate's
small Python-source and packaging inventory check is part of existing
validation, not a separate Python or CI framework. This source/CI result does
**not** certify Python-free container images: the current Debian Chromium
container in the Dependencies owner runs the Python-based Supervisor as PID 1.
A complete runtime acceptance must inspect the running image, process tree,
package inventory and exact browser lifecycle/authorization contract before
removing that dependency. The Server Hand remains a permitted general-purpose
Python/uv tool runner; upstream Serena is separately owned. See
[ADR 0005](../decisions/0005-external-native-providers.md) and the
[Chromium owner](https://github.com/KobaProduction/Briareus/blob/v1/services/dependencies/chromium/README.md).

### Runtime independence and deployment isolation

For the [mandatory runtime independence contract](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07),
acceptance must include an isolated cold start with both Control Panel
applications absent (not merely a short outage with warm caches).
Exercise Gateway authentication and discovery, every enabled Hand's
authenticated reads and authorized fixture mutations, denied/revoked
operations, independent durable state/audit, extended absence and independent
restarts. Confirm administration recovery without data loss or permission
bypass. Test real PostgreSQL migrations and owner-scoped access before
claiming production compliance. Do not stop production resources merely to
perform an isolated test. Track implementation in #594 and coordinated
administrative cutover in #588.

For #595, validate expected versus observed deployment triggers and
unaffected image/container identities on both nodes using the
[Watch Paths owner contract](build-and-watch-paths.md#mandatory-deployment-isolation-verification--operator-decision-2026-12-07).

**Documentation-only changes** should additionally validate all tracked relative links, owner targets, active terminology and consistency with discovered service-owned Compose entrypoints. Avoid deploying services solely to check a documentation update.


### SigNoz validation

The [SigNoz Hand](../../services/hands/observability/signoz/README.md)
has frozen Rust unit tests, direct MCP/provider contracts and adversarial
network, discovery and OTLP checks. The aggregate gate and dedicated Rust
workflow validate different boundaries. Live collector delivery, audit
persistence and authenticated calls require separate deployment acceptance.
