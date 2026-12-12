# Canonical SigNoz native image; isolated private MCP service.
# Compile only this Hand and its focused Rust shared dependency.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/lib.rs shared/telemetry/src/lib.rs
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml
COPY shared/provider-accounts/src/ shared/provider-accounts/src/
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY services/hands/observability/signoz/Cargo.toml services/hands/observability/signoz/Cargo.toml
COPY services/hands/observability/signoz/Cargo.lock services/hands/observability/signoz/Cargo.lock
COPY services/hands/observability/signoz/src/ services/hands/observability/signoz/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/observability/signoz/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/services/hands/observability/signoz/target/release/briareus-signoz /usr/local/bin/briareus-signoz
USER 10001:10001
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-signoz"]
