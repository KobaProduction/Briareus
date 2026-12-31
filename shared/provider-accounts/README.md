# V1 external provider accounts

This is a reusable Rust library, not a new service or a separate database.
Provider Hands use the node's shared PostgreSQL database with distinct schemas:
`waylane_hand`, `coolify_hand`, `github_hand`, `gitlab_hand`, `grafana_hand` and `signoz_hand`.
A trusted `ProviderHand` identity selects the schema and private endpoint.
Grafana's tool-policy tables remain a separate Hand-owned policy concern.

The `briareus-provider-accounts` crate contains typed account metadata,
encrypted credential persistence, provider verification and private
administration. It does not implement human/OIDC login or provide a separately
deployed database/service. `ProviderHand` denotes the fixed service owning a
provider account schema and private endpoint, not the human owner of an account.

The PostgreSQL `owner_accounts` table and private HTTP
`/internal/owner-accounts/v1` prefix are current storage/wire contracts.
Rust package and symbol names do not change those contracts.

## Adding a provider

Implement `AccountAdapter` in the Hand. Define its stable provider ID, accepted public fields, allowed authentication methods, relative verification path and response checks. The [GitHub adapter](../../services/hands/svc/github/src/accounts.rs) distinguishes user tokens and GitHub Apps. The [WayLane adapter](../../services/hands/infrastructure/waylane/src/accounts/adapter.rs) checks the API key's administrator response. Neither adapter receives the raw credential. Keep additional settings, permissions and migrations in the owning Hand.

For a new Hand, register a static adapter in trusted startup code. The provider ID `fixture-cloud` determines both the schema and the private host.

```rust
let owner = ProviderHand::register(
    &FixtureCloud,
    "ext_fixture_cloud_hand",
    "fixture-cloud-mcp-hand",
)?;
let store = ProviderAccountStore::from_env(owner).await?;
let router = provider_accounts_router(store, service_token)?;
```

See the [executable fixture](../../tests/fixtures/provider-extension/mod.rs) for tenant validation and revision checks. Use only a private listener. Discovery grants no account-management privileges. Changes to shared code require a reusable need and an explicit list of affected consumers from the [build audit](../../docs/operations/build-and-watch-paths.md).

The optional public `settings` object accepts at most 8 KiB. It is rejected by default. Implement `valid_settings` using `typed_settings::<OwnerSettings>()` and an explicitly public `#[serde(deny_unknown_fields)]` type. Never include a key, credential or device identifier requiring encryption. A change to these settings requires a new credential. Opt into `verify_on_write` to validate a supplied credential before upsert.

Return an append-only slice of static SQL from `migrations`. The library applies it in the owner schema under a PostgreSQL initialization lock, with a checksum per revision. A modified migration, downgrade or failed statement stops startup. Keep migrations transaction-safe. For owner policy data, mount private routes using `provider_accounts_router_with_routes`. Use `begin_policy` to lock the current account and `seal_policy`/`open_policy` to bind encrypted snapshots to its revision.

## Storage and authority

- `from_env` initializes only an absent schema for registered extensions and WayLane under a transaction lock. Existing staged accounts stay inactive. GitHub keeps its current schema and uses `from_adapter` to bind its verification policy.
- `ProviderAccountStore::new` opens the exact Hand schema for runtime use; it
  does not create, silently adopt or reset missing state.
- `ProviderAccountStore::prepare_empty` is an explicit schema-provisioning or
  migration operation, never a startup fallback.
- All provider stores and the Control Panel API use the approved node-level
  `BRIAREUS_ENCRYPTION_KEY`. This is a shared cryptographic trust boundary,
  **not** shared SQL authority. The configured PostgreSQL principal and fixed
  `search_path` separate application queries by convention, not by PostgreSQL
  privileges; compromise of the shared principal remains a node-wide risk.
- Account identity, alias, enabled state, revision, timestamps and provider
  metadata are validated typed values. Credentials are encrypted at rest and
  never returned by public metadata or private HTTP responses.
- `AccountDirectory::sources` returns public metadata only. Credential
  resolution reads the selected Hand's schema at operation time. Disabled,
  revoked or invalid accounts fail closed; updates and revocations are
  revision-checked.
- Provider mutation policies remain with their enforcing Hands. This library
  does not create a central policy authority or make the Panel a credential
  broker for MCP calls.

## Private management HTTP contract

The Hand mounts `provider_accounts_router(store, service_token)` only on its
private listener and network, never on Gateway's public MCP router. The router
binds to the fixed Hand identity and canonical private host, validates the
service bearer with constant-time comparison, rejects invalid/duplicate
Authorization headers, applies `Cache-Control: no-store` and bounds JSON
request bodies. It never returns plaintext or encrypted credentials.

Prefix: `/internal/owner-accounts/v1`.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/state` | Whether the Hand store is active and its generation |
| GET | `/manifest` | Staged account count and digest of public metadata; no credential |
| POST | `/stage` | Stage a typed account record for explicit provisioning |
| POST | `/activate` | Activate a matching complete manifest |
| GET | `/accounts` | Active public account metadata |
| PUT | `/accounts/{id}` | Revision-checked create/update |
| POST | `/accounts/{id}/revoke` | Revision-checked durable revocation |
| POST | `/verify-candidate` | Verify a supplied credential on the owning Hand without persisting it |
| POST | `/accounts/{id}/verify` | Bounded provider verification result |
| GET/PUT | `/git-policy` | GitHub/GitLab Hand-owned mutation policy |
| GET/PUT | `/signoz-policy` | SigNoz Hand-owned alert-mutation policy |
| GET/PUT | `/accounts/{id}/waylane-policy` | WayLane node grants and approved device profiles. GET exposes only HWID presence. PUT requires the account timestamp and policy revision. |

Provider URLs, keys, credentials and SQL errors are never copied into error
bodies. Invalid changes fail validation; stale revisions conflict; missing
accounts return explicit errors; unavailable state fails closed. All routes
require private service authorization, including state and manifest reads.
Authentication does not authorize exposing these endpoints through Gateway.

## Control Panel administration client

`ProviderAccountAdminClient::new(owner, private_token)` is a fixed-destination
HTTP client for the selected Hand's private Compose hostname and
`/internal/owner-accounts/v1` routes. It cannot forward a caller-provided URL,
provider `base_url`, arbitrary path, redirect or proxy. Requests have bounded
deadlines; responses are size-limited and validated against the exact Hand
identity. The Panel uses this client to administer account metadata, encrypted
credentials and supported provider policies through the selected Hand. It does
not connect to another Hand's PostgreSQL schema or resolve credentials for an
MCP invocation.

## Validation

Test exact Hand/schema binding, encrypted-at-rest round trips, no-secret
responses, missing/inactive schema, disabled/revoked accounts, stale revisions,
provider verification failures and fixed-destination HTTP restrictions. Use
local disposable PostgreSQL fixtures; never mutate production provider
accounts to prove a source contract. A shared-library change requires checking
its actual Hand and Panel consumers, not rebuilding unrelated services.
