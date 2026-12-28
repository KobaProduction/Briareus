# Canonical Playwright native image; isolated private MCP service.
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
COPY services/hands/web/playwright/Cargo.toml services/hands/web/playwright/Cargo.toml
COPY services/hands/web/playwright/Cargo.lock services/hands/web/playwright/Cargo.lock
COPY services/hands/web/playwright/src/ services/hands/web/playwright/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-playwright-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-playwright-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/hands/web/playwright/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-playwright /out/briareus-playwright

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/briareus-playwright /usr/local/bin/briareus-playwright
RUN mkdir -p /workspace /browser/profile /home/briareus /tmp/briareus-browser-transfers \
    && chown -R 1000:1000 /workspace /browser /home/briareus /tmp/briareus-browser-transfers
USER 1000:1000
ENV HOME=/home/briareus
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-playwright"]
