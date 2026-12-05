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
    # Simulate the existing private home layout before migration.
    for d in .gradle .gradle/caches .gradle/wrapper .gradle/wrapper/dists .m2 .m2/repository; do
        install -d -o 1000 -g 1000 -m 0700 "/workspace/.state/server/$d"
    done
    printf fixture-cache > /workspace/.state/server/.gradle/caches/package
    printf fixture-distribution > /workspace/.state/server/.gradle/wrapper/dists/runtime
    printf fixture-maven > /workspace/.state/server/.m2/repository/artifact
    printf fixture-property > /workspace/.state/server/.gradle/gradle.properties
    printf fixture-settings > /workspace/.state/server/.m2/settings.xml
    chown 1000:1000 /workspace/.state/server/.gradle/caches/package /workspace/.state/server/.gradle/wrapper/dists/runtime /workspace/.state/server/.m2/repository/artifact /workspace/.state/server/.gradle/gradle.properties /workspace/.state/server/.m2/settings.xml
    for p in .gradle/caches .gradle/wrapper/dists .m2/repository; do
        stat -c "%d:%i" "/workspace/.state/server/$p"
    done > /workspace/projects/fixture/jvm-inodes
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
        # Gradle User Home and Maven settings remain in the private home.
        test "$(readlink /home/agent/.gradle/caches)" = /workspace/caches/server/data/gradle/caches
        test "$(readlink /home/agent/.gradle/wrapper/dists)" = /workspace/caches/server/data/gradle/distributions
        test "$(readlink /home/agent/.m2/repository)" = /workspace/caches/server/data/maven/repository
        for p in .gradle/caches .gradle/wrapper/dists .m2/repository; do
            stat -Lc "%d:%i" "/home/agent/$p"
        done > jvm-after
        cmp jvm-inodes jvm-after
        test "$(cat /home/agent/.gradle/caches/package)" = fixture-cache
        test "$(cat /home/agent/.gradle/wrapper/dists/runtime)" = fixture-distribution
        test "$(cat /home/agent/.m2/repository/artifact)" = fixture-maven
        test "$(cat /home/agent/.gradle/gradle.properties)" = fixture-property
        test "$(cat /home/agent/.m2/settings.xml)" = fixture-settings
        test ! -L /home/agent/.gradle/gradle.properties
        test ! -L /home/agent/.m2/settings.xml
        echo "JVM cache migration preserved inode and private configuration: PASS"
    '
}
start
start
docker run --rm --network none --user 1000:1000 \
    --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    test ! -r /workspace/caches/server/data/bun/source
    test ! -x /workspace/.state
    test ! -r /workspace/caches/server/data/gradle/caches/package
    test ! -r /workspace/caches/server/data/maven/repository/artifact
    test "$(cat /workspace/projects/fixture/installed)" = fixture
    echo "ordinary UID1000 cannot traverse private store: PASS"
'
# Simulate a user-created replacement after migration. Do not merge either
# populated directory or rewrite the custom symlink.
docker run --rm --network none --user 0:0 --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    rm /workspace/.state/server/.gradle/caches
    install -d -o 1000 -g 1000 -m 0700 /workspace/.state/server/.gradle/caches
    printf conflicting > /workspace/.state/server/.gradle/caches/local
'
docker run --rm --network none --user 0:0 \
    --mount "$mount" \
    --mount "type=volume,source=$volume,target=/var/cache/briareus,volume-subpath=caches/server/data,volume-nocopy" \
    --mount "type=volume,source=$volume,target=/home/agent,volume-subpath=.state/server,volume-nocopy" \
    -e TERMINAL_CACHE_ROOT=/workspace/caches/server/data \
    -e SERVER_MOUNT_PATH=/workspace "$image" /bin/sh -ec '
    test ! -L /home/agent/.gradle/caches
    test "$(cat /home/agent/.gradle/caches/local)" = conflicting
    test "$(cat /workspace/caches/server/data/gradle/caches/package)" = fixture-cache
    echo "conflicting Gradle directories retained: PASS"
'
docker run --rm --network none --user 0:0 --mount "$mount" --entrypoint /bin/sh "$image" -ec '
    chmod 0777 /workspace/caches/server
'
if start; then
    echo 'Unsafe cache parent must fail closed' >&2
    exit 1
fi
echo 'CACHE MOUNT ACCEPTANCE PASSED'
