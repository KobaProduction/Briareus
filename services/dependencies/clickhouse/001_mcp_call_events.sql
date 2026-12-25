-- Gateway-owned MCP invocation metadata only. No prompts, arguments, responses,
-- authentication data, user identifiers, or provider payloads.
CREATE DATABASE IF NOT EXISTS briareus_history;
CREATE TABLE IF NOT EXISTS briareus_history.mcp_call_events
(
    node_id LowCardinality(String),
    source_offset UInt64,
    call_id UInt64,
    event_time DateTime64(3, 'UTC'),
    event_type LowCardinality(String),
    hand LowCardinality(String),
    tool LowCardinality(String),
    outcome LowCardinality(String),
    http_status UInt16,
    duration_ms Float64,
    recorded_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(recorded_at)
PARTITION BY toYYYYMM(event_time)
ORDER BY (node_id, source_offset)
SETTINGS index_granularity = 8192;
