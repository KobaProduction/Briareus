-- Use clickhouse-client with the local briareus_metrics profile.
SELECT
    bucket AS utc,
    sum(calls) AS calls_total,
    sum(errors) AS failed,
    round(sum(avg_ms * calls) / sum(calls), 1) AS mean_ms,
    bar(calls_total, 0, max(calls_total) OVER (), 28) AS volume
FROM briareus_history.mcp_metrics_5m
WHERE bucket >= toStartOfFiveMinutes(now() - INTERVAL 1 HOUR)
GROUP BY bucket
ORDER BY bucket
FORMAT PrettyCompact;

SELECT hand, tool, sum(calls) AS calls_total, sum(errors) AS failed,
    round(100 * sum(errors) / sum(calls), 1) AS error_pct,
    max(p95_ms) AS worst_5m_p95_ms
FROM briareus_history.mcp_metrics_5m
WHERE bucket >= now() - INTERVAL 1 DAY
GROUP BY hand, tool
ORDER BY calls_total DESC, hand, tool
LIMIT 20
FORMAT PrettyCompact;
