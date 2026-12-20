#!/usr/bin/env bash
# Gives a claim back: removes the worktree of an issue-* branch, its Bazel output, and the branch.
#
#   release.sh NUMBER|BRANCH            refuses unless everything on the branch is in origin/main and nothing is
#                                       uncommitted, so it can't lose work
#   release.sh --abandon NUMBER|BRANCH  removes it whatever it holds; only on the user's word
#
# Run it from outside the worktree it removes.
set -euo pipefail

abandon=false
if [ "${1:-}" = "--abandon" ]; then
    abandon=true
    shift
fi
[ $# -eq 1 ] || { echo "usage: release.sh [--abandon] NUMBER|BRANCH" >&2; exit 2; }

main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
branch=""
case "$1" in
    ''|*[!0-9]*) branch=$1 ;;
    *)
        for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/issue-*'); do
            case "-${other#issue-}-" in *"-$1-"*) branch=$other ;; esac
        done
        [ -n "$branch" ] || { echo "no issue-* branch names #$1" >&2; exit 1; } ;;
esac
git rev-parse -q --verify "refs/heads/$branch" >/dev/null || { echo "no branch $branch" >&2; exit 1; }
[ "$branch" != "main" ] || { echo "main is not a claim" >&2; exit 1; }

tree=$(git worktree list --porcelain | awk -v b="refs/heads/$branch" '
    /^worktree /{p=substr($0,10)} $1=="branch" && $2==b {print p}')
[ "$tree" != "$main" ] || { echo "$branch is checked out in the main checkout" >&2; exit 1; }
if [ -n "$tree" ]; then
    case "$PWD/" in "$tree"/*) echo "leave $tree first: this would remove the folder you are in" >&2; exit 1 ;; esac
fi

git -C "$main" fetch -q origin
if ! $abandon; then
    if ! git merge-base --is-ancestor "$branch" origin/main; then
        echo "$branch has commits that origin/main doesn't:" >&2
        git log --oneline "origin/main..$branch" >&2
        exit 1
    fi
    if [ -n "$tree" ] && [ -n "$(git -C "$tree" status --porcelain)" ]; then
        echo "$tree has uncommitted files:" >&2
        git -C "$tree" status --short >&2
        exit 1
    fi
fi

if [ -n "$tree" ]; then
    # Each worktree has a Bazel output base of its own, of 10 GB and more; the shared disk cache keeps what it built.
    if [ -L "$tree/bazel-out" ]; then
        (cd "$tree" && bazel clean --expunge >/dev/null 2>&1) || echo "couldn't remove the Bazel output of $tree" >&2
    fi
    git worktree unlock "$tree" 2>/dev/null || true
    git worktree remove --force "$tree"
    echo "removed worktree $tree"
fi
git branch -q -D "$branch"
echo "removed branch $branch"

behind=$(git -C "$main" rev-list --count HEAD..origin/main)
if [ "$behind" -gt 0 ]; then
    echo "the main checkout is $behind commits behind origin/main, with $(git -C "$main" status --porcelain | wc -l) files uncommitted"
fi
