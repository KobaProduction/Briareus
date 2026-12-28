# Ghidra native private MCP service with direct engine routing.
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
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY services/hands/ghidra/Cargo.toml services/hands/ghidra/Cargo.toml
COPY services/hands/ghidra/Cargo.lock services/hands/ghidra/Cargo.lock
COPY services/hands/ghidra/src/ services/hands/ghidra/src/
ARG TARGETARCH
# Default to half the build CPU budget. Keep explicit overrides for shared builders.
ARG CARGO_BUILD_JOBS
RUN --mount=type=cache,id=briareus-v1-ghidra-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-ghidra-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    set -eu; \
    cpus=$(nproc); \
    if [ -r /sys/fs/cgroup/cpu.max ]; then \
        read -r quota period < /sys/fs/cgroup/cpu.max; \
        if [ "$quota" != max ] && [ "$quota" -lt "$((cpus * period))" ]; then cpus=$((quota / period)); fi; \
    fi; \
    jobs=${CARGO_BUILD_JOBS:-$((cpus > 1 ? cpus / 2 : 1))}; \
    case "$jobs" in 0*|*[!0-9]*) echo "Expected positive CARGO_BUILD_JOBS" >&2; exit 1 ;; esac; \
    echo "Build CPUs=$cpus jobs=$jobs"; \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$jobs" --target-dir /cargo-target --manifest-path services/hands/ghidra/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-ghidra /out/briareus-ghidra

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/briareus-ghidra /usr/local/bin/briareus-ghidra
USER 1000:1000
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-ghidra"]
