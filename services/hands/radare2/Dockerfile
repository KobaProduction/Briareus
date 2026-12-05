# radare2 native private MCP adapter.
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
COPY shared/services/catalog/Cargo.toml shared/services/catalog/Cargo.toml
COPY shared/services/catalog/src/lib.rs shared/services/catalog/src/lib.rs
COPY shared/services/catalog/src/briareus_service_catalog/catalog.json shared/services/catalog/src/briareus_service_catalog/catalog.json
COPY services/hands/radare2/Cargo.toml services/hands/radare2/Cargo.toml
COPY services/hands/radare2/Cargo.lock services/hands/radare2/Cargo.lock
COPY services/hands/radare2/src/ services/hands/radare2/src/
ENV CARGO_BUILD_JOBS=2
RUN cargo build --locked --release --bin briareus-radare2 --manifest-path services/hands/radare2/Cargo.toml


# Build the independent engine regression runner; never copy it into runtime.
FROM rust:1.95.0-slim-bookworm AS engine-contracts-build
WORKDIR /tests
COPY services/hands/radare2/tests/native-engine/Cargo.toml services/hands/radare2/tests/native-engine/Cargo.lock ./
COPY services/hands/radare2/tests/native-engine/src/ src/
RUN cargo build --locked --release

# Keep the accepted native engine revision independent of MCP adapter changes.
FROM scratch AS radare2-source
ADD --keep-git-dir=true https://github.com/KobaProduction/radare2.git#43ff59c593a61b6f1fdddf4156fa0b8e9ecabfa0 /radare2

FROM debian:bookworm-slim AS engine-build
WORKDIR /tmp
ENV HOME=/home/briareus
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates gosu netcat-openbsd python3 && rm -rf /var/lib/apt/lists/*
COPY services/hands/radare2/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
RUN install -d -o 1000 -g 1000 -m 0755 /home/briareus /workspace
RUN install -d -o 1000 -g 1000 -m 0700 /var/lib/briareus/analysis-state /var/lib/briareus/analysis-state/.checkpoints
RUN --mount=type=bind,from=radare2-source,source=/radare2,target=/tmp/radare2,rw cd /tmp/radare2 && ./configure --prefix=/usr/local && make -j2 && make install && ldconfig && install -d /usr/local/share/licenses && printf 'radare2 KobaProduction/radare2 %s\n' "$(git rev-parse HEAD)" > /usr/local/share/licenses/radare2-package-revisions.txt

COPY --from=engine-contracts-build /tests/target/release/briareus-radare2-engine-contracts /tmp/briareus-radare2-engine-contracts
RUN gosu 1000:1000 /tmp/briareus-radare2-engine-contracts loader

# Install packages through the official r2pm recipes, pinned and offline.
# Build matching SLEIGH data instead of the database's older 6.1.4 data.
# r2mcp uses its user-install recipe; publish only its existing executables.
ARG R2PM_DB_COMMIT=bb206e34d261c8041e0b92c25cd62b300973a32e
ARG R2MCP_COMMIT=562c0cf23c42b65b3052f0b294d8778c20facbde
ARG R2GHIDRA_COMMIT=5f5e607bb9cfc8aefbb7a0f21735263716379fec
ARG GHIDRA_NATIVE_COMMIT=c958826f04a63f76c1e2eb517c3a1bbca9045656
ARG R2GHIDRA_ZLIB_COMMIT=51b7f2abdade71cd9bb0e7a373ef2610ec6f9daf
ARG R2DEC_COMMIT=32ada0dc8bffd1e3ec55d6134531eaae244502ed
ARG R2DEC_QUICKJS_COMMIT=482291286b9960c255ff8765d18a618cc87d89a2
ARG R2DEC_MESON_COMMIT=415917b7c0d4759f73d0fe6564cbdda7fbf1eb9a
COPY services/hands/radare2/native-patches/r2mcp.patch /tmp/r2mcp.patch
COPY services/hands/radare2/native-patches/r2ghidra.patch /tmp/r2ghidra.patch
RUN set -eu; \
    work=$(mktemp -d); \
    trap 'rm -rf "$work"' EXIT; \
    fetch_pinned() { \
        git init -q "$1"; \
        git -C "$1" remote add origin "https://github.com/$2.git"; \
        git -C "$1" fetch --depth 1 origin "$3"; \
        git -C "$1" checkout --detach FETCH_HEAD; \
        test "$(git -C "$1" rev-parse HEAD)" = "$3"; \
    }; \
    prefix=$(r2 -H R2_PREFIX); \
    export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache"; \
    export R2PM_GITDIR="$work/git" R2PM_DBDIR="$work/git/radare2-pm/db" R2PM_OFFLINE=1; \
    export SUDO=env MAKEFLAGS=-j2 LDFLAGS="-Wl,-rpath-link,$prefix/lib"; \
    mkdir -p "$HOME" "$R2PM_GITDIR" "$work/bin"; \
    cd "$R2PM_GITDIR"; \
    fetch_pinned radare2-pm radareorg/radare2-pm "$R2PM_DB_COMMIT"; \
    fetch_pinned r2mcp radareorg/radare2-mcp "$R2MCP_COMMIT"; \
    git -C r2mcp apply --check /tmp/r2mcp.patch; \
    git -C r2mcp apply /tmp/r2mcp.patch; \
    rm /tmp/r2mcp.patch; \
    fetch_pinned r2ghidra radareorg/r2ghidra "$R2GHIDRA_COMMIT"; \
    git -C r2ghidra apply --check /tmp/r2ghidra.patch; \
    git -C r2ghidra apply /tmp/r2ghidra.patch; \
    rm /tmp/r2ghidra.patch; \
    fetch_pinned r2dec radareorg/r2dec-js "$R2DEC_COMMIT"; \
    fetch_pinned r2ghidra/subprojects/ghidra-native radareorg/ghidra-native "$GHIDRA_NATIVE_COMMIT"; \
    fetch_pinned r2ghidra/subprojects/zlib madler/zlib "$R2GHIDRA_ZLIB_COMMIT"; \
    fetch_pinned r2dec/subprojects/libquickjs quickjs-ng/quickjs "$R2DEC_QUICKJS_COMMIT"; \
    fetch_pinned "$work/meson" mesonbuild/meson "$R2DEC_MESON_COMMIT"; \
    sed -i "s/^revision = 0\.7\.2$/revision = ${GHIDRA_NATIVE_COMMIT}/" r2ghidra/subprojects/ghidra-native.wrap; \
    grep -Fx "revision = ${GHIDRA_NATIVE_COMMIT}" r2ghidra/subprojects/ghidra-native.wrap; \
    grep -Fx "revision = ${R2GHIDRA_ZLIB_COMMIT}" r2ghidra/subprojects/zlib.wrap; \
    cp r2dec/subprojects/packagefiles/libquickjs/meson.build r2dec/subprojects/libquickjs/meson.build; \
    sed -i "s/^revision = v0\.8\.0$/revision = ${R2DEC_QUICKJS_COMMIT}/" r2dec/subprojects/libquickjs.wrap; \
    grep -Fx "revision = ${R2DEC_QUICKJS_COMMIT}" r2dec/subprojects/libquickjs.wrap; \
    ln -s "$work/meson/meson.py" "$work/bin/meson"; \
    export PATH="$work/bin:$PATH"; \
    grep -Fx 'R2PM_DEPS r2ghidra-sleigh' "$R2PM_DBDIR/r2ghidra"; \
    sed -i -e '/^R2PM_DEPS r2ghidra-sleigh$/d' -e 's/ -C src -j4/ -j2/' -e 's/ -C src install/ install/' "$R2PM_DBDIR/r2ghidra"; \
    sed -i 's/--backend=ninja --wipe/--backend=ninja --wipe --buildtype=release --wrap-mode=nodownload/; s/ninja -C b/ninja -j2 -C b/g' "$R2PM_DBDIR/r2dec"; \
    sed -i '/^R2PM_INSTALL() {$/a\    set -e' "$R2PM_DBDIR/r2mcp"; \
    r2pm -i r2mcp; \
    install -m 0755 "$(r2pm -H R2PM_BINDIR)/r2mcp" "$(r2pm -H R2PM_BINDIR)/r2mcp-svc" "$prefix/bin/"; \
    r2pm -gi r2ghidra r2dec; \
    r2pm -l; \
    licenses="$prefix/share/licenses"; \
    install -d "$licenses/r2ghidra" "$licenses/r2dec"; \
    install -m 0644 r2ghidra/LICENSE.md r2ghidra/LESSER.md r2ghidra/COPYING "$licenses/r2ghidra/"; \
    install -m 0644 r2ghidra/subprojects/ghidra-native/LICENSE "$licenses/r2ghidra/ghidra-native.LICENSE"; \
    install -m 0644 r2ghidra/subprojects/zlib/LICENSE "$licenses/r2ghidra/zlib.LICENSE"; \
    install -m 0644 r2dec/LICENSES/BSD-3-Clause.txt r2dec/LICENSES/MIT.txt "$licenses/r2dec/"; \
    install -m 0644 r2dec/subprojects/libquickjs/LICENSE "$licenses/r2dec/quickjs-ng.LICENSE"; \
    printf 'r2pm-db %s\nr2mcp %s\nr2ghidra %s\nghidra-native %s\nzlib %s\nr2dec %s\nquickjs-ng %s\nmeson %s\n' \
        "$R2PM_DB_COMMIT" "$R2MCP_COMMIT" "$R2GHIDRA_COMMIT" "$GHIDRA_NATIVE_COMMIT" "$R2GHIDRA_ZLIB_COMMIT" \
        "$R2DEC_COMMIT" "$R2DEC_QUICKJS_COMMIT" "$R2DEC_MESON_COMMIT" >> "$licenses/radare2-package-revisions.txt"; \
    ldconfig; \
    cd /
# Verify native decompilation as the actual runtime user before publishing the image.
RUN set -eu; \
    probe=$(mktemp -d); \
    trap 'rm -rf "$probe"' EXIT; \
    chmod 0755 "$probe"; \
    printf '%s\n' \
        'int briareus_probe(int *row, const int *values, unsigned count) {' \
        '    int total = row[1];' \
        '    for (unsigned i = 0; i < count; ++i) {' \
        '        if (values[i] > 0) total += values[i]; else total -= values[i];' \
        '    }' \
        '    row[0] = count;' \
        '    if (total > 100) return total - 7;' \
        '    return total + 3;' \
        '}' > "$probe/probe.c"; \
    cc -O2 -ffreestanding -fno-stack-protector -fno-pic -fno-pie -nostdlib -no-pie \
        -Wl,-e,briareus_probe -o "$probe/probe" "$probe/probe.c"; \
    gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'e cmd.pdc=?' -c q "$probe/probe" > "$probe/backends"; \
    grep -Fx pdg "$probe/backends"; \
    grep -Fx pdd "$probe/backends"; \
    gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'pdgs' -c q "$probe/probe" > "$probe/languages"; \
    grep -Fx 'x86:LE:32:default' "$probe/languages"; \
    grep -Fx 'x86:LE:64:default' "$probe/languages"; \
    grep -Fx 'ARM:LE:32:v7' "$probe/languages"; \
    grep -Fx 'AARCH64:LE:64:v8A' "$probe/languages"; \
    timeout 60 gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'aaa;pdg @ entry0' -c q "$probe/probe" > "$probe/pseudocode"; \
    grep -q 'return ' "$probe/pseudocode"; \
    grep -Eq 'for \(|while \(' "$probe/pseudocode"; \
    grep -q 'if (' "$probe/pseudocode"; \
    timeout 60 gosu 1000:1000 r2 -q -N -e scr.color=0 -c 'aaa;pdd @ entry0' -c q "$probe/probe" > "$probe/r2dec"; \
    grep -q 'r2dec pseudo code output' "$probe/r2dec"; \
    grep -q 'return ' "$probe/r2dec"; \
    grep -Eq 'for \(|while \(' "$probe/r2dec"; \
    grep -q 'if (' "$probe/r2dec"; \
    echo 'Both native decompiler build smokes passed'
# Check native P-code, compiler profiles, and managed checkpoint persistence.
RUN gosu 1000:1000 /tmp/briareus-radare2-engine-contracts decompiler
RUN gosu 1000:1000 /tmp/briareus-radare2-engine-contracts checkpoint \
    && rm /tmp/briareus-radare2-engine-contracts
# The optional upstream r2pipe example cannot run in this native image.
RUN find /usr/local/share/radare2 -type f -path '*/scripts/r2sptrace.py' -delete \
    && test -z "$(find /usr/local -type f \( -name '*.py' -o -name '*.pyc' \) -print -quit)"
# The compiler, upstream Meson and Rust regression runner stay in build stages.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates netcat-openbsd curl libstdc++6 libgcc-s1 libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=engine-build /usr/local/ /usr/local/
COPY --from=build /src/services/hands/radare2/target/release/briareus-radare2 /usr/local/bin/briareus-radare2
RUN ldconfig && install -d -o 1000 -g 1000 -m 0755 /home/briareus /workspace \
    && install -d -o 1000 -g 1000 -m 0700 /var/lib/briareus/analysis-state /var/lib/briareus/analysis-state/.checkpoints \
    && test -x /usr/local/bin/r2mcp && test -x /usr/local/bin/briareus-radare2 \
    && ! command -v python && ! command -v python3 && ! command -v uv
USER 1000:1000
ENV HOME=/home/briareus PORT=8000 BIND_HOST=0.0.0.0
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/briareus-radare2"]
