#!/usr/bin/env bash
# Shows what work has left behind, and changes nothing: worktrees, branches, stashes, the main checkout,
# containers named keratine-*, servers still listening, and Bazel output of worktrees that are gone.
#
#   survey.sh [--sizes]    --sizes measures each leftover Bazel output base, which takes a minute
set -uo pipefail

sizes=false
[ "${1:-}" = "--sizes" ] && sizes=true

main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
cd "$main" || exit 1
git fetch -q origin 2>/dev/null || echo "(couldn't fetch origin; everything below is against the last fetch)"

merged() {  # is everything on this ref in origin/main?
    git merge-base --is-ancestor "$1" origin/main 2>/dev/null
}

touched() {  # minutes since anything in a worktree changed: its newest uncommitted file, or its last commit
    local tree=$1 newest
    newest=$(git -C "$tree" log -1 --format=%ct 2>/dev/null || echo 0)
    while IFS= read -r file; do
        [ -e "$tree/$file" ] || continue
        t=$(stat -c %Y "$tree/$file" 2>/dev/null || echo 0)
        [ "$t" -gt "$newest" ] && newest=$t
    done < <(git -C "$tree" status --porcelain 2>/dev/null | cut -c4- | sed 's/.* -> //')
    echo $(( ($(date +%s) - newest) / 60 ))
}

echo "Main checkout: $main"
echo "  on $(git branch --show-current), $(git rev-list --count origin/main..HEAD) ahead of and $(git rev-list --count HEAD..origin/main) behind origin/main, $(git status --porcelain | wc -l) files uncommitted, last touched $(touched "$main") minutes ago"

echo
echo "Worktrees"
none=true
while IFS=$'\t' read -r path branch locked; do
    [ "$path" = "$main" ] && continue
    none=false
    ahead=$(git -C "$path" rev-list --count origin/main..HEAD 2>/dev/null || echo "?")
    dirty=$(git -C "$path" status --porcelain 2>/dev/null | wc -l)
    if [ "$dirty" -eq 0 ] && merged "$(git -C "$path" rev-parse HEAD)"; then
        verdict="SAFE: clean, and all of it is in origin/main"
    else
        verdict="HOLDS WORK: $ahead commits that origin/main lacks, $dirty files uncommitted"
    fi
    echo "  ${path#"$main"/}  [${branch:-detached}]${locked:+ locked}"
    echo "      $verdict; last touched $(touched "$path") minutes ago$([ -L "$path/bazel-out" ] && echo "; has Bazel output")"
done < <(git worktree list --porcelain | awk '
    function flush() { if (p != "") print p "\t" b "\t" l; p = ""; b = ""; l = "" }
    /^worktree /{flush(); p=substr($0,10)} $1=="branch"{b=$2; sub("refs/heads/","",b)} $1=="locked"{l="locked"}
    END{flush()}')
$none && echo "  none"
git worktree prune --dry-run 2>/dev/null | sed 's/^/  stale entry: /'

echo
echo "Branches without a worktree"
none=true
checked=$(git worktree list --porcelain | sed -n 's/^branch refs\/heads\///p')
for branch in $(git for-each-ref --format='%(refname:short)' refs/heads); do
    printf '%s\n' "$checked" | grep -qxF "$branch" && continue
    none=false
    if merged "$branch"; then
        echo "  $branch  SAFE: all of it is in origin/main"
    else
        echo "  $branch  HOLDS WORK: $(git rev-list --count "origin/main..$branch") commits that origin/main lacks, the last $(git log -1 --format=%cr "$branch")"
    fi
done
$none && echo "  none"
remote=$(git for-each-ref --format='%(refname:short)' refs/remotes/origin | grep -v -e '^origin$' -e '^origin/HEAD$' -e '^origin/main$')
[ -n "$remote" ] && echo "  on origin besides main: $(echo $remote)"

echo
echo "Stashes"
if [ -n "$(git stash list)" ]; then git stash list | sed 's/^/  /'; else echo "  none"; fi

echo
echo "Containers named keratine-*"
if command -v docker >/dev/null 2>&1; then
    list=$(docker ps -a --filter name=keratine- --format '{{.Names}}  {{.Image}}  {{.Status}}' 2>/dev/null | sed 's/^/  /')
    echo "${list:-  none}"
else
    echo "  docker isn't installed"
fi

echo
echo "Listening on the example's ports"
ports=$(ss -ltnpH 2>/dev/null | awk '$4 ~ /:(8080|4000|4318)$/ {print "  " $4 "  " $NF}')
echo "${ports:-  none}"

echo
echo "Bazel output of folders that are gone"
none=true
for file in "$HOME"/.cache/bazel/_bazel_"$USER"/*/DO_NOT_BUILD_HERE; do
    [ -f "$file" ] || continue
    workspace=$(cat "$file")
    [ -d "$workspace" ] && continue
    none=false
    base=$(dirname "$file")
    if $sizes; then size=$(du -sh "$base" 2>/dev/null | cut -f1); else size=""; fi
    echo "  $base${size:+  $size}  (was $workspace)"
done
$none && echo "  none"
