# Briareus history: MCP calls (first scope)

ClickHouse is a separate analytical store, initially **only** for public MCP
invocation metadata. The Gateway remains the authorization and audit owner.
The existing durable Gateway journal is retained during migration and is the
replay/outage buffer. No tool execution may depend on ClickHouse availability.

The `mcp_call_events` table stores a bounded, typed projection of public
MCP tool calls reconstructed by the Gateway journal's indexed summary.
`call_id` is the durable Gateway admission offset; `(node_id, call_id)` is
the replay identity.
`ReplacingMergeTree` eventually merges duplicate replays; readers requiring
exactly-once presentation must use `FINAL` or group by that identity. `trace_id` and `span_id` are reserved for the independently verified
end-to-end trace-context contract in Issue #626; they remain empty until
that correlation is implemented and validated. The
schema intentionally excludes arguments, response bodies, actor identifiers,
conversation contents, tokens, firmware and all raw JSON payloads.

Historical agent conversations, messages and contexts are **not** part of this
migration. Future tables must be separate, with their own owners, access
controls, retention and deletion policies.

Do not treat this SQL schema as evidence that ClickHouse is deployed or
connected. A rollout needs an authenticated writer, read-only consumer,
backfill cursor, outage/recovery validation, disk budget, backups, and scoped
migration of the Calls UI. Never cut over or delete the Gateway journal
before historical parity and interruption handling are verified.
