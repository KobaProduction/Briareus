# Native Control Panel API; keep the existing private service and workspace.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY shared/contracts/grafana/Cargo.toml shared/contracts/grafana/Cargo.toml
COPY shared/contracts/grafana/src/ shared/contracts/grafana/src/
COPY shared/tool-permissions/Cargo.toml shared/tool-permissions/Cargo.toml
COPY shared/tool-permissions/src/ shared/tool-permissions/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY shared/contracts/skills/Cargo.toml shared/contracts/skills/Cargo.toml
COPY shared/contracts/skills/src/ shared/contracts/skills/src/
COPY shared/skills-registry/Cargo.toml shared/skills-registry/Cargo.toml
COPY shared/skills-registry/src/ shared/skills-registry/src/
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml
COPY shared/provider-accounts/src/ shared/provider-accounts/src/
COPY services/control-panel/api/Cargo.toml services/control-panel/api/Cargo.toml
COPY services/control-panel/api/Cargo.lock services/control-panel/api/Cargo.lock
COPY services/control-panel/api/src/ services/control-panel/api/src/
COPY services/control-panel/api/contracts/ services/control-panel/api/contracts/
COPY services/control-panel/api/migrations/ services/control-panel/api/migrations/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/control-panel/api/Cargo.toml

# Explicit opt-in image; the default final stage remains the existing Panel API.
FROM build AS controller-build
RUN cargo build --locked --release --manifest-path services/control-panel/api/Cargo.toml --features resource-controller --bin briareus-resource-controller
FROM debian:bookworm-slim AS resource-controller
COPY --from=controller-build /src/services/control-panel/api/target/release/briareus-resource-controller /usr/local/bin/briareus-resource-controller
USER 1000:1000
ENTRYPOINT ["/usr/local/bin/briareus-resource-controller"]

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /workspace /home/briareus && chown -R 1000:1000 /workspace /home/briareus
COPY --from=build /src/services/control-panel/api/target/release/briareus-control-panel-api /usr/local/bin/briareus-control-panel-api
USER 1000:1000
ENV PORT=8000 BIND_HOST=0.0.0.0 HOME=/home/briareus
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-control-panel-api"]
