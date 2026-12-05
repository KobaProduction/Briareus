#!/bin/sh
# Root-owned toolchain launchers and the existing protected workspace mount.
set -eu

workspace=${SERVER_MOUNT_PATH:-/workspace}
base=${TERMINAL_PATH:-/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin}
case ":$base:" in
    *":$workspace/toolchains/bin:"*) ;;
    *) if [ -d "$workspace/toolchains/bin" ]; then
        base="$workspace/toolchains/bin:$base"
    fi ;;
esac
# Append existing versioned JVM tools only as fallbacks. Project-pinned
# Gradle Wrapper remains authoritative; never invent a global Gradle version.
for dir in "$workspace/toolchains/jdk21/bin" "$workspace/toolchains/maven/bin" "$workspace/toolchains/gradle/current/bin"; do
    case ":$base:" in
        *":$dir:"*) ;;
        *) if [ -d "$dir" ]; then base="$base:$dir"; fi ;;
    esac
done
decorators=/usr/local/lib/briareus/toolchain-bin
install -d -o 0 -g 0 -m 0755 "$decorators"
# Advertise only tools actually installed on the selected PATH. Never replace
# persistent shared toolchain binaries or create fictitious installed tools.
for name in cargo rustc bun bunx uv uvx npm npx pnpm pip pip3 go gradle mvn cmake ninja ccache sccache platformio pio; do
    rm -f -- "$decorators/$name"
    original=$(PATH="$base" command -v "$name" || true)
    if [ -n "$original" ] && [ -f "$original" ] && [ -x "$original" ]; then
        ln -s /usr/local/bin/briareus-toolchain "$decorators/$name"
    fi
done
export TERMINAL_PATH="$decorators:$base"

# The old cache submount remains an absolute-path compatibility alias of
# the same data. The canonical path is reached through the workspace mount
# so native package managers can hardlink installed files.
parent="$workspace/caches/server"
cache="$parent/data"
if [ "${TERMINAL_CACHE_ROOT:-}" != "$cache" ]; then
    exec /usr/sbin/gosu 1000:1000 "$@"
fi
# The protected parent is never writable by UID 1000. Accept only the
# documented old or new layout; do not recursively chmod/chown user data.
[ -d "$workspace" ] && [ ! -L "$workspace" ]
[ "$(stat -c '%u:%a' "$workspace")" = 0:1777 ]
[ -d "$workspace/caches" ] && [ ! -L "$workspace/caches" ]
[ "$(stat -c '%u:%g:%a' "$workspace/caches")" = 0:0:755 ]
[ -d "$parent" ] && [ ! -L "$parent" ]
[ -d "$cache" ] && [ ! -L "$cache" ]
[ "$(stat -c '%u:%g:%a' "$cache")" = 1000:1000:700 ]
[ "$(stat -c '%d:%i' "$cache")" = "$(stat -c '%d:%i' /var/cache/briareus)" ]
case "$(stat -c '%u:%g:%a' "$parent")" in
    0:0:700)
        chgrp 41001 "$parent"
        chmod 0710 "$parent"
        ;;
    0:41001:710) ;;
    *) echo '[Server Hand] unexpected private cache parent permissions' >&2; exit 1 ;;
esac
# Relocate only the native JVM data leaves while this Server is starting.
. /usr/local/lib/briareus/jvm-cache.sh
prepare_jvm_cache
# gosu with a numeric user:group clears supplementary groups. Set the
# dedicated traversal group explicitly; the primary UID/GID is unchanged.
exec /usr/bin/setpriv --reuid=1000 --regid=1000 --groups=41001 -- "$@"
