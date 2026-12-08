# Validation and acceptance — V1

Tests answer different questions; do not treat a single green check as production acceptance.

1. **Source/static:** generated catalog/Dockerfile/Compose consistency, Ruff, strict mypy, Python and UI type/build checks.
2. **Local contracts:** service-owner Python tests, cross-service integration and UI behavior; no Docker needed for the default local suite.
3. **Database:** local tests use explicitly selected SQLite by default; PostgreSQL is separately tested (e.g. native PostgreSQL in CI). SQLite does **not** prove PostgreSQL advisory locks, concurrency or production migration safety.
4. **Deployment:** Coolify saved configuration, real network aliases, persistence, secrets, Watch Paths, image revision and health on the target node.
5. **Consumer acceptance:** authenticated MCP calls, OIDC renewal, browser operations, Git/GitLab account permissions and native analysis backend behavior.

Compose generation, template resolution and portable validation share one native Rust implementation; its tests and generated-file checks are included in the aggregate gate. Install the supported Rust toolchain for the local gate.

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
an aggregate release receipt. The aggregate still runs actual Python
lint/type/complexity checks and compatibility/integration contracts. It builds
the required native Gateway, API and GitLab executables with their owner locks
before the Python integration suite, using Cargo-reported artifact paths;
a missing or failed fixture prevents a release receipt. The Control Panel API
and its database acceptance are native Rust checks, with an additional
mandatory PostgreSQL test for the `postgresql` and `both` modes. Python validators are leaf checks,
not receipt owners. The existing CI selection planner remains transitional.
Do not skip the full suite merely because native checks succeed.

See [test README](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API database modes](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md), [source workflows](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/ci.yaml), and [deployment](deployment.md). Do not claim CI checks or a running container prove browser login or database contents.

## Native implementation language

The binding [AGENTS.md language rule](../../AGENTS.md#implementation-language--mandatory-operator-decision-2026-12-07) prohibits new Briareus-owned Python tooling and test harnesses. The native Compose crate owns deployment auditing and its Rust contract tests. Remaining legacy Python validation is temporary migration debt under [#597](https://github.com/KobaProduction/Briareus/issues/597), not an approved path for new implementation. Retire it only with equivalent or stronger native validation and matching release receipts.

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
