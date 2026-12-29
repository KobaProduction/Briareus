# WayLane Hand

Briareus V1 publishes this optional Hand at `/infrastructure/waylane/mcp` through the Gateway. The Hand uses the WayLane REST API with an account-specific `X-Api-Key`. Its private listener, operator API, PostgreSQL schema, discovery and credentials follow the [provider account contract](https://github.com/KobaProduction/Briareus/blob/v1/shared/provider-accounts/README.md). The Control Panel is used for administration only.

## Deployment and enrollment

1. Build this directory's Compose owner from the repository root context. Use the private node network, existing node encryption and service secrets, PostgreSQL, Valkey and environment variables in [Compose](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/infrastructure/waylane/docker-compose.yaml). Do not publish port 8000. Rebuild the Gateway, Control Panel API and UI when introducing this provider.
2. On a new installation run `docker compose run --rm waylane-mcp-hand --provision-empty` once from this directory with the node environment available. This provisions only `waylane_hand` in the shared PostgreSQL database and refuses to activate nonempty staged state. Normal startup does not create, migrate or reset accounts.
3. Start the Hand and verify its private `/health/discovery` identity. In Infrastructure → WayLane add an alias, the HTTPS origin without `/api`, a restricted API key and, optionally, the internal UUID of a disposable test subscription. Use a dedicated WayLane administrator with inheritance disabled on the key. Test the connection and save. The connectivity check uses only `GET /api/admin`. Keep verification enabled and supply a custom root CA if required.
4. Connect an MCP client to the Gateway's published endpoint using the node's OAuth. Call `waylane_accounts` and use the exact returned UUID for `account_id`. Check `waylane_access` before selecting a tool. Account resolution reads the owner's current encrypted record on every call. Disabled accounts fail closed.

## Tools and grants

| Tool | Upstream permission and result |
| --- | --- |
| `waylane_inventory` | Select nodes, groups, hosts, xray or blazecore. Requires read on the corresponding resource. Both core collections use cores.read. Use blazecore with next_offset to page through saved documents and inspect xray_compatible. Xray profile IDs are numeric. |
| `waylane_node_status` | nodes.read. Registration, latest lifecycle operation and independent Xray/BlazeCore desired and observed generations. Check runtime_status, image_version, source_core_id and has_error for Xray even when generations match. |
| `waylane_subscription_find` | subscriptions.read. Internal UUID prefix of 4–32 hex digits, optional WayLane administrator ID. Another owner requires all scope on subscriptions.read and admins.read. A billing account ID and a public feed UUID have different meanings. |
| `waylane_subscription_inspect` | subscriptions.read. Pass the exact UUID or use the account default. Set include_hosts for group and host matching (groups.read, hosts.read), include_devices for device summaries (hwids.read). No feed request. Host eligibility is an estimate based on visible inbound tags. |
| `waylane_node_latency` | nodes.read, nodes.stats, cores.read. Requires a panel implementing the outbound latency endpoint, engine, expected generation, config ID and 1–4 tags. Unavailable on WayLane d578027. ICMP and client reachability are separate checks. |
| `waylane_node_change` | nodes.read plus operator grant and action-specific permission. Choose operation=rename, reconnect or assign_xray. Use confirm=false to review, then confirm=true to execute the exact change. |
| `waylane_diagnose` | subscriptions.read plus an approved device and confirm_device_registration=true. Fetches the current link for the configured test subscription only. Returns recognized Xray or sing-box destinations from fresh JSON. |
| `get_help` | The Hand's [agent guide](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/infrastructure/waylane/src/SKILL.md), tool schemas and per-operation guidance. Use tool=waylane_node_change with the chosen operation. |

## Opt-in profiles

Node mutations and test downloads start disabled. In the account's WayLane policy, grant only the needed operations on each exact node UUID. Select a dedicated subscription in the account before enabling device registration. Configure an optional default device and named aliases. Choose labels without identifiers or secrets, since agents can see those labels.

The private owner API stores the encrypted policy in the Hand's PostgreSQL schema. Updates require the current policy revision and the account's updated_at. Editing an account invalidates previous grants. The Hand rechecks the active account and policy revision immediately before sending a mutation or downloading a feed. Storage errors fail closed. No process restart is required.

For each device configure the account's internal subscription UUID, the exact HTTPS feed origin without a trailing slash, a dedicated HWID, User-Agent and the registration switch. Omit the device argument to use the default. Unknown names fail closed. The separate feed client uses system CA roots, sends no panel key and refuses redirects. A download may register a device, consume a slot or emit a webhook. The Hand never reissues links. It parses supported Xray and sing-box JSON and does not execute downloaded configurations. Live Xray, sing-box and BlazeCore client traffic tests and multi-host workers are outside this version. A parsed route does not establish traffic or balancer member health.

The nodes map grants individual actions per exact node. Rename requires nodes.update, display_name and expected_name. The name comparison is a preflight check and cannot prevent concurrent edits at the panel. Reconnect requires nodes.reconnect and expected_generation. Assign_xray requires nodes.update_core, cores.read, config_id of an Xray-compatible saved document (UUID), expected_revision and expected_generation. Use lowercase operation names `rename`, `reconnect`, `assign_xray`. Never repeat an uncertain write automatically. Reconcile accepted operations with waylane_node_status. Do not grant changes on production until explicitly authorized.

## Agent guidance

The Instructions tab edits the shared Base and individual User layers. Tool schemas, operation choices and get_help use the same published catalog. Operation guidance for waylane_node_change follows its operation selector. Catalog entries describe supported operations. Invocation also requires a current account, WayLane permissions and the relevant owner grants.
