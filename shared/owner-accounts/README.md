# V1 provider-owned account storage — issue #594

This is a reusable Rust implementation, not a new service or a shared database.
Each of the five provider Hands binds a closed Owner identity to its own
PostgreSQL schema: coolify_hand, github_hand, gitlab_hand, grafana_hand,
or signoz_hand. Grafana's existing tool-policy tables are not replaced.

## Storage, authority and handoff

- OwnerStore::prepare_empty is an explicit migration operation, never a
  startup fallback. Runtime uses OwnerStore::new with the exact owner
  search_path. A missing, inactive or corrupt schema cannot resolve accounts.
- The Hand uses its own Fernet key; it does not read Panel encryption keys,
  Panel-owned tables, Panel HTTP endpoints or Valkey authorization caches.
- First freeze legacy Panel account writes, preserve a database and key
  backup, then stage typed accounts with exact UUID, alias, timestamp,
  revision, TLS metadata, commit identity and plaintext credential via a
  separately authenticated private transfer. The owner encrypts the
  credential immediately under its key; plaintext is never returned.
- Stage retries of identical records succeed; conflicting retries fail.
  Sealing requires the exact account count and deterministic complete
  public-metadata digest. A partially imported set stays inactive.
- AccountDirectory::sources returns public metadata only. Every resolve
  hits owner-local durable storage; disabled accounts and invalid keys
  fail closed. OwnerStore::revoke applies revision-checked soft revocation.
- Database roles must be scoped to each Hand schema. There must be no
  blanket permissions to public Panel tables or other owner schemas.

## Current implementation boundary

The private transfer HTTP routes, Panel write fence, administration proxy,
and per-provider cutover are separate unimplemented steps. PostgreSQL
transaction and recovery acceptance runs in the dedicated owner CI workflow
against an isolated Unix-socket cluster; this is not live-data acceptance.
Do not select this store in a live Hand or turn off
the Panel until each stage is verified. This library introduces no
legacy fallback, process feature toggle or implicit production migration.
