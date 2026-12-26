# Canonical Grafana native image; isolated private MCP service.
# Compile only this Hand and its focused Rust shared dependency.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends cmake pkg-config && rm -rf /var/lib/apt/lists/*
COPY contracts/grafana/Cargo.toml contracts/grafana/Cargo.toml
COPY contracts/grafana/src/ contracts/grafana/src/
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/tool-permissions/Cargo.toml shared/tool-permissions/Cargo.toml
COPY shared/tool-permissions/src/ shared/tool-permissions/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml
COPY shared/provider-accounts/src/ shared/provider-accounts/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY services/hands/observability/grafana/Cargo.toml services/hands/observability/grafana/Cargo.toml
COPY services/hands/observability/grafana/Cargo.lock services/hands/observability/grafana/Cargo.lock
COPY services/hands/observability/grafana/upstream-tools.json services/hands/observability/grafana/upstream-tools.json
COPY services/hands/observability/grafana/src/ services/hands/observability/grafana/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-grafana-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-grafana-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/hands/observability/grafana/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-grafana /out/briareus-grafana

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/briareus-grafana /usr/local/bin/briareus-grafana
USER 10001:10001
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-grafana"]
