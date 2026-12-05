# Native Serena Hand; upstream Serena is a separate pinned Python distribution.
# Compile only this Hand and its focused Rust shared dependency.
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
COPY services/hands/serena/Cargo.toml services/hands/serena/Cargo.toml
COPY services/hands/serena/Cargo.lock services/hands/serena/Cargo.lock
COPY services/hands/serena/src/ services/hands/serena/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --manifest-path services/hands/serena/Cargo.toml

FROM ghcr.io/astral-sh/uv:python3.13-bookworm-slim
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 UV_LINK_MODE=copy
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/*
COPY services/hands/serena/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt \
    && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
RUN mkdir -p /workspace /home/briareus && chown 1000:1000 /home/briareus
# Language servers need a resolvable Unix identity.
RUN groupadd --gid 1000 briareus && useradd --uid 1000 --gid 1000 --home-dir /home/briareus --no-create-home briareus
# Upstream Serena remains in its own frozen environment; our Hand runs as Rust.
ARG SERENA_COMMIT=ede329aaf0c824bea75455a2926f01420d7aa620
# The upstream lock pins runtime artifacts but not PEP 517 build requirements.
# Supply verified wheels locally so build isolation never resolves a public index.
COPY services/hands/serena/upstream-build-wheels.txt /tmp/serena-build-wheels.txt
RUN set -eu; \
    mkdir -p /tmp/serena-build-wheels; \
    while read -r sha url; do \
        filename="${url##*/}"; \
        curl -fsSL --retry 4 --retry-all-errors --retry-delay 1 --connect-timeout 8 --max-time 60 "$url" -o "/tmp/serena-build-wheels/$filename"; \
        printf '%s  %s\n' "$sha" "/tmp/serena-build-wheels/$filename" | sha256sum -c -; \
    done < /tmp/serena-build-wheels.txt; \
    git init /opt/serena; \
    git -C /opt/serena remote add origin https://github.com/oraios/serena.git; \
    git -C /opt/serena fetch --depth 1 origin "$SERENA_COMMIT"; \
    git -C /opt/serena checkout FETCH_HEAD; \
    uv sync --frozen --no-dev --no-index --find-links /tmp/serena-build-wheels --project /opt/serena; \
    rm -rf /opt/serena/.git /tmp/serena-build-wheels
RUN mkdir -p /var/lib/briareus/serena && chown -R 1000:1000 /var/lib/briareus/serena
COPY --from=build /src/services/hands/serena/target/release/briareus-serena /usr/local/bin/briareus-serena
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-serena"]
