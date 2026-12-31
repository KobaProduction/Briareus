# Native Serena Hand; the upstream Python runtime is a separate application.
# Compile only this Hand and its focused Rust shared dependency.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/scheduler/Cargo.toml shared/scheduler/Cargo.toml
COPY shared/scheduler/src/ shared/scheduler/src/
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY services/hands/serena/Cargo.toml services/hands/serena/Cargo.toml
COPY services/hands/serena/Cargo.lock services/hands/serena/Cargo.lock
COPY services/hands/serena/src/ services/hands/serena/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=4
RUN --mount=type=cache,id=briareus-v1-serena-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-serena-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --target-dir /cargo-target --jobs "$CARGO_BUILD_JOBS" --bin briareus-serena --manifest-path services/hands/serena/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-serena /out/briareus-serena

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
RUN groupadd --gid 1000 briareus && useradd --uid 1000 --gid 1000 --home-dir /home/briareus --create-home briareus \
    && mkdir -p /var/lib/briareus/serena /workspace && chown 1000:1000 /var/lib/briareus/serena
COPY --from=build /out/briareus-serena /usr/local/bin/briareus-serena
RUN ! command -v python && ! command -v python3 && ! command -v uv && ! command -v cargo && ! command -v serena
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-serena"]
