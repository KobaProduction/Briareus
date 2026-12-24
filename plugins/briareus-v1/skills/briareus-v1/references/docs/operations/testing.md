# Validation and acceptance — V1

For Control Panel UI changes, follow the binding [local development and browser acceptance procedure](local-ui-development.md) **before** publication. Iterate with local Vite/HMR, an isolated API where relevant and targeted tests. Do not repeatedly run full CI/CD or production deployments to preview visual changes. The final full native release gate and required hooks remain mandatory, not a per-edit feedback loop.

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

### Local checks and the CI release gate

[Pre-commit checks staged Rust](staged-rust.md) offline. Pre-push checks the clean
outgoing tree, first-parent Rust structure ratchet, Hand foundation packaging
and Watch Paths policy, strict native checker Clippy, and affected formatting.
It runs under the offline guard and does not need a local aggregate receipt,
local fixture runner or database. Passing it is not full-suite acceptance.

The [Full native quality workflow](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/full-quality.yaml)
runs the stock aggregate on the exact pushed commit. It prepares locked
dependencies on a disposable GitHub runner, then runs tests with only loopback,
no live-service credentials, and disposable PostgreSQL plus SQLite fixtures.
A namespace, dependency, or test failure fails the job. The existing scoped
`test` and `docker` jobs remain independent; they are not the full-suite result.

When changing a Skill source such as a service README, run
`cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --marketplace`
and then repeat with `--marketplace-check` before committing. Include the
generated changes under `plugins/briareus-v1` and `.agents/plugins/marketplace.json`
in the same commit. If the publisher has to push a correction, it explicitly
runs the isolated suite on that new SHA. The original check keeps its result.

For deployment-sensitive changes, preserve the required release Quality Gate
and verify its result for the exact integrated commit. If the commit changes,
its previous checks do not validate the new revision. A push to `v1` can
trigger Coolify before post-push CI finishes, so distinguish local checks,
CI results and deployment health when reporting release status. Do not change
branch protection or saved deployment settings as part of routine publication.

An explicitly provisioned isolated local runner can still execute the same
suite and produce its own diagnostic receipt:

```sh
BRIAREUS_TEST_DATABASE_BACKEND=both cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --all --tests
```

The Gateway native Server Hand relay fixture needs a disposable PostgreSQL
instance **even in SQLite mode**. Before running the full suite locally,
install the PostgreSQL server and client tools (`initdb`, `pg_ctl`, `postgres`,
`psql`) and set `BRIAREUS_TEST_PG_BIN_DIR` to their absolute executable
directory, or make `pg_config --bindir` available. On Debian/Ubuntu the
PostgreSQL binaries commonly live under `/usr/lib/postgresql/<version>/bin`;
install packages in the **test runner**, not in a production container. The
quality runner checks these prerequisites before expensive builds and fails
with a clear diagnostic if they are missing. GitHub Full native quality
installs and verifies the tools in its isolated runner. Never use production
database credentials.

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

### CI naming and ownership

Service and shared-library validation workflows use the owner name followed
by `CI`: they cover formatting, lint, tests and applicable builds. A
cross-service integration workflow names the participating services.
Publishing and pull request policy workflows name their actual action.
Keep workflow file paths and existing job keys stable where they are used
as external check identifiers. The GitHub Hand's existing required checks
`test` and `docker` remain unchanged: the former validates repository
source and the latter validates Compose entrypoints using the real Docker
Compose parser, without building or deploying production images.

[Server CI](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/server.yaml) covers the Server owner
and its dependencies. The [Server and Control Panel Integration CI](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/server-panel-integration.yaml)
runs only the isolated administrative consumer scenario on changes to
either participant or their dependencies, not the entire Server owner
suite on every API change. This is a test dependency, never a runtime
dependency.

See [test README](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API database modes](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md), [source workflows](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/ci.yaml), and [deployment](deployment.md). Do not claim CI checks or a running container prove browser login or database contents.

## Implementation languages

Briareus-owned backend services, MCP Hands, CLI and native build/test tooling use
Rust. The Control Panel UI uses TypeScript/Vue. External providers retain their
own languages and release lifecycles; the general-purpose Server Hand may run
user-owned Python projects. See [AGENTS.md](../../AGENTS.md) and
[ADR 0005](../decisions/0005-external-native-providers.md).

### Runtime independence and deployment isolation

The runtime-independence contract is **accepted and closed under #594**. In the
agreed acceptance scope, both Control Panel applications were stopped on
Tambov while Gateway and configured Hands remained healthy; selected
authenticated MCP operations continued to work. The operator explicitly
excluded a physical host cold-start and the extended-outage/revocation matrix
from that acceptance. Do not report those scenarios as passed, but do not
reopen them as release blockers or repeat the production outage test without
an explicit request. New code must preserve the accepted boundary: Panel
availability cannot become an MCP execution or authorization dependency.

[#588](https://github.com/KobaProduction/Briareus/issues/588) is a separate
Control Panel API rolling-deployment availability concern.

For #595, validate expected versus observed deployment triggers and
unaffected image/container identities on both nodes using the
[Watch Paths owner contract](build-and-watch-paths.md#deployment-isolation-verification).

**Documentation-only changes** should additionally validate all tracked relative links, owner targets, active terminology and consistency with discovered service-owned Compose entrypoints. Avoid deploying services solely to check a documentation update.


### SigNoz validation

The [SigNoz Hand](../../services/hands/observability/signoz/README.md)
has frozen Rust unit tests, direct MCP/provider contracts and adversarial
network, discovery and OTLP checks. The aggregate gate and dedicated Rust
workflow validate different boundaries. Live collector delivery, audit
persistence and authenticated calls require separate deployment acceptance.

## Native Rust structural-quality budget

The existing native Quality Gate additionally checks first-party Rust function
structure before issuing a release receipt. The check parses tracked Rust files
under `services/`, `shared/` and `scripts/` using `syn`, with no Python tooling,
independent quality service, new environment variable or production dependency.

- Production functions: at most **80 source lines within the body**, structural
  branch/nesting score **20**, nesting depth **4**, and **7** parameters.
- Test functions (including `#[cfg(test)]` modules): at most **160** body lines,
  branch/nesting score **35**, depth **5** and **7** parameters.
- The structural score counts `if`, `match`, loops and boolean conjunctions,
  weighted by nesting; it is a reproducible **AST heuristic**, not Clippy's
  `cognitive_complexity` or SonarQube's metric. Macro-generated behavior is not
  visible without expansion. Run Clippy separately for semantic lints.

Existing violations are explicitly recorded in
`scripts/quality-native/rust-structure-baseline.json`, keyed by source path and
qualified function. The CI and local gate require the recorded figures to
match actual code and reject **new exceptions or increased historical budgets**
compared with the preceding Git revision. A refactor that reduces or removes
an exception must update the baseline to the smaller actual figures; removing
code cannot leave an obsolete whitelist entry. Ordinary small functions need
no baseline entry. Do not regenerate the baseline to conceal new complexity.

From the repository root:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --rust-structure-report
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --rust-structure-check
```

When a verified refactor *reduces* an existing exception, review the exact
function change and regenerate the baseline through the same Rust CLI with
`--rust-structure-baseline` redirected to its tracked JSON file. The native
Git check and GitHub CI still reject increases relative to the prior baseline.
`cargo fmt`, standard strict Clippy and the aggregate Rust/TypeScript tests
remain mandatory; this AST budget complements them rather than replacing them.
