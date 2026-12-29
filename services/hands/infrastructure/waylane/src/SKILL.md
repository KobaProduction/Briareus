# WayLane

Call `waylane_accounts`, then `waylane_access` with one exact `account_id`. Use `get_help` with a tool name and optional `operation` to see its published schema and guidance. Never request tokens, HWIDs or signed links. Keep the same account and target throughout the investigation.

## Diagnostics

- Use `waylane_inventory` and `waylane_node_status`. Check the registration, lifecycle operation and each engine's reported state. For Xray check `runtime_status` and `has_error` even when generations match.
- Use `waylane_subscription_find` with 4–32 hex digits from an internal UUID. Searching another administrator's `owner_id` requires all scope for both subscriptions.read and admins.read. Pass the exact UUID to `waylane_subscription_inspect` or use the configured test subscription. Host matches estimate group eligibility only.
- `waylane_diagnose` can register a test device. Obtain consent first. Select an approved device alias or omit it for the default. The response describes parsed routes. Actual traffic through Xray, sing-box and BlazeCore clients remains untested.
- `waylane_node_latency` measures outbound tags from a node only on a compatible panel release. Report the missing endpoint as unavailable. ICMP and end-to-end traffic are separate tests.

## Node changes

Use `waylane_node_change` with one `operation` and `confirm=false` to preview. Preserve the target and preconditions when applying the change with explicit authorization and `confirm=true`.

- `rename` needs the current and new names.
- `reconnect` needs the current operation generation.
- `assign_xray` needs a saved document UUID and revision plus the node's generation. In `waylane_inventory` choose `resource=blazecore` and a document with `xray_compatible=true`. Follow `next_offset` for further pages. Numeric IDs from `resource=xray` identify profiles and cannot select a document.

Never retry a write with an unknown outcome. Reconcile using `waylane_node_status`.
