# Database ownership and recovery — V1

## Node database model

Each V1 installation has one shared PostgreSQL database service. It is shared
**infrastructure**, not a shared application authority or one database per
Hand. The Control Panel API, Skills Manager and provider Hands use their own
schemas and owner contracts within that node database. Provider Hands use the
reusable Rust [provider-account contract](https://github.com/KobaProduction/Briareus/blob/v1/shared/provider-accounts/README.md)
with separate Hand schemas; the Panel administers them through authenticated
private APIs and does not read their tables directly.

- **Control Panel API** owns its administrative snapshots and schema metadata.
- **Gateway** owns the durable public MCP invocation journal.
- **Provider Hands** own their provider accounts, encrypted credentials and
  runtime mutation policies in their respective schemas.
- **Skills Manager** owns its imported current-content registry in
  `skills_manager`.
- **Server and Playwright** own their execution/browser policy and operational
  state through their respective Hand contracts.
- **Valkey** carries bounded discovery leases, event delivery and cache/idle
  state; it is not the durable authority for provider accounts or grants.

A common database connection does not authorize one Hand to query another
Hand's schema. SQLite is an explicit lightweight local/test backend where the
owner supports it; it is never an implicit production fallback or a data
migration mechanism.

## Schema changes

Each owner maintains and applies its own schema migrations. A migration is
required only when that owner's actual schema contract changes. Inspect the
current schema and affected consumers, then apply the same V1 release/migration
path to every installed node affected by the change (Tambov/Koba Server and
Morshansk where applicable). Do not create intermediate migrations or a
second database just to stage a change.

A normal application redeploy must preserve existing PostgreSQL state. An
incompatible or failed schema revision must fail closed; never silently reset,
recreate or downgrade persistent tables. Application image rollback does not
reverse a database migration. Prefer a reviewed forward fix; a data restore is
an explicit recovery operation with a demonstrated need.

## Recovery and data protection

Preserve the node's existing database volumes, encryption keys, credentials
and owner data. Before a destructive or otherwise high-risk data operation,
assess the actual affected state, reversibility, consumers and recovery need.
Create a recovery point only when the operation's risk warrants it; routine
code changes and ordinary compatible redeploys do not require backup-on-backup
procedures. Do not retain duplicate migration archives, temporary snapshots or
staging tables after a qualified operation has completed and their recovery
purpose has ended.

Provider credential revocation, provider-side token expiry and local account
state are distinct. An offline node may retain its last applied local state,
but that does not make an expired or revoked provider credential valid. Never
copy secret values into documentation, logs, test output or MCP responses.

## Runtime data lifecycle

Server job output and metadata have a separate retention policy from Project
workspace files. Cleaning jobs must not delete repositories, active work or
another workspace. Browser profiles, downloads and transfer files have their
own lifecycle. Native Ghidra/radare2 project databases remain under their
external provider owners and are not a shared Files directory.

See [Core runtime](../core/runtime.md), [Dependencies](../services/dependencies.md),
[Server](../hands/server.md), [deployment](deployment.md) and
[validation](testing.md).
