# Gateway; launch boundary is chosen by its Compose entrypoint.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/oidc-verifier/Cargo.toml shared/oidc-verifier/Cargo.toml
COPY shared/oidc-verifier/src/ shared/oidc-verifier/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY contracts/skills/Cargo.toml contracts/skills/Cargo.toml
COPY contracts/skills/src/ contracts/skills/src/
COPY services/gateway/Cargo.toml services/gateway/Cargo.lock services/gateway/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY services/gateway/src/ services/gateway/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-gateway-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-gateway-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/gateway/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-gateway /out/briareus-gateway

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
RUN install -d -o 10001 -g 10001 -m 0700 /var/lib/briareus/gateway
COPY --from=build /out/briareus-gateway /usr/local/bin/briareus-gateway
USER 10001:10001
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-gateway"]
