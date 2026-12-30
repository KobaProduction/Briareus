# Briareus V1 Github

Independent GitHub MCP Hand. Its production runtime resolves accounts
and mutable Git policy from the `github_hand` PostgreSQL schema. It does not
contact Control Panel API or access another Hand's schema to authorize a call.

The [GitHub account adapter](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/svc/github/src/accounts.rs) verifies a user token against
`GET /user`. For a GitHub App it verifies the signed request against `GET /app`
and checks the returned App ID against the configured ID. The
[shared account store](https://github.com/KobaProduction/Briareus/blob/v1/shared/provider-accounts/README.md)
owns credential handling and revision checks. GitHub-specific authentication
changes belong in this Hand.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.

The Dockerfile installs this directory's frozen dependency lock and copies its
owned source plus explicitly consumed shared capability packages. The
Dockerfile-specific ignore file excludes all other repository content.

## MCP workflow guidance

The GitHub Hand embeds `src/skills/github-repository-workflow/SKILL.md`
with its own copy of the publishing skill in `src/skills/source-control-publishing`. The native MCP
runtime publishes the Skill text and manifest as resources, plus the
`project_workflow` prompt and `read_project_workflow` read-only tool.
Clients can read `skill://github-repository-workflow/SKILL.md` without a
separate Skills extension or external workflow repository.

Current GitHub checkout code still accepts noncanonical destinations: this
workflow is guidance, **not** a path enforcement boundary. Source policy changes
need separate validation and tests.

The MCP server version uses `git-<12 hex characters>` from the deployed
`SOURCE_COMMIT`, or a `src-<hash>` fingerprint in standalone environments.
This is independent of the Cargo package version.

## Local publishing guidance

This Hand publishes the shared Briareus-owned `source-control-publishing` Skill
alongside its provider-specific Skill. `read_project_workflow` combines both
texts for clients without Skills support. Actual repository branch policy,
permission checks, canonical Server checkout rules and operator requirements
remain authoritative.

No external workflow repository or build-time Markdown download is required.
Universal Git and multi-agent engineering Skills, when desired, are provided
by the independently installed AI Agent Workflow marketplace.

## Unified provider tools

Public tool names describe operations (`get_file`, `create_repository`,
`create_review`), not internal roles. Only one set of repository/PR/Actions
read tools is published. `account_id` selects the configured GitHub identity
and upstream GitHub permissions enforce access. The independent reviewer
account remains selectable without a duplicate MCP surface. The old
`github_agent_*` and `github_reviewer_*` tool names are not published.

An explicit GitHub `Forbidden` for a selected agent account remains a rejected MCP
operation with the same caller-visible denial, but its telemetry is classified
as `caller_rejected` rather than an application ERROR. This does not bypass
GitHub permissions or conceal transport, unexpected HTTP status or server failures.

The consolidated public operations are:

- `add_issue_comment` handles top-level comments on issues and pull requests.
- `account_capabilities` optionally accepts a repository; repository-effective
  rights and history policy are returned under its `repository` field. For an authenticated
  GitHub App installation, `repository.permissions` also reports
  `repository_creation` and `administration` as observed in the installation
  token response (`unknown` when absent or unrecognized). These are separate
  from the App-wide `provider_permissions` ceiling and do not guarantee that
  the owner permits a new repository. Public fallback and user-token reads
  do not infer installation grants.
- `get_file` and `put_file` accept `encoding="utf-8"` (default) or
  `encoding="base64"`. Reads return `content` or `content_base64`;
  writes use `content` for either encoding.
- `update_pull_branch` accepts optional `method="MERGE"` or `"REBASE"`
  for explicit GraphQL updates; omission preserves the standard REST update.
  Both modes retain the expected-head guard and source mutation policy.

Review threads use the shared `list_review_threads(repository, number, per_page,
cursor)` and `set_review_thread_resolved(repository, number, thread_id, resolved)`
contracts, with `account_id` selecting the identity. Continue with `next_cursor`.
The latter operation verifies the thread belongs to the specified PR before
mutating it. Shared account, checkout, Git transport, issue and CI logic lives
in `shared/git`.

Former separate tool names are removed, not retained as aliases. Refresh
the MCP tool catalog and use the consolidated operations.

## Forks and source-branch retention

Use `fork_repository(account_id, repository, namespace, name)` with an explicit
destination. GitHub enforces source and destination permissions and native visibility.
App installations must cover the source and all destination repositories.
Provisioning failures report the actual HTTP phase, safe request ID and
available rate-limit evidence. Missing source installation is not proof
of a missing public repository; public reads do not authorize a fork.
For user credentials, a different owner is resolved explicitly before
choosing the organization endpoint; another personal account is not
silently substituted. Use an operator-selected authorized credential or
manual fork where the selected App cannot satisfy source/destination rights.
An accepted fork is not proof of Git object readiness. Non-read HTTP requests
are not automatically replayed. Merge pins the checked head
SHA and, when configured, the reviewed head.
PR/MR creation and merge return advisory cleanup guidance; no implicit branch
deletion is performed by that guidance. Check actual merged state before cleanup.

## Local Git identity

GitHub App signatures use the current App bot identity and its provider
user ID; user-token signatures use the authenticated user and the returned
email (or the ID-based GitHub noreply address). A missing user ID cannot
produce a guessed noreply signature.
`authorize_local_git` configures and verifies the default author and committer
in the existing checkout, and returns `git_identity`. The selected account's name
and email in Control Panel → Version Control → Accounts → Edit account override
these metadata defaults when both are configured. Empty fields use the
identity resolved from that account. Authorize before creating commits, and reauthorize existing checkouts
after a policy change; credentials and provider permissions remain independent. See the
[common Git authorization contract](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md#local-git-transport)
for linked-worktree credential scope and safe reauthorization after an MCP reconnect.
Account UUIDs are not pinned to the checkout; every managed push selects and
reauthorizes the current account before using local Git.

## Rust module boundaries

`src/provider.rs` owns GitHub account authority, installation-token lifetime and
selection of read versus write transport. The GitHub Hand's `accounts`, `identity`,
`provision` and `local_git` modules handle capabilities; its account schema
resides in the node's shared PostgreSQL database. Git identities,
repository creation and authorized checkout/push respectively. Read-only
repository operations, CI, issues and reviews stay in their `read`, `ci`,
`collaboration` and `review` modules; each routes to operation-specific handlers
without creating another MCP tool surface. `mutation` owns branch, tag, file,
atomic-commit and PR-branch changes, while `history` owns verified Git DAG
rewrites and ref publication. The provider reuses one repository-installation
lookup across read, account, identity and local Git paths; only a verified
404 on the explicitly public-readable paths permits anonymous/read-only
fallback. Provider-independent DTOs, publishing and transport contracts remain
in `shared/git`, not in another copy inside this Hand.

The native regression fixtures remain in `src/provider/tests.rs`,
`src/provider/read/tests.rs`, the operation-local unit-test modules and the
shared Git HTTP replay suite. Each module split must preserve the public
MCP catalog, selected account, response shape and no-automatic-replay semantics.

## Native runtime and tests

The owner Dockerfile builds the Rust executable from the frozen `Cargo.lock`
and starts it in explicit `--private` mode. Default/`--local` launch is
loopback-only. The Compose service ID, private DNS alias, workspace volume,
account IDs and public path remain unchanged. The provider uses the shared
`briareus-git`, `briareus-hand-core` and `briareus-mcp-runtime` crates.

The immutable JSON test fixtures capture the 72 business-tool schemas,
workflow resources and 57 upstream request/response cases. All provider
regressions execute the native Rust implementation, including policy changes,
revoked account rejection, audit acceptance and local Git authority. The
retired adapter is not needed to run tests. See [shared git](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md).

Run from this owner directory:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```
