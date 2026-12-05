# GitHub and GitLab Hands

**Catalog:** `github`, `gitlab`. **Sources:** [GitHub](../../services/hands/svc/github/README.md), [GitLab](../../services/hands/svc/gitlab/README.md).

The source-control providers expose independent MCP surfaces at `/svc/github/mcp` and `/svc/gitlab/mcp`. Named accounts and encrypted credentials are owned by Control Panel API; Hands request only the explicitly selected account and enforce provider permissions at invocation time. A tool's presence or an account's declared capabilities does not grant permission.

For substantial source work, use the existing canonical checkout with local Git and the authenticated provider credential helper, instead of creating a new clone per task. Other agents use linked worktrees with their own branches. Repository-specific protections and GitHub/GitLab authorization are authoritative; do not assume an ordinary local credential can bypass them.

Both provider Hands expose one role-neutral tool set; GitHub no longer duplicates
`agent` and `reviewer` reads, and GitLab uses the same account-selected model.
The selected `account_id` and provider scopes govern access, not a tool-name prefix.
This is a breaking public MCP tool-name change for callers holding old names.
GitHub also consolidates issue/PR comments, account/repository capabilities,
text/binary file operations and PR branch update methods; see the
[GitHub Hand contract](../../services/hands/svc/github/README.md#unified-provider-tools).

Both provider Hands expose explicit repository/project creation tools. GitHub
`create_repository(account_id, owner, name, private=True, auto_init=False)`
resolves the selected account owner installation (not an existing repository)
and requires upstream repository creation rights. GitLab
`create_project(account_id, name, path="", namespace="", visibility="private")`
uses the authenticated user by default or resolves an exact namespace first.
Both default to private visibility; callers must explicitly choose another
visibility, and inspect remote state before retrying ambiguous creation failures.
GitHub installations restricted to selected repositories may need the newly
created repository added to their installation selection before further writes.

Both Hands expose `fork_repository(account_id, repository, namespace, name)`
for an explicit destination. GitHub retains native fork visibility and requires
an authorized user token or compatible App installations on source and destination
(all repositories on the destination). A different personal destination is not
silently selected by an installation token. GitLab resolves the exact namespace
and requests private visibility. Fork results distinguish acceptance from
readiness; inspect remote state before checkout or retrying an uncertain response.

Creation and fork HTTP errors identify the provisioning phase (identity,
source/destination installation or namespace, installation token, submission)
and include bounded allowlisted request ID and rate-limit observations when
the provider supplies them. A public read fallback is never mutation authority.
A nonzero reported quota does not rule out secondary limits or owner policy;
the provider message is classified only into known fixed categories, never
returned verbatim. Check the exact destination before repeating a potentially
committed mutation. GitLab project metadata excludes runner registration
credentials and raw import URLs/errors; inspect the native provider's private
diagnostics when an accepted import fails. No provider permission is broadened.

PR/MR creation and merge results include advisory source-branch cleanup
guidance. Read a queued MR again to verify completion. Only a confirmed merge
can be considered for cleanup. Neither the reminder nor an ordinary push
automatically deletes a branch. Explicit provider removal parameters and
repository auto-delete settings retain their native semantics.

Native Git Hands remain Rust-only and independently deployable. Publication
uses native Git when Server is absent, or delegates to a compatible Server
toolchain when available. GIT_PUSH_EXECUTOR selects auto (default), native,
or server before a push; a delegated mutation is never replayed through
another executor after an uncertain result. See the
[shared Git transport](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md#local-git-transport) for
hook composition, failure semantics and rollout order.

Provider-specific behavior and tests live with each Hand. [GitHub history and branch-operation contracts](../github-history-surface.md), [GitHub Actions](../github-actions.md), and [workspace policy](../operations/git-and-worktrees.md) provide related procedures. Runtime Git authentication must not be stored in documentation or logs.

## Shared contracts and provider parity

The common capability implementation lives in [`shared/git`](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md):
account caching and projection, local Git authorization and push, shared MCP
registrations and interfaces, issue/comment validation, review-thread pagination,
CI job logs/retry/cancel, file/tag contracts, bounded artifact downloads and
local-first mutation policy. Provider clients implement native REST/GraphQL
operations and retain their provider-specific permissions and data models.
Refresh both MCP catalogs after upgrading; shared schemas use canonical
repository/number/run identifiers, while native-only operations retain their
own fields. See the linked Hand contracts for migration details.

GitLab supports native approvals, review requests, discussions and notes,
reviewer assignment, rebase, draft/ready state, pipelines, jobs, commit
statuses, artifacts, tags and binary files. GitHub and GitLab have equivalent
development workflows but not interchangeable provider data models.
Approval rules and GraphQL actions depend on GitLab tier/version and account
permissions. Use local Git for ref/history operations without a safe native
GitLab endpoint; rebase's expected-HEAD precheck is not atomic.

## MCP-native Briareus guidance

GitHub and GitLab bundle provider-specific Briareus Skills and share a local
`source-control-publishing` Skill in `shared/git/src/skills`. They are available
through MCP Resources and the experimental `io.modelcontextprotocol/skills`
extension (`skills/list` and `skills/get`), plus the `read_project_workflow`
tool and `project_workflow` prompt for clients without Skills support.
They do not fetch external workflow repositories or require a GitHub connection
to read their own instructions.

The shared Skill owns Briareus-specific canonical checkout, account and
publishing behavior. It resolves the actual integration branch (`v1` for
Briareus V1), local credential helpers and effective permissions; user
instructions and branch protections remain authoritative.

General Git, review and engineering methodology is maintained and distributed
independently through the AI Agent Workflow marketplace. It is optional for
operation of these MCP Hands and is not built into their Docker images.

`serverInfo.version` uses the deployed `SOURCE_COMMIT` when valid, otherwise a
deterministic local-source fingerprint. It does not include external workflow
revisions. A new source commit changes deployed metadata only after the Hand
image is replaced. A client must support the MCP Skills extension to discover
Skills automatically; a tool refresh alone does not prove native Skill import.
