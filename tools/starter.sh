#!/bin/bash
# Builds, proves, tests and serves the modules of starter/ against this checkout, as a user would who copied one out:
#
#   tools/starter.sh           # both
#   tools/starter.sh sqlite    # one
#
# Each is copied to a new directory under $TMPDIR, where a build says which value is missing, and gets its two values
# filled in. RATTLE is the path in this checkout's user.bazelrc, whose other lines, such as --disk_cache, the copy takes
# over; Keratine comes from this checkout, uncommitted changes too, through --override_module, so the commit is filled
# in but not fetched. The copy's directory, its Bazel server and its output are gone when the script ends.
# It needs curl and pgrep, and prints `all starters passed`, or what failed, and exits with 1.
set -u
cd "$(dirname "$0")/.." || exit 1
root=$PWD
copy=""
pid=""

# program: the pid of the program that `bazel run`, whose pid is $pid, serves with. Bazel becomes the program that it
# runs, but Bazelisk stays as its parent and passes no SIGTERM on, only the program's exit status.
program() {
    local child
    child=$(pgrep -P "$pid" | head -n 1)
    echo "${child:-$pid}"
}

clean_up() {
    if [ -n "$pid" ]; then kill -KILL "$(program)" "$pid" 2>/dev/null; fi
    if [ -n "$copy" ]; then
        # Stops the copy's server too.
        (cd "$copy/app" && bazel clean --expunge >/dev/null 2>&1)
        rm -rf "$copy"
    fi
    pid=""
    copy=""
}
trap clean_up EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    echo "FAIL: $name: $*" >&2
    if [ -s "$copy/log" ]; then tail -n 60 "$copy/log" >&2; fi
    exit 1
}

# quietly COMMAND...: runs it with its output in the log, which fail shows, and says how long it took.
quietly() {
    local start=$SECONDS
    "$@" >"$copy/log" 2>&1 || fail "$*"
    echo "$name: $* ($((SECONDS - start)) s)"
}

# refuses VALUE: a build that stops at the empty VALUE, which its error names.
refuses() {
    if bazel build //:app >"$copy/log" 2>&1; then fail "it built with no $1"; fi
    grep -q "$1 is empty: fill it in at the top of MODULE.bazel" "$copy/log" || fail "the error doesn't name $1"
    echo "$name: with no $1, the error names it"
}

# fill_in NAME VALUE
fill_in() {
    sed -i "s|^$1 = \"\"\$|$1 = \"$2\"|" MODULE.bazel
    grep -qxF "$1 = \"$2\"" MODULE.bazel || fail "MODULE.bazel has no line for $1"
}

# request EXPECTED CURL_ARGS...: the last argument is the path.
request() {
    local expected="$1" answer
    shift
    answer=$(curl -sS --max-time 10 "${@:1:$#-1}" "http://127.0.0.1:$port${*: -1}" 2>&1)
    [ "$answer" = "$expected" ] || fail "${*: -1} answered $answer, not $expected"
}

# serves BAZEL_ARGS...: `bazel run` with them listens, answers, and exits with 0 on SIGTERM, within 15 s.
serves() {
    local start=$SECONDS status
    bazel run "$@" -- --port 0 "${options[@]}" >"$copy/log" 2>&1 &
    pid=$!
    port=""
    while [ -z "$port" ]; do
        kill -0 "$pid" 2>/dev/null || { pid=""; fail "bazel run $* ended before it listened"; }
        sleep 0.2
        port=$(sed -n 's|.*keratine: listening on http://0\.0\.0\.0:\([0-9]*\)$|\1|p' "$copy/log")
    done
    case "$name" in
        web)
            request '{"message":"Hello, Keratine"}' -d '{"name":"Keratine"}' /greetings
            ;;
        sqlite)
            request '{"id":1,"text":"buy tea"}' -d '{"text":"buy tea"}' /notes
            request '[{"id":1,"text":"buy tea"}]' /notes
            ;;
    esac
    kill -TERM "$(program)"
    for _ in $(seq 150); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then fail "bazel run $* didn't exit on SIGTERM"; fi
    wait "$pid"
    status=$?
    pid=""
    [ "$status" -eq 0 ] || fail "bazel run $* exited with $status on SIGTERM"
    rm -f "$copy"/app.db*
    echo "$name: bazel run $* serves, and exits with 0 on SIGTERM ($((SECONDS - start)) s)"
}

# The toolchain that links C, as a MODULE.bazel has it.
toolchain() {
    sed -n -e '/^bazel_dep(name = "rules_rust"/p' -e '/^rust = use_extension(/,/^register_toolchains(/p' "$1"
}

check() {
    name="$1"
    [ -f "$root/starter/$name/MODULE.bazel" ] || { echo "there is no starter/$name" >&2; exit 1; }
    copy=$(mktemp -d) || exit 1
    cp -r "$root/starter/$name" "$copy/app"
    cd "$copy/app" || exit 1

    cmp -s .bazelversion "$root/.bazelversion" || fail ".bazelversion isn't Keratine's"
    options=()
    if [ "$name" = sqlite ]; then
        [ "$(toolchain MODULE.bazel)" = "$(toolchain "$root/MODULE.bazel")" ] || fail "MODULE.bazel's toolchain isn't Keratine's"
        options=(--db "sqlite:$copy/app.db")
    fi

    refuses KERATINE_COMMIT
    fill_in KERATINE_COMMIT "$(git -C "$root" rev-parse HEAD)"
    refuses RATTLE
    fill_in RATTLE "$rattle"
    grep -v -e '--override_module=' "$root/user.bazelrc" >user.bazelrc
    echo "common --override_module=keratine=$root" >>user.bazelrc

    # The one with no proof first, since it finds a mistake in seconds.
    if [ "$name" = sqlite ]; then serves //:app_unproved; else serves --config=unproved //:app; fi
    quietly bazel test //...
    serves //:app
    serves --config=release //:app
    cd "$root" || exit 1
    clean_up
}

rattle=$(sed -n 's/^common --override_module=rattle=//p' user.bazelrc 2>/dev/null | tail -n 1)
if [ -z "$rattle" ]; then
    echo "user.bazelrc has no \`common --override_module=rattle=PATH\`, which says where Rattle is" >&2
    exit 1
fi
if [ $# -eq 0 ]; then set -- web sqlite; fi
for starter in "$@"; do check "$starter"; done
echo "all starters passed"
