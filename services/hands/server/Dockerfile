# Native Server MCP, preserving the existing project toolchain and volume layout.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/cache/Cargo.toml shared/cache/Cargo.toml
COPY shared/cache/src/lib.rs shared/cache/src/lib.rs
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/lib.rs shared/telemetry/src/lib.rs
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY services/hands/server/Cargo.toml services/hands/server/Cargo.lock services/hands/server/build.rs services/hands/server/
COPY services/hands/server/src/ services/hands/server/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/server/Cargo.toml

# Python/uv remain project tools, not the Server MCP runtime.
FROM ghcr.io/astral-sh/uv:python3.13-bookworm-slim
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates gosu netcat-openbsd util-linux && rm -rf /var/lib/apt/lists/*
COPY services/hands/server/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
RUN mkdir -p /var/lib/briareus/control-panel /workspace /browser/profile /home/agent /home/briareus && chown -R 1000:1000 /var/lib/briareus /workspace /browser /home/agent /home/briareus
COPY --from=build /src/services/hands/server/target/release/briareus-server /usr/local/bin/briareus-server
COPY --from=build /src/services/hands/server/target/release/briareus-toolchain /usr/local/bin/briareus-toolchain
COPY services/hands/server/entrypoint.sh /usr/local/bin/briareus-server-entrypoint
COPY services/hands/server/jvm-cache.sh /usr/local/lib/briareus/jvm-cache.sh
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-server-entrypoint"]
CMD ["/usr/local/bin/briareus-server"]
