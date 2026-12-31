# Deploying Briareus V1 on Coolify

**Source branch:** `v1`. **Deployment model:** independently deployed core applications plus whichever optional Hands are selected for each node, not one global Docker Compose application. Each resource is identified by its [service directory](https://github.com/KobaProduction/Briareus/blob/v1/services) containing `docker-compose.yaml` and generated `docker-compose.coolify.yaml`.

## Topology and isolation

One V1 node contains Control Panel UI, Control Panel API, Gateway and Dependencies (PostgreSQL/Valkey/ClickHouse). Hands are independently deployed and share the selected node's private Coolify Destination/network. External OIDC, native Ghidra MCP, the independent radare2 provider and the private
[`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp)
provider are managed outside these resources. The fork owns its Python
runtime, multi-project manager, image and Watch Paths; it is not a public
MCP application or a Briareus-owned Engine resource. These upstream runtimes
remain prerequisites for their consuming Hands and keep their own deployment
and data ownership. Two V1 nodes have separate public origins, `BRIAREUS_NODE_ID` roles, Destinations, databases, workspaces, browser profiles and volumes.

Gateway is the only public receiver. It proxies `/admin/*`, `/api/*` and each independently connected MCP path. Missing optional Hands do not block the core; an identity-provider outage and a Hand outage are different operational failures.

Do not reuse a Legacy MCP Bridge resource, deleted branch or persistent volume as V1 infrastructure. Do not restart Dependencies when changing only Playwright or the panel. Actual deployment triggers follow each application's saved Coolify Watch Paths, not merely the repository's generated values.

## Main-branch automatic deployment

The canonical production source for both Tambov and Morshansk is branch
`v1` at HEAD. Enable Auto Deploy for every existing V1 application on both
nodes, including optional Hands that are actually installed there.
Validate changes in a local worktree, then integrate them into `v1`.
Normal source publication must not use `[skip cd]` or `[skip ci]`;
owner-directory Watch Paths select the existing resources on both nodes.

Do not silently replace automatic two-node deployment with a manual rollout
on only one node. For an explicitly authorized coordinated cutover requiring
a temporary deployment hold, record the affected resources, restore Auto Deploy
after the cutover and reconcile both nodes with the validated source revision.
Shared build inputs still follow the scoped consumer deployment rules in
[Build inputs and Watch Paths](build-and-watch-paths.md). Do not broaden
Watch Paths to unrelated owners or redeploy unchanged Dependencies.

## Build and configuration procedure

1. Confirm the target node/environment, source commit, existing data/volumes and approved deployment scope.
2. Set the Gateway public origin, `BRIAREUS_NODE_ID`, Gateway-owned identity-provider configuration and private service credential. See [configuration](configuration.md).
3. Use the service-owned Compose file and the generated Coolify entrypoint in each service directory. Ensure all selected resources join the same predefined private network/Destination.
4. Generate or check the deployment catalog, restricted Docker contexts and Coolify entrypoints:

```sh
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --catalog-check
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --check
```

5. Verify in Coolify the saved parser variables, mount/volume identities, resource paths, Watch Paths, route and secret references. Set each resource to its owner directory only; generated Compose does not update saved Coolify settings.
6. Validate affected code and schema. For coordinated Gateway identity updates verify both independent client registrations and protected references before publication. Deploy Dependencies (only if needed), Gateway, API and matching UI per node in that order; verify live revision/health, real browser and authenticated MCP calls. See [OIDC deployment](../oidc.md#machine-authentication-and-deployment).

Owner source: [Core services](../services/README.md), [Hands](../hands/README.md). Template: [`deploy/templates/mcp-service.yaml`](https://github.com/KobaProduction/Briareus/blob/v1/deploy/templates/mcp-service.yaml). For optional standalone local development and the ZITADEL fixture, see [`deploy/README.md`](https://github.com/KobaProduction/Briareus/blob/v1/deploy/README.md) and [database/recovery](database-and-recovery.md).

## Persistence and acceptance

The workspace, Chromium profile and transient transfer storage are distinct external volumes where required; product database/cache volumes remain with Dependencies. Never point a new node at another node's physical volumes. Application rollback is not a database downgrade. Always preserve encrypted records and keys across migrations.

Source checks, green builds and container health are necessary but **not sufficient** for OAuth browser login, MCP refresh/authorization, Playwright-CDP interaction, account resolution, PostgreSQL data or Ghidra tool acceptance. See [test/acceptance levels](testing.md).

## Scope

This document describes the only actively developed V1 deployment model. V2 is a retired experimental prototype; its source and deployment configuration are not maintained. Optional future multi-Node concepts do not authorize deployment changes.
