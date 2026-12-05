# radare2 native private MCP adapter.
# Compile only the Rust adapter; the native engine is released independently.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/lib.rs shared/telemetry/src/lib.rs
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY services/hands/radare2/Cargo.toml services/hands/radare2/Cargo.toml
COPY services/hands/radare2/Cargo.lock services/hands/radare2/Cargo.lock
COPY services/hands/radare2/src/ services/hands/radare2/src/
ARG CARGO_BUILD_JOBS=8
RUN --mount=type=cache,id=briareus-v1-radare2-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=briareus-v1-radare2-cargo-target,target=/src/services/hands/radare2/target,sharing=locked \
    cargo build --locked --release --jobs "$CARGO_BUILD_JOBS" --bin briareus-radare2 --manifest-path services/hands/radare2/Cargo.toml \
    && install -D -m 0755 /src/services/hands/radare2/target/release/briareus-radare2 /out/briareus-radare2

# Independently verified engine archive, kept outside the final image layers.
FROM scratch AS engine-artifact
ADD --checksum=sha256:065fcceccc0aeec41bc2eb18be84c0157d810cfa5a094ef1c89ed513f8227f54 https://github.com/KobaProduction/radare2/releases/download/briareus-engine-52a21033896af91c960dd7dab9aa6dfe37c6d66d/radare2-briareus-linux-amd64-bookworm.tar.gz /radare2-engine.tar.gz

# Consume the immutable engine release; no native engine build occurs here.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd curl libstdc++6 libgcc-s1 libssl3 \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=type=bind,from=engine-artifact,source=/radare2-engine.tar.gz,target=/tmp/radare2-engine.tar.gz \
    test "$(uname -m)" = x86_64 \
    && tar -xzf /tmp/radare2-engine.tar.gz -C /usr/local \
    && grep -Fx 'radare2 KobaProduction/radare2 52a21033896af91c960dd7dab9aa6dfe37c6d66d' /usr/local/share/licenses/radare2-package-revisions.txt \
    && ldconfig
COPY --from=build /out/briareus-radare2 /usr/local/bin/briareus-radare2
RUN install -d -o 1000 -g 1000 -m 0755 /home/briareus /workspace \
    && install -d -o 1000 -g 1000 -m 0700 /var/lib/briareus/analysis-state /var/lib/briareus/analysis-state/.checkpoints \
    && test -x /usr/local/bin/r2mcp && test -x /usr/local/bin/briareus-radare2 \
    && test -x /usr/local/bin/r2mcp-svc && ! command -v cc \
    && ! command -v python && ! command -v python3 && ! command -v uv
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-radare2"]
