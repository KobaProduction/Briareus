# Briareus V1 Github

Independent Github MCP hand. Accounts and authority come from the private Control Panel API; this service does not access the panel database directly.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.

The Dockerfile installs this directory's frozen dependency lock and copies its
owned source plus explicitly consumed shared capability packages. The
Dockerfile-specific ignore file excludes all other repository content.

## MCP workflow guidance

The GitHub Hand includes
`src/briareus_github/skills/github-repository-workflow/SKILL.md`, registered
using FastMCP's experimental Skills extension. Clients supporting
`io.modelcontextprotocol/skills` can request `skills/list`, `skills/get` and
`skill://github-repository-workflow/SKILL.md`. Other clients can access the
same instructions via the `read_project_workflow` tool and `project_workflow`
prompt. The tool description and MCP server instructions also direct agents to
inspect existing Server checkouts before cloning.

Current GitHub checkout code still accepts noncanonical destinations: this
workflow is guidance, **not** a path enforcement boundary. Source policy changes
need separate validation and tests.

The MCP server version uses `git-<12 hex characters>` from the deployed
`SOURCE_COMMIT`, or a `src-<hash>` fingerprint in standalone environments.
This is independent of `pyproject.toml`'s package version.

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

The consolidated public operations are:

- `add_issue_comment` handles top-level comments on issues and pull requests.
- `account_capabilities` optionally accepts a repository; repository-effective
  rights and history policy are returned under its `repository` field.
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
An accepted fork is not proof of Git object readiness. Non-read HTTP requests
use a fresh connection without transport replay. Merge pins the checked head
SHA and, when configured, the reviewed head.
PR/MR creation and merge return advisory cleanup guidance; no implicit branch
deletion is performed by that guidance. Check actual merged state before cleanup.

## Native migration

The owner Dockerfile now builds the native executable with its frozen Cargo
lock and starts it in explicit `--private` mode. Existing Compose service ID,
private DNS alias, workspace volume, account IDs and public path are unchanged.
Python source remains as the comparison baseline until rollout acceptance.
The native provider uses `briareus-git`, `briareus-hand-core` and
`briareus-mcp-runtime`; default/`--local` launch is loopback-only.

`tests/mcp_catalog.json` freezes the 72 Python business-tool contracts.
The native executable implements the full catalog, workflow resources and
prompt. The shared loopback suite checks metadata, Python-derived HTTP replay
cases, selected identity, policy changes and telemetry. This is local fixture
acceptance, not production readiness. See [shared git](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md)
for the remaining cutover gates and test commands.

Run native owner tests with the tracked lockfile:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```
