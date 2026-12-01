# BEGIN BRIAREUS PYTHON RUNTIME
FROM ghcr.io/astral-sh/uv:python3.13-bookworm-slim AS python-runtime
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 UV_LINK_MODE=copy PYTHONPATH=/app/src
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates gosu netcat-openbsd && rm -rf /var/lib/apt/lists/*
COPY services/hands/radare2/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
COPY services/hands/radare2/pyproject.toml services/hands/radare2/uv.lock ./
RUN uv sync --frozen --no-dev --no-install-project
RUN mkdir -p /var/lib/briareus/control-panel /workspace /browser/profile /home/agent /home/briareus && chown -R 1000:1000 /var/lib/briareus /workspace /browser /home/agent /home/briareus
ENV HOME=/home/briareus
EXPOSE 8000
ENTRYPOINT ["/usr/sbin/gosu", "1000:1000"]
CMD ["/app/.venv/bin/python", "-m", "briareus_service_runtime.asgi"]
# END BRIAREUS PYTHON RUNTIME
# Native engine versions are pinned independently of Briareus source changes.
ARG RADARE2_COMMIT=133aeff15cc6a1f679b8c93bcdc9206f9a411fe3
ARG R2MCP_COMMIT=562c0cf23c42b65b3052f0b294d8778c20facbde
RUN git init /tmp/radare2 && git -C /tmp/radare2 remote add origin https://github.com/radareorg/radare2.git && git -C /tmp/radare2 fetch --depth 1 origin "$RADARE2_COMMIT" && git -C /tmp/radare2 checkout FETCH_HEAD && cd /tmp/radare2 && ./configure --prefix=/usr/local && make -j2 && make install && ldconfig && rm -rf /tmp/radare2
RUN git init /tmp/r2mcp && git -C /tmp/r2mcp remote add origin https://github.com/radareorg/radare2-mcp.git && git -C /tmp/r2mcp fetch --depth 1 origin "$R2MCP_COMMIT" && git -C /tmp/r2mcp checkout FETCH_HEAD && cd /tmp/r2mcp && ./configure --prefix=/usr/local && make -j2 && make install && ldconfig && rm -rf /tmp/r2mcp
# Build the native C++ decompiler against the exact radare2 ABI above.
# No JVM, r2pm update, or user-home plugin installation is needed.
ARG R2GHIDRA_COMMIT=5f5e607bb9cfc8aefbb7a0f21735263716379fec
ARG GHIDRA_NATIVE_COMMIT=c958826f04a63f76c1e2eb517c3a1bbca9045656
ARG R2GHIDRA_ZLIB_COMMIT=51b7f2abdade71cd9bb0e7a373ef2610ec6f9daf
RUN set -eu; \
    fetch_pinned() { \
        git init -q "$1"; \
        git -C "$1" remote add origin "$2"; \
        git -C "$1" fetch --depth 1 origin "$3"; \
        git -C "$1" checkout --detach FETCH_HEAD; \
        test "$(git -C "$1" rev-parse HEAD)" = "$3"; \
    }; \
    fetch_pinned /tmp/r2ghidra https://github.com/radareorg/r2ghidra.git "$R2GHIDRA_COMMIT"; \
    cd /tmp/r2ghidra; \
    fetch_pinned subprojects/ghidra-native https://github.com/radareorg/ghidra-native.git "$GHIDRA_NATIVE_COMMIT"; \
    fetch_pinned subprojects/zlib https://github.com/madler/zlib.git "$R2GHIDRA_ZLIB_COMMIT"; \
    sed -i "s/^revision = 0\.7\.2$/revision = ${GHIDRA_NATIVE_COMMIT}/" subprojects/ghidra-native.wrap; \
    grep -Fx "revision = ${GHIDRA_NATIVE_COMMIT}" subprojects/ghidra-native.wrap; \
    grep -Fx "revision = ${R2GHIDRA_ZLIB_COMMIT}" subprojects/zlib.wrap; \
    ./configure --prefix=/usr/local; \
    LDFLAGS="-Wl,-rpath-link,/usr/local/lib" make -j2; \
    make install; \
    ldconfig; \
    licenses=/usr/local/share/licenses/r2ghidra; \
    install -d "$licenses"; \
    install -m 0644 LICENSE.md LESSER.md COPYING "$licenses/"; \
    install -m 0644 subprojects/ghidra-native/LICENSE "$licenses/ghidra-native.LICENSE"; \
    install -m 0644 subprojects/zlib/LICENSE "$licenses/zlib.LICENSE"; \
    printf 'r2ghidra %s\nghidra-native %s\nzlib %s\n' "$R2GHIDRA_COMMIT" "$GHIDRA_NATIVE_COMMIT" "$R2GHIDRA_ZLIB_COMMIT" > "$licenses/source-revisions.txt"; \
    cd /; \
    rm -rf /tmp/r2ghidra
# Verify native decompilation as the actual runtime user before publishing the image.
RUN set -eu; \
    probe=$(mktemp -d); \
    trap 'rm -rf "$probe"' EXIT; \
    chmod 0755 "$probe"; \
    printf '%s\n' \
        'int briareus_probe(int *row, const int *values, unsigned count) {' \
        '    int total = row[1];' \
        '    for (unsigned i = 0; i < count; ++i) {' \
        '        if (values[i] > 0) total += values[i]; else total -= values[i];' \
        '    }' \
        '    row[0] = count;' \
        '    if (total > 100) return total - 7;' \
        '    return total + 3;' \
        '}' > "$probe/probe.c"; \
    cc -O2 -ffreestanding -fno-stack-protector -fno-pic -fno-pie -nostdlib -no-pie \
        -Wl,-e,briareus_probe -o "$probe/probe" "$probe/probe.c"; \
    gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'e cmd.pdc=?' -c q "$probe/probe" > "$probe/backends"; \
    grep -Fx pdg "$probe/backends"; \
    gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'pdgs' -c q "$probe/probe" > "$probe/languages"; \
    grep -Fx 'x86:LE:32:default' "$probe/languages"; \
    grep -Fx 'x86:LE:64:default' "$probe/languages"; \
    grep -Fx 'ARM:LE:32:v7' "$probe/languages"; \
    grep -Fx 'AARCH64:LE:64:v8A' "$probe/languages"; \
    timeout 60 gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'aaa;pdg @ entry0' -c q "$probe/probe" > "$probe/pseudocode"; \
    grep -q 'return ' "$probe/pseudocode"; \
    grep -Eq 'for \(|while \(' "$probe/pseudocode"; \
    grep -q 'if (' "$probe/pseudocode"; \
    echo 'Native decompiler build smoke passed'
# BEGIN BRIAREUS SOURCE PACKAGES
COPY services/hands/radare2/src/briareus_radare2 /app/src/briareus_radare2
COPY shared/cache/src/briareus_cache /app/src/briareus_cache
COPY shared/contracts/accounts/src/briareus_account_contracts /app/src/briareus_account_contracts
COPY shared/contracts/http-surface/src/briareus_http_surface /app/src/briareus_http_surface
COPY shared/contracts/invocation-events/src/briareus_invocation_events /app/src/briareus_invocation_events
COPY shared/contracts/json-values/src/briareus_json_values /app/src/briareus_json_values
COPY shared/control_panel_client/src/briareus_control_panel_client /app/src/briareus_control_panel_client
COPY shared/hand_runtime/src/briareus_hand_runtime /app/src/briareus_hand_runtime
COPY shared/http_transport/src/briareus_http_transport /app/src/briareus_http_transport
COPY shared/mcp_client/src/briareus_mcp_client /app/src/briareus_mcp_client
COPY shared/python/environment-models/src/briareus_environment_models /app/src/briareus_environment_models
COPY shared/python/environment-parsing/src/briareus_environment_parsing /app/src/briareus_environment_parsing
COPY shared/server/workspace-mount/src/briareus_server_mount /app/src/briareus_server_mount
COPY shared/service_runtime/src/briareus_service_runtime /app/src/briareus_service_runtime
COPY shared/services/catalog/src/briareus_service_catalog /app/src/briareus_service_catalog
COPY shared/services/discovery/src/briareus_service_discovery /app/src/briareus_service_discovery
COPY shared/telemetry/src/briareus_telemetry /app/src/briareus_telemetry
# END BRIAREUS SOURCE PACKAGES
ENV ASGI_APP=briareus_radare2.runtime:app
