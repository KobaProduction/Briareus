# Skills Manager native read-only MCP facade.
# Compile only this Hand and its focused Rust shared dependency.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY shared/contracts/skills/Cargo.toml shared/contracts/skills/Cargo.toml
COPY shared/contracts/skills/src/ shared/contracts/skills/src/
COPY shared/skills-registry/Cargo.toml shared/skills-registry/Cargo.toml
COPY shared/skills-registry/src/ shared/skills-registry/src/
COPY services/hands/skills-manager/Cargo.toml services/hands/skills-manager/Cargo.toml
COPY services/hands/skills-manager/Cargo.lock services/hands/skills-manager/Cargo.lock
COPY services/hands/skills-manager/src/ services/hands/skills-manager/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/skills-manager/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/services/hands/skills-manager/target/release/briareus-skills-manager /usr/local/bin/briareus-skills-manager
USER 10001:10001
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-skills-manager"]
