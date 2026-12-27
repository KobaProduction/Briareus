FROM clickhouse/clickhouse-server:25.8@sha256:0152dd511befe6a2c2ef53e930726179669b08116da78500b37c51c96ff5ee77
COPY server.xml /etc/clickhouse-server/config.d/zz-briareus.xml
COPY users.xml /etc/clickhouse-server/users.d/zz-briareus.xml
COPY metrics.sql /opt/briareus/metrics.sql
COPY 001_mcp_call_events.sql /docker-entrypoint-initdb.d/001_mcp_call_events.sql

# ClickHouse persists its expanded XML. Give it only password hashes.
# The upstream entrypoint runs DDL on loopback with a fresh, process-local password.
ENTRYPOINT ["/bin/bash", "-ec", "set -o pipefail; \
    writer=$(printf %s \"${CLICKHOUSE_PASSWORD:?}\" | sha256sum); \
    export MCP_WRITER_SHA256=${writer%% *}; \
    read -r CLICKHOUSE_PASSWORD </proc/sys/kernel/random/uuid; \
    export CLICKHOUSE_PASSWORD; \
    boot=$(printf %s \"$CLICKHOUSE_PASSWORD\" | sha256sum); \
    export MCP_BOOTSTRAP_SHA256=${boot%% *}; \
    exec /entrypoint.sh \"$@\"", "--"]
