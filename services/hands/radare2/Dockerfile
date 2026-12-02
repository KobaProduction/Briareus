# BEGIN BRIAREUS PYTHON RUNTIME
FROM ghcr.io/astral-sh/uv:python3.13-bookworm-slim AS python-runtime
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 UV_LINK_MODE=copy PYTHONPATH=/app/src
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates gosu netcat-openbsd && rm -rf /var/lib/apt/lists/*
COPY services/hands/radare2/system-packages.txt /tmp/service-packages.txt
RUN apt-get update && xargs -r apt-get install -y --no-install-recommends < /tmp/service-packages.txt && rm -rf /var/lib/apt/lists/* /tmp/service-packages.txt
COPY services/hands/radare2/pyproject.toml services/hands/radare2/uv.lock ./
RUN uv sync --frozen --no-dev --no-install-project
RUN mkdir -p /var/lib/briareus/control-panel /workspace /browser/profile /home/agent /home/briareus && chown -R 1000:1000 /var/lib/briareus /workspace /browser /home/agent /home/briareus
ENV HOME=/home/briareus
EXPOSE 8000
ENTRYPOINT ["/usr/sbin/gosu", "1000:1000"]
CMD ["/app/.venv/bin/python", "-m", "briareus_service_runtime.asgi"]
# END BRIAREUS PYTHON RUNTIME
# Resolve the maintained branch on every build, including cache-key changes.
FROM scratch AS radare2-source
ADD --keep-git-dir=true https://github.com/KobaProduction/radare2.git#briareus /radare2

FROM python-runtime
RUN install -d -o 1000 -g 1000 -m 0700 /var/lib/briareus/analysis-state /var/lib/briareus/analysis-state/.checkpoints
RUN --mount=type=bind,from=radare2-source,source=/radare2,target=/tmp/radare2,rw cd /tmp/radare2 && ./configure --prefix=/usr/local && make -j2 && make install && ldconfig && install -d /usr/local/share/licenses && printf 'radare2 KobaProduction/radare2 %s\n' "$(git rev-parse HEAD)" > /usr/local/share/licenses/radare2-package-revisions.txt

COPY services/hands/radare2/native-patches/test_pe_relocations.py /tmp/test_pe_relocations.py
RUN gosu 1000:1000 python3 /tmp/test_pe_relocations.py -v && rm /tmp/test_pe_relocations.py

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
# Preserve exact memory access widths in C and native p-code.
COPY services/hands/radare2/native-patches/test_decompiler_widths.py services/hands/radare2/native-patches/test_pe_relocations.py /tmp/decompiler-tests/
RUN gosu 1000:1000 python3 /tmp/decompiler-tests/test_decompiler_widths.py -v && rm -rf /tmp/decompiler-tests
# Verify persistent static contexts using the installed native worker and plugins.
COPY services/hands/radare2/native-patches/test_pe_relocations.py services/hands/radare2/native-patches/test_checkpoints.py /tmp/checkpoint-tests/
RUN gosu 1000:1000 python3 /tmp/checkpoint-tests/test_checkpoints.py -v && rm -rf /tmp/checkpoint-tests
# BEGIN BRIAREUS SOURCE PACKAGES
COPY services/hands/radare2/src/briareus_radare2 /app/src/briareus_radare2
COPY shared/cache/src/briareus_cache /app/src/briareus_cache
COPY shared/contracts/accounts/src/briareus_account_contracts /app/src/briareus_account_contracts
COPY shared/contracts/http-surface/src/briareus_http_surface /app/src/briareus_http_surface
COPY shared/contracts/invocation-events/src/briareus_invocation_events /app/src/briareus_invocation_events
COPY shared/contracts/json-values/src/briareus_json_values /app/src/briareus_json_values
COPY shared/control_panel_client/src/briareus_control_panel_client /app/src/briareus_control_panel_client
COPY shared/hand_runtime/src/briareus_hand_runtime /app/src/briareus_hand_runtime
COPY shared/http_transport/src/briareus_http_transport /app/src/briareus_http_transport
COPY shared/mcp_client/src/briareus_mcp_client /app/src/briareus_mcp_client
COPY shared/python/environment-models/src/briareus_environment_models /app/src/briareus_environment_models
COPY shared/python/environment-parsing/src/briareus_environment_parsing /app/src/briareus_environment_parsing
COPY shared/server/workspace-mount/src/briareus_server_mount /app/src/briareus_server_mount
COPY shared/service_runtime/src/briareus_service_runtime /app/src/briareus_service_runtime
COPY shared/services/catalog/src/briareus_service_catalog /app/src/briareus_service_catalog
COPY shared/services/discovery/src/briareus_service_discovery /app/src/briareus_service_discovery
COPY shared/telemetry/src/briareus_telemetry /app/src/briareus_telemetry
# END BRIAREUS SOURCE PACKAGES
ENV ASGI_APP=briareus_radare2.runtime:app
