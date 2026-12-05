#!/bin/sh
# Called only by the validated Server entrypoint before starting any jobs.
# All paths below are on the *same* /workspace mount; never copy a live store,
# move the Gradle User Home as a whole, or merge conflicting directories.
prepare_jvm_cache() {
    [ "${TERMINAL_HOME:-/home/agent}" = /home/agent ] || return 0
    state="$workspace/.state/server"
    # The private home mount must be the same leaf of the workspace.
    if [ -L "$workspace/.state" ] || [ -L "$state" ] ||
       [ "$(stat -c '%u:%g:%a' "$workspace/.state")" != 0:0:700 ] ||
       [ "$(stat -c '%u:%g:%a' "$state")" != 1000:1000:700 ] ||
       [ "$(stat -c '%d:%i' "$state")" != "$(stat -c '%d:%i' /home/agent)" ]; then
        echo '[Server Hand] JVM cache migration skipped: private home layout differs' >&2
        return 0
    fi

    # Restrict every parent to an actual UID1000-owned directory. Never
    # follow or replace a pre-existing custom user-home symlink.
    user_directory() {
        if [ -L "$1" ]; then return 1; fi
        if [ ! -e "$1" ]; then install -d -o 1000 -g 1000 -m 0700 "$1"; fi
        [ -d "$1" ] && [ "$(stat -c '%u:%g' "$1")" = 1000:1000 ]
    }

    relocate_leaf() {
        old="$1"
        new="$2"
        if [ -L "$old" ]; then
            # Existing custom configuration is not ours to replace.
            [ "$(readlink "$old")" = "$new" ] && [ -d "$new" ] && [ ! -L "$new" ]
            return
        fi
        if [ -L "$new" ]; then return 1; fi
        if [ -e "$old" ]; then
            [ -d "$old" ] && [ "$(stat -c '%u:%g' "$old")" = 1000:1000 ] || return 1
            [ ! -e "$new" ] || return 1
            inode=$(stat -c '%d:%i' "$old")
            # No overwrite; both parents are in the same workspace mount.
            mv -nT -- "$old" "$new" || return 1
            [ ! -e "$old" ] && [ "$(stat -c '%d:%i' "$new")" = "$inode" ] || return 1
        else
            user_directory "$new" || return 1
        fi
        ln -sT -- "$new" "$old" || return 1
        chown -h 1000:1000 "$old"
    }

    if user_directory "$state/.gradle" &&
       user_directory "$state/.gradle/wrapper" &&
       user_directory "$cache/gradle"; then
        relocate_leaf "$state/.gradle/caches" "$cache/gradle/caches" ||
            echo '[Server Hand] Gradle caches retain custom/conflicting layout' >&2
        relocate_leaf "$state/.gradle/wrapper/dists" "$cache/gradle/distributions" ||
            echo '[Server Hand] Gradle distributions retain custom/conflicting layout' >&2
    else
        echo '[Server Hand] Gradle home retains custom layout' >&2
    fi
    if user_directory "$state/.m2" && user_directory "$cache/maven"; then
        relocate_leaf "$state/.m2/repository" "$cache/maven/repository" ||
            echo '[Server Hand] Maven repository retains custom/conflicting layout' >&2
    else
        echo '[Server Hand] Maven home retains custom layout' >&2
    fi
}
