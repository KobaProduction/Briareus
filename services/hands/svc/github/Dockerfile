# Native source-control Hand; retains the canonical service identity and workspace.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/git/Cargo.toml shared/git/Cargo.toml
COPY shared/git/src/ shared/git/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml
COPY shared/provider-accounts/src/ shared/provider-accounts/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/ shared/services/catalog/src/
COPY shared/git/owner_build.rs shared/git/owner_build.rs
COPY services/hands/svc/github/Cargo.toml services/hands/svc/github/Cargo.toml
COPY services/hands/svc/github/Cargo.lock services/hands/svc/github/Cargo.lock
COPY services/hands/svc/github/build.rs services/hands/svc/github/build.rs
COPY services/hands/svc/github/src/ services/hands/svc/github/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-github-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-github-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/hands/svc/github/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-github /out/briareus-github

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends git shellcheck curl ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 briareus && useradd -u 1000 -g 1000 -m -d /home/briareus briareus \
    && mkdir -p /workspace && chown 1000:1000 /workspace
COPY --from=build /out/briareus-github /usr/local/bin/briareus-github
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
WORKDIR /workspace
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-github"]
CMD ["--private"]
