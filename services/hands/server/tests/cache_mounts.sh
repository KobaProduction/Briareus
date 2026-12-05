#!/bin/sh
# Opt-in Docker acceptance of an already built Server image. All data is
# disposable; never attach the live workspace or service network.
set -eu
image=${1:?Pass the exact built Server image or image ID}
docker image inspect "$image" >/dev/null
volume=$(docker volume create --label briareus.disposable-test=cache-mounts)
trap 'docker volume rm "$volume" >/dev/null' EXIT
mount="type=volume,source=$volume,target=/workspace,volume-nocopy"
docker run --rm --network none --user 0:0 --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    chmod 1777 /workspace
    install -d -o 0 -g 0 -m 0755 /workspace/caches /workspace/toolchains/bin
    install -d -o 0 -g 0 -m 0700 /workspace/caches/server /workspace/.state
    install -d -o 1000 -g 1000 -m 0700 /workspace/caches/server/data /workspace/.state/server
    install -d -o 1000 -g 1000 -m 0755 /workspace/projects /workspace/projects/fixture
    printf "#!/bin/sh\nprintf \"native-bun\\\\n\"\n" > /workspace/toolchains/bin/bun
    chmod 0755 /workspace/toolchains/bin/bun
'
start() {
    docker run --rm --network none --user 0:0 \
        --mount "$mount" \
        --mount "type=volume,source=$volume,target=/var/cache/briareus,volume-subpath=caches/server/data,volume-nocopy" \
        --mount "type=volume,source=$volume,target=/home/agent,volume-subpath=.state/server,volume-nocopy" \
        -e TERMINAL_CACHE_ROOT=/workspace/caches/server/data \
        -e SERVER_MOUNT_PATH=/workspace \
        -e TERMINAL_PATH=/workspace/toolchains/bin:/usr/local/bin:/usr/bin:/bin \
        "$image" /bin/sh -ec '
        case " $(id -G) " in *" 41001 "*) ;; *) exit 5;; esac
        export PATH="$TERMINAL_PATH"
        export BRIAREUS_SERVER_WORKSPACE=/workspace
        export BRIAREUS_SERVER_CACHE_ROOT=/workspace/caches/server/data
        export BUN_INSTALL_CACHE_DIR=/workspace/caches/server/data/bun
        cd /workspace/projects/fixture
        test "$(command -v bun)" = /usr/local/lib/briareus/toolchain-bin/bun
        test "$(bun --version 2>version.stderr)" = native-bun
        test ! -s version.stderr
        test "$(bun install 2>install.stderr)" = native-bun
        grep -q "\\[Server Hand\\] bun: managed package/cache store" install.stderr
        mkdir -p "$BUN_INSTALL_CACHE_DIR"
        printf fixture > "$BUN_INSTALL_CACHE_DIR/source"
        rm -f installed
        ln "$BUN_INSTALL_CACHE_DIR/source" installed
        test "$(stat -c %i "$BUN_INSTALL_CACHE_DIR/source")" = "$(stat -c %i installed)"
        if ln /var/cache/briareus/bun/source alias-link 2>/dev/null; then exit 6; fi
        echo "managed decorator and same-mount hardlink PASS"
    '
}
start
start
docker run --rm --network none --user 1000:1000 \
    --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    test ! -r /workspace/caches/server/data/bun/source
    test ! -x /workspace/.state
    test "$(cat /workspace/projects/fixture/installed)" = fixture
    echo "ordinary UID1000 cannot traverse private store: PASS"
'
docker run --rm --network none --user 0:0 --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    chmod 0777 /workspace/caches/server
'
if start; then
    echo 'Unsafe cache parent must fail closed' >&2
    exit 1
fi
echo 'CACHE MOUNT ACCEPTANCE PASSED'
