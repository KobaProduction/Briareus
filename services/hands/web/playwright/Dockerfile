# Canonical Playwright native image; isolated private MCP service.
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
COPY services/hands/web/playwright/Cargo.toml services/hands/web/playwright/Cargo.toml
COPY services/hands/web/playwright/Cargo.lock services/hands/web/playwright/Cargo.lock
COPY services/hands/web/playwright/src/ services/hands/web/playwright/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/web/playwright/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/services/hands/web/playwright/target/release/briareus-playwright /usr/local/bin/briareus-playwright
RUN mkdir -p /workspace /browser/profile /home/briareus /tmp/briareus-browser-transfers \
    && chown -R 1000:1000 /workspace /browser /home/briareus /tmp/briareus-browser-transfers
USER 1000:1000
ENV HOME=/home/briareus
ENV PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-playwright"]
