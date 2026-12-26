# Native Rust Appium MCP Hand. Appium Server/mobile platform drivers remain on
# operator-controlled Windows/macOS hosts. No Node or embedded drivers here.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY services/hands/appium/Cargo.toml services/hands/appium/Cargo.toml
COPY services/hands/appium/Cargo.lock services/hands/appium/Cargo.lock
COPY services/hands/appium/src/ services/hands/appium/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-appium-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-appium-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/hands/appium/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-appium /out/briareus-appium

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0700 /var/lib/appium-hand
COPY --from=build /out/briareus-appium /usr/local/bin/briareus-appium
USER 10001:10001
ENV PORT=8000 BIND_HOST=0.0.0.0 APPIUM_STATE_PATH=/var/lib/appium-hand/reservations.json
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-appium"]
