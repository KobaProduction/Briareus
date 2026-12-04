# Analyzer-G native private MCP service with direct engine routing.
# Compile only this Hand and its focused Rust shared dependency.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/lib.rs shared/telemetry/src/lib.rs
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY services/hands/analysis-g/Cargo.toml services/hands/analysis-g/Cargo.toml
COPY services/hands/analysis-g/Cargo.lock services/hands/analysis-g/Cargo.lock
COPY services/hands/analysis-g/src/ services/hands/analysis-g/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/analysis-g/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/services/hands/analysis-g/target/release/briareus-analyzer-g /usr/local/bin/briareus-analyzer-g
USER 1000:1000
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-analyzer-g"]
