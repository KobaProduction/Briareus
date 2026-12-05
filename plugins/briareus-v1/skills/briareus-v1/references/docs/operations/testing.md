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
BRIAREUS_TEST_DATABASE_BACKEND=sqlite uv run --frozen --no-env-file --group quality python scripts/quality_gate.py --all --tests
```

See [test README](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API database modes](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md), [source workflows](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/ci.yaml), and [deployment](deployment.md). Do not claim CI checks or a running container prove browser login or database contents.

**Documentation-only changes** should additionally validate all tracked relative links, owner targets, active terminology and consistency with discovered service-owned Compose entrypoints. Avoid deploying services solely to check a documentation update.


### SigNoz validation

The [SigNoz Hand](../../services/hands/observability/signoz/README.md)
has frozen Rust unit tests, direct MCP/provider contracts and adversarial
network, discovery and OTLP checks. The aggregate gate and dedicated Rust
workflow validate different boundaries. Live collector delivery, audit
persistence and authenticated calls require separate deployment acceptance.
