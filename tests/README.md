# Briareus validation

Focused tests live beside their owning service under `services/<owner>/tests`.
Cross-service contracts live in `tests/integration/contracts`, isolated external
identity fixtures in `tests/fixtures`, and reusable harnesses in `tests/support`.

Run one suite from the repository root:

```sh
python tests/run_briareus_contracts.py test_briareus_deployment_boundaries
```

Native Compose rendering and Coolify deployment-model tests run with
`cargo test --locked --manifest-path scripts/compose-native/Cargo.toml`.
The full local quality gate requires Cargo; the optional Docker Python contract
runner remains a separate check for Python-owned code.

At the final review boundary, run the aggregate once:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

The quality-policy crate at `scripts/quality-native` has its own locked
Cargo tests for Git state, fingerprints, backend-specific receipts and
failed validation. The Git hooks only validate a matching native receipt;
Python validators cannot issue it. The aggregate builds its Gateway, API and
GitLab process fixtures before invoking the Python integration suite, and
passes the actual Cargo-reported executable paths to it. Component-only native checks are not
a substitute for the aggregate release receipt.

The default contract runner uses the local frozen development environment
without Docker on every platform. A separate frozen Linux contract image remains
available with `python tests/run_briareus_contracts.py --docker` when Docker
conformance is intentionally requested. A Docker run uses a read-only source
snapshot excluding ignored state, credentials and frontend node_modules.
Product deployments do not depend on either test mode.

## Database acceptance

SQLite is the default local test engine; PostgreSQL is opt-in. Neither requires
Docker to run the normal suite:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
BRIAREUS_TEST_DATABASE_BACKEND=both BRIAREUS_TEST_POSTGRES_MODE=native \
  cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

`sqlite`, `postgresql`, and `both` each earn a separate test receipt. Local
commit and push hooks accept the receipt for the selected backend (SQLite by
default). PostgreSQL-specific acceptance is retained in CI with native PostgreSQL
when database components change. A SQLite receipt **does not** claim Postgres
advisory-lock or transaction-rollback coverage. For native/external test-only
PostgreSQL and backend configuration, see `services/control-panel/api/tests/README.md`.

The former Python Gateway/API runtime integration suite and its issuer fixtures
were retired in favor of `services/gateway/tests/native_control_panel_runtime.rs`.
The aggregate runs this Rust contract against the actual built Gateway/API
fixtures before the remaining Python suite; the dedicated Gateway workflow
also invokes it after building the native binaries.
