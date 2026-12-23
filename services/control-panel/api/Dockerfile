# Native Control Panel API; keep the existing private service and workspace.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY contracts/grafana/Cargo.toml contracts/grafana/Cargo.toml
COPY contracts/grafana/src/ contracts/grafana/src/
COPY shared/tool-permissions/Cargo.toml shared/tool-permissions/Cargo.toml
COPY shared/tool-permissions/src/ shared/tool-permissions/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY contracts/skills/Cargo.toml contracts/skills/Cargo.toml
COPY contracts/skills/src/ contracts/skills/src/
COPY shared/skills-registry/Cargo.toml shared/skills-registry/Cargo.toml
COPY shared/skills-registry/src/ shared/skills-registry/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml
COPY shared/provider-accounts/src/ shared/provider-accounts/src/
COPY services/control-panel/api/Cargo.toml services/control-panel/api/Cargo.toml
COPY services/control-panel/api/Cargo.lock services/control-panel/api/Cargo.lock
COPY services/control-panel/api/src/ services/control-panel/api/src/
COPY services/control-panel/api/contracts/ services/control-panel/api/contracts/
COPY services/control-panel/api/migrations/ services/control-panel/api/migrations/
ENV CARGO_BUILD_JOBS=2
ARG TARGETARCH
RUN --mount=type=cache,id=briareus-v1-control-panel-api-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-control-panel-api-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/control-panel/api/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-control-panel-api /out/briareus-control-panel-api

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /workspace /home/briareus && chown -R 1000:1000 /workspace /home/briareus
COPY --from=build /out/briareus-control-panel-api /usr/local/bin/briareus-control-panel-api
USER 1000:1000
ENV PORT=8000 BIND_HOST=0.0.0.0 HOME=/home/briareus
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-control-panel-api"]
