-- The Gateway writes one versioned row per tool call. Existing volumes
-- acquire the three compressed JSON columns without rewriting old parts.
CREATE DATABASE IF NOT EXISTS briareus_history;
CREATE TABLE IF NOT EXISTS briareus_history.mcp_call_events
(
    node_id LowCardinality(String) CODEC(ZSTD(6)),
    call_id UInt64 CODEC(Delta, ZSTD(6)),
    event_time DateTime64(3, 'UTC') CODEC(Delta, ZSTD(6)),
    hand LowCardinality(String) CODEC(ZSTD(6)),
    tool LowCardinality(String) CODEC(ZSTD(6)),
    trace_id String DEFAULT '' CODEC(ZSTD(6)),
    span_id String DEFAULT '' CODEC(ZSTD(6)),
    outcome LowCardinality(String) CODEC(ZSTD(6)),
    http_status UInt16 CODEC(ZSTD(6)),
    duration_ms Float64 CODEC(ZSTD(6)),
    phase LowCardinality(String) CODEC(ZSTD(6)),
    version UInt8 CODEC(ZSTD(6))
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toDate(event_time)
ORDER BY (node_id, call_id)
TTL toDateTime(event_time) + INTERVAL 30 DAY DELETE
SETTINGS index_granularity = 8192, ttl_only_drop_parts = 1;

ALTER TABLE briareus_history.mcp_call_events
    ADD COLUMN IF NOT EXISTS request_json String DEFAULT '' CODEC(ZSTD(6)),
    ADD COLUMN IF NOT EXISTS response_json String DEFAULT '' CODEC(ZSTD(6)),
    ADD COLUMN IF NOT EXISTS metadata_json String DEFAULT '' CODEC(ZSTD(6));

-- Replays and the processing/completion pair share one logical call.
CREATE OR REPLACE VIEW briareus_history.mcp_metrics_5m
DEFINER = default SQL SECURITY DEFINER AS
SELECT
    toStartOfFiveMinutes(event_time) AS bucket,
    node_id, hand, tool,
    count() AS calls,
    countIf(outcome = 'succeeded') AS succeeded,
    countIf(outcome != 'succeeded') AS errors,
    round(avg(duration_ms), 2) AS avg_ms,
    round(quantileTDigest(0.95)(duration_ms), 2) AS p95_ms
FROM briareus_history.mcp_call_events FINAL
WHERE version >= 2 AND event_time >= now() - INTERVAL 30 DAY
GROUP BY bucket, node_id, hand, tool;
