# Native source-control Hand; retains the canonical service identity and workspace.
FROM rust:1.95.0-slim-bookworm AS build
WORKDIR /src
COPY shared/git/Cargo.toml shared/git/Cargo.toml
COPY shared/git/src/ shared/git/src/
COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml
COPY shared/hand-core/src/ shared/hand-core/src/
COPY shared/mcp-runtime/Cargo.toml shared/mcp-runtime/Cargo.toml
COPY shared/mcp-runtime/src/ shared/mcp-runtime/src/
COPY shared/service-discovery/Cargo.toml shared/service-discovery/Cargo.toml
COPY shared/service-discovery/src/ shared/service-discovery/src/
COPY shared/telemetry/Cargo.toml shared/telemetry/Cargo.toml
COPY shared/telemetry/src/ shared/telemetry/src/
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/ shared/services/catalog/src/
COPY shared/git/owner_build.rs shared/git/owner_build.rs
COPY shared/hand_runtime/src/briareus_hand_runtime/skills/source-control-publishing/SKILL.md shared/hand_runtime/src/briareus_hand_runtime/skills/source-control-publishing/SKILL.md
COPY services/hands/svc/gitlab/Cargo.toml services/hands/svc/gitlab/Cargo.toml
COPY services/hands/svc/gitlab/Cargo.lock services/hands/svc/gitlab/Cargo.lock
COPY services/hands/svc/gitlab/build.rs services/hands/svc/gitlab/build.rs
COPY services/hands/svc/gitlab/src/ services/hands/svc/gitlab/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --release --locked --manifest-path services/hands/svc/gitlab/Cargo.toml

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends git shellcheck curl ca-certificates netcat-openbsd \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 briareus && useradd -u 1000 -g 1000 -m -d /home/briareus briareus \
    && mkdir -p /workspace && chown 1000:1000 /workspace
COPY --from=build /src/services/hands/svc/gitlab/target/release/briareus-gitlab /usr/local/bin/briareus-gitlab
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
WORKDIR /workspace
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-gitlab"]
CMD ["--private"]
