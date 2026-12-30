# radare2 native private MCP adapter.
# Compile only the Rust adapter; the engine is a separate application.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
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
COPY services/hands/radare2/Cargo.toml services/hands/radare2/Cargo.toml
COPY services/hands/radare2/Cargo.lock services/hands/radare2/Cargo.lock
COPY services/hands/radare2/src/ services/hands/radare2/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=8
RUN --mount=type=cache,id=briareus-v1-radare2-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-radare2-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --target-dir /cargo-target --jobs "$CARGO_BUILD_JOBS" --bin briareus-radare2 --manifest-path services/hands/radare2/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-radare2 /out/briareus-radare2
# No native engine, compiler, source repository or engine data belongs here.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/briareus-radare2 /usr/local/bin/briareus-radare2
RUN ! command -v r2 && ! command -v r2mcp && ! command -v cc
USER 1000:1000
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-radare2"]
