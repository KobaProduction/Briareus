# Native Server MCP, preserving the existing project toolchain and volume layout.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/contracts/guidance/Cargo.toml shared/contracts/guidance/Cargo.toml
COPY shared/contracts/guidance/src/ shared/contracts/guidance/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml
COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY shared/hand-required/service-discovery/Cargo.toml shared/hand-required/service-discovery/Cargo.toml
COPY shared/hand-required/service-discovery/src/ shared/hand-required/service-discovery/src/
COPY shared/hand-required/mcp-runtime/Cargo.toml shared/hand-required/mcp-runtime/Cargo.toml
COPY shared/hand-required/mcp-runtime/src/ shared/hand-required/mcp-runtime/src/
COPY services/hands/server/Cargo.toml services/hands/server/Cargo.lock services/hands/server/build.rs services/hands/server/
COPY services/hands/server/src/ services/hands/server/src/
ARG TARGETARCH
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,id=briareus-v1-server-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-server-rust-1.95-${TARGETARCH},target=/cargo-target,sharing=locked \
    find /src -type f -exec touch {} + \
    && cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --target-dir /cargo-target --manifest-path services/hands/server/Cargo.toml \
    && install -D -m 0755 /cargo-target/release/briareus-server /out/briareus-server \
    && install -D -m 0755 /cargo-target/release/briareus-toolchain /out/briareus-toolchain

# Python/uv remain project tools, not the Server MCP runtime.
FROM ghcr.io/astral-sh/uv:python3.13-bookworm-slim
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates gosu netcat-openbsd util-linux && rm -rf /var/lib/apt/lists/*
COPY services/hands/server/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
# Official sccache release, pinned per architecture. Debian bookworm's
# 0.4 pre-release does not share the verified Rust checkout cache keys.
RUN set -eu; \
    version=v0.21.0; \
    case "$(dpkg --print-architecture)" in \
      amd64) arch=x86_64; digest=178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80 ;; \
      arm64) arch=aarch64; digest=3665b29aa28a6bf40eb13cbc559a0597822d3cf6c868015de1dacd8372266918 ;; \
      *) echo "Unsupported sccache architecture" >&2; exit 1 ;; \
    esac; \
    asset="sccache-${version}-${arch}-unknown-linux-musl"; \
    curl --fail --silent --show-error --location --retry 3 --connect-timeout 10 --max-time 120 \
      "https://github.com/mozilla/sccache/releases/download/${version}/${asset}.tar.gz" -o /tmp/sccache.tar.gz; \
    printf '%s  %s\n' "$digest" /tmp/sccache.tar.gz | sha256sum -c -; \
    tar -xOzf /tmp/sccache.tar.gz "${asset}/sccache" > /usr/local/bin/sccache; \
    chmod 0755 /usr/local/bin/sccache; \
    rm /tmp/sccache.tar.gz; \
    /usr/local/bin/sccache --version
RUN mkdir -p /var/lib/briareus/control-panel /workspace /browser/profile /home/agent /home/briareus && chown -R 1000:1000 /var/lib/briareus /workspace /browser /home/agent /home/briareus
COPY --from=build /out/briareus-server /usr/local/bin/briareus-server
COPY --from=build /out/briareus-toolchain /usr/local/bin/briareus-toolchain
COPY services/hands/server/entrypoint.sh /usr/local/bin/briareus-server-entrypoint
COPY services/hands/server/jvm-cache.sh /usr/local/lib/briareus/jvm-cache.sh
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-server-entrypoint"]
CMD ["/usr/local/bin/briareus-server"]
