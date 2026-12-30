# Build inputs, Compose and Watch Paths — V1

Each directory under `services/` containing a canonical `docker-compose.yaml` is an independently deployable owner. There is no central deployment registry or per-owner descriptor. Discovery reads the existing Compose service identity and the owner's actual image recipe/manifests. The current catalog is derived from the service-owned Compose directories; do not duplicate its changing size here. Hand images may consume `deploy/templates/mcp-service.yaml` as a build input, not as a deployment owner. Independently managed upstream utilities are outside the public service catalog; the
[`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp)
fork owns its private runtime image, multi-project manager, Compose and Watch
Paths. Briareus owns only the Rust Serena Hand.

## Generating and validating inputs

From the repository root:

```sh
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --catalog-check
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --check
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --check-docs
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --validate-locks
```

The native Compose renderer lives in `scripts/compose-native`. Run the same Cargo command with `--write` instead of `--check` to regenerate the owned Coolify entrypoints. Its integration contracts run with `cargo test --locked --manifest-path scripts/compose-native/Cargo.toml`. No Python generator or compatibility wrapper is used. The same Rust resolver validates the root, generic, generated and fixture Compose entrypoints with `--validate`; use `--validate-docker` for opt-in Docker Compose config conformance without interpolation or environment/path resolution.

When changing actual imports or dependencies, regenerate the relevant owner Dockerfile/Coolify inputs with the native Compose/catalog tooling, review generated changes, then rerun `--check`. Validation of generated files does not update Coolify's saved Application variables or Watch Paths.

Each source owner owns its manifest, frozen dependency lock, Dockerfile and Compose entrypoints. The native Rust Gateway, API and Hands use their owner-specific `Cargo.lock`; the UI uses its own Bun lock. Briareus V1 has no Python source, root Python lock or Python quality environment. Independently maintained upstream providers keep their own toolchains and locks in their own repositories; their source may be selected as an isolated CI contract fixture but is not bundled into Briareus production Hand images. Production installs the **service-owned lock**, not an arbitrary resolution from root development dependencies. Dependency images must not copy shared Briareus application source.

## Watch Paths and isolation

Configure each Coolify resource using its own directory:

- Base Directory: `/services/hands/analysis-r` (example).
- Compose Location: `/docker-compose.coolify.yaml`.
- Watch Paths: `services/hands/analysis-r/**` only.

This is the default `owner` profile. Do not add general shared directories, other services or the repository root. CI separately derives the actual dependency closure from Cargo path dependencies and Compose template references. Shared library/template changes do not trigger directory-only Coolify watches: validate affected consumers, regenerate their owner inputs if necessary, and explicitly deploy only the consumers that need the change. Do not copy shared implementation into each service to trigger builds.

### Opting one resource into scoped watches

The default remains its own directory only. Keep the Coolify export unchanged. To enroll resources, run `audit ROOT SNAPSHOT BASE HEAD --watch-profiles PRIVATE_POLICY.json [--require-complete]` and explicitly select installed application UUIDs in the snapshot. The separate, privately maintained JSON array binds each enrolled row's `uuid`, `base_directory`, numeric `environment_id` and `destination_id`, `git_repository`, `git_branch` and `profile` ("owner", "packaged", "relocation", "folders" or "runtime"). Name every selected resource exactly once; choose "owner" for unchanged resources. Do not store live identifiers in Git. Incorrect, unselected, duplicate or missing bindings are refused. Per-application profile hints inside the Coolify data do not establish trust. The trusted policy must be supplied on each enrolled release audit.

The audit's `watch_expectation.expected_watch_paths` is the canonical ordered text for that source at the exact release SHA. A mismatch remains an error until the exact text is saved in Coolify and independently read back. An unsupported build layout has no approved package list; review it instead of widening a wildcard.

### Runtime image watches

Use the `runtime` profile for a reviewed single-image Rust owner or the Control Panel UI. From the repository root, print proposed Watch Paths with `cargo run --locked --manifest-path scripts/compose-native/Cargo.toml --example runtime_watches`. The output is a proposal keyed by owner directory, without live IDs. It does not update Coolify. Owners without an owner-local Dockerfile, including Dependencies and the separately packaged Chromium provider, need their existing dedicated policies.

For each eligible image, the runtime profile selects the actual local Docker COPY inputs, the Dockerfile and its ignore file, and the deployed `docker-compose.coolify.yaml`. The UI uses its own build context and also watches `.dockerignore`. Shared Cargo sources and contracts are selected per consumer. A README or integration test outside the copied inputs triggers no image build. Rust images and runtime filters exclude `**/tests/**`, `**/tests.rs`, `**/*_tests.rs`, `**/*_tests/**`, `**/acceptance.rs` and `**/acceptance/**`. Keep tests out of executable modules. A path filter cannot distinguish inline test lines from runtime lines in a mixed file. For new unit suites use a separate `tests/` or `*_tests/` directory referenced under `#[cfg(test)]`. A change to a real shared runtime library can affect many owners. Keep CI coverage for test-only changes.

Recalculate on every build recipe or dependency change. Review differences against a fresh export, verify the installed Coolify matcher with positive and negative paths, and bind the profile to the intended application and destination. After saving, read back the ordered rules and compare deployment IDs. Do not copy watches across nodes by name alone. Snapshot and restore the previous exact rules if verification fails. Changes to generic Compose or templates require regeneration of the production entrypoint. A change to a generated production entrypoint selects just that owner.

During the account adapter migration, roll out the six account-owning Hands before the Control Panel API. Confirm that each owner supports `verify-candidate` before enabling credential changes through the updated API.

### Adding a Hand

Keep its identity, account adapter and tools under the new Compose owner. The Hand registers its own lease. Leave protected routes and other owners' Dockerfiles unchanged. Compare the generated runtime rules before and after the addition. Changes confined to the new owner must match zero existing applications. An actual edit to a shared crate must match each consuming image. Review the consumer list before changing a shared interface.

During migration regenerate and verify the saved runtime filters on every node. Remove watches for the deleted JSON inventory. [Discovery](https://github.com/KobaProduction/Briareus/blob/v1/shared/services/catalog/README.md) updates need no image or process replacement. Additional privileged routes can be configured at startup for Gateway and Panel API alone.

### Build cache verification

Each Rust image locks a separate Cargo registry cache and an owner-, toolchain- and architecture-specific target cache. BuildKit retains them on the builder where the build ran. A new builder or cache eviction causes a cold build. The final image receives only the declared artifacts. A repeated identical build should reuse the build layer. On a changed input, Cargo can reuse registry dependencies. The recipes refresh source mtimes on cache misses to protect against stale binaries from older checkouts, so local path crates may recompile. Check with plain BuildKit logs and compare output behavior on a changed input and a rollback. A cache hit alone does not establish a successful release.

### Other supported profiles

The `packaged` profile adds concrete Cargo-dependent inputs actually copied by the owner's Dockerfile; it does not watch dependency README files or unit fixtures outside those copies. Verifying one app never enrolls its neighbors. The explicit local COPY subset requires one service, repository-root context, per-Dockerfile restricted context, no extra build contexts or repository mounts. The owner's own scope is unchanged. For example, a modification inside `shared/service-discovery/src/` affects Appium; an edit to that crate's standalone README or another Hand does not. Negative rules mirror ignored package inputs; retain their order. The owner rule comes last to preserve the established policy for its own directory.

During the reviewed hand-foundation and Grafana/skills contract relocation only, `profile: "relocation"` adds the opposite leaf paths of the five known renames to that app's actual copies. Never use it to predict arbitrary future consumers. Compare the two exact reviewed source paths, move only when both sides agree, and return each resource to `packaged` after the transition. When old and new roots coexist the transition is not endorsed. To roll back, restore the previous exact saved paths **and** the corresponding snapshot profile. UI, Dependencies and external repositories keep their existing separate contracts. Changing the audit does not change or deploy any live app.

The `folders` profile emits only positive `directory/**` patterns. It takes the closest matching checked-in Cargo or contract directory of each actual Docker COPY input in an eligible owner. The watcher is a folder-ownership contract: edits to other tracked contents in the same dependency folder can now rebuild its consumers, even when excluded by Docker. Docker ignores, the repository's secret checks and static quality gates still run unchanged. Do not copy the default owner-only catalog onto an enrolled app.

The grouped `shared/hand-required/**` selector requires the closed physical directory (verified Cargo, Docker COPY and ignore membership for the three crates). Only an owner packaging all three may use it. Appium keeps only runtime/discovery leaf folders and Gateway keeps only discovery. Telemetry and service-specific dependencies stay separate. A path-only release can be distributed without rebuilding Hands; a physical relocation updates owner recipes, so confirm every deployment target before making that source change active. Never switch to a directory that is absent from the source branch.

An exact profile match validates configuration, not delivery. `watch_expectation.net_match` and `introduced_match` distinguish packaged watches from `net_owner_change`, which still means a direct owner change. Range-only, incomplete payload/history, failed or unidentified deployments still require real evidence. Save Watch Paths without deploying and compare the latest deployment before and after each save.

### Deployment isolation verification

[Issue #595](https://github.com/KobaProduction/Briareus/issues/595) tracks
enforcement and production acceptance. For every installed application on
each V1 node, compare the actual saved repository, branch, Base Directory,
Compose Location, Auto Deploy and Watch Paths with its independent owner
contract. Discover owners from source and live resources; do not introduce
a duplicate deployment registry. Independently maintained external providers have their own repository
or private runtime contract; they are not additional Briareus service owners.

For each release compare the full pushed commit range and real changed paths
(including merges, renames, deletions and generated inputs) with the expected
affected owner/dependency closure and actual deploy triggers. A source
filter check alone does not establish correct webhook behavior; correlate
deployment revision, cause and affected resource. Check single-owner,
docs-only, multi-owner, shared-library, and external-provider-only/Hand-only changes.
Shared library changes may legitimately affect many consumers; deploy exactly
those requiring the change, never use broad watches as a shortcut.

An acceptance run must verify both positive and negative cases: intended
applications update and unaffected applications retain their container/image
identity. Do not disable automatic deployments or skip CI/CD to hide false
triggers. Fix verified mismatches without unrelated restarts. Administrative
availability (#588) and runtime independence (#594) are distinct contracts.

### Read-only release audit

Run the native Rust Compose owner audit from a clean checkout at the exact
published release HEAD. It is local validation tooling, not a new deployed
service or scheduled monitor.

```sh
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- \
  audit . .local/deployment-audit.json BASE_FULL_SHA HEAD_FULL_SHA \
  --require-complete
```

The ignored JSON snapshot contains `applications` (safe Coolify application
metadata), `histories` keyed by application UUID, and optional `runtimes`.
Set `inventory_complete` only after enumerating the intended node scope.
Use the observed installed `selected_application_ids` to detect repository
drift; without this scope the audit discovers current Briareus repositories.
Each application supplies repository, branch, UUID, environment/Destination,
Base Directory, Compose Location and Watch Paths; Auto Deploy must be
explicitly verified if the provider omits it. Each history has
`deployments` containing commit, status, is_webhook and is_api fields, and
`complete` only when the release observation interval is fully covered.
Each runtime observation has `before` and `after` arrays of
`{container_id, image_id, revision}` records and `window_verified`, based on actual
node/container evidence. For an expected update, report the full deployed commit SHA in each `after[].revision`. Missing proof leaves the update unverified even when the webhook finished. Never include secret values or raw environment data.

The audit checks the net Git delta and the introduced commit paths separately.
It includes both sides of renames and retains possible range-only matches
after reverts; for merge publication it uses an already-published parent
when available. Range-only matches, provider omissions and shared-dependency
candidates are explicit review items rather than proof of a false trigger.
Cargo metadata and the native Compose resolver supply current-source CI/build dependency candidates;
removed dependency changes and actual runtime image inputs require separate
review. Other repositories (for example independently maintained analysis
providers) require their own owner contracts. The report distinguishes
configuration/trigger mismatches, actual release deployment observations and
unverified evidence; exit 1 means a violation, exit 2 with
`--require-complete` means incomplete evidence. No settings, deployments
or runtime state are changed by the audit.

Use the correct source Build/Base Directory and service-owned generated `docker-compose.coolify.yaml` for Coolify; actual saved values and parser behavior are independently verified. Gateway remains the sole public MCP receiver; Skills Manager independently
owns a distinct webhook-only HTTPS ingress on container port 8001, generated
by `SERVICE_URL_SKILLS_MANAGER_MCP_HAND_8001: /`. Its private MCP/admin port
8000 is not publicly routed. All other internal resources attach to their
node's private Destination/network, not a host-level bridge with exposed
PostgreSQL/CDP ports.

The operator may export a private Watch Path handout with:

```sh
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --catalog-export .local/briareus-v1-coolify/watch-paths.txt
```

That export is ignored local state and should be deleted after use; it is not a source of truth for automatically saved Coolify settings. Do not create extra project clones or persistent ad-hoc workspaces for handouts.

See [deployment](deployment.md), [core sharing](../core/shared-and-discovery.md) and [Git/worktrees](git-and-worktrees.md).

## Native Skills versus MCP image builds

Each relevant Hand includes its own Briareus-specific `SKILL.md` in the source
tree. Its Dockerfile copies that Hand's source and the explicitly consumed
shared runtime. A build does **not** fetch external AI Agent Workflow documents.

The separate GitHub marketplace for AI Agent Workflow publishes reusable
engineering Skills independently. Updating those Markdown instructions does
not require rebuilding any Briareus image. Briareus itself publishes one
project-specific Skill through its own GitHub marketplace. A changed Briareus
MCP implementation or locally bundled provider Skill still requires the usual
scoped Hand build/deploy before the running MCP changes.

[Skills Manager](../hands/skills.md) adds explicit callable discovery and reading
without rebuilding provider images or depending on native client Skill installation.

Skill discovery in ChatGPT and MCP Resources are independent client surfaces;
MCP `skills/list` may succeed even when a user has not installed a marketplace
Skill. Preserve permissions and the live deployment acceptance boundaries.
