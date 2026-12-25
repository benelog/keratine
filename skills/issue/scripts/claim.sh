#!/usr/bin/env bash
# Claims issues for one piece of work: a branch named issue-N (or issue-N-M for several) and a worktree of its own.
# The branch is the claim. Another session that asks for the same number is refused, and open.sh shows it as taken.
#
#   claim.sh [--cpus N] NUMBER...           a new worktree, .claude/worktrees/issue-N, from origin/main
#   claim.sh --here [--cpus N] NUMBER...    renames the branch of the worktree you are in, as a subagent that the
#                                           harness gave a worktree does
#
# Either way the worktree gets a user.bazelrc: the main checkout's, which says where Rattle is, with the disk cache
# that the worktrees share, and with --cpus a limit on Bazel's jobs for when several worktrees build at once.
set -euo pipefail

here=false
cpus=""
numbers=()
while [ $# -gt 0 ]; do
    case "$1" in
        --here) here=true ;;
        --cpus) shift; cpus="${1:?--cpus needs a number}" ;;
        ''|*[!0-9]*) echo "usage: claim.sh [--here] [--cpus N] NUMBER..." >&2; exit 2 ;;
        *) numbers+=("$1") ;;
    esac
    shift
done
[ ${#numbers[@]} -gt 0 ] || { echo "usage: claim.sh [--here] [--cpus N] NUMBER..." >&2; exit 2; }

main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
top=$(git rev-parse --show-toplevel)
branch="issue-$(printf '%s\n' "${numbers[@]}" | sort -nu | paste -sd- -)"
current=$(git -C "$top" branch --show-current)

# A number is taken if any issue-* branch names it, except the branch this call would keep.
for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/issue-*'); do
    if $here && [ "$other" = "$current" ]; then
        continue
    fi
    for number in "${numbers[@]}"; do
        case "-${other#issue-}-" in
            *"-$number-"*)
                where=$(git worktree list --porcelain | awk -v b="refs/heads/$other" '
                    /^worktree /{p=substr($0,10)} $1=="branch" && $2==b {print p}')
                echo "#$number is taken: branch $other${where:+ at $where}" >&2
                exit 1 ;;
        esac
    done
done

git fetch -q origin

if $here; then
    [ "$top" != "$main" ] || { echo "--here is for a worktree, and this is the main checkout" >&2; exit 1; }
    [ -n "$current" ] || { echo "this worktree is on no branch" >&2; exit 1; }
    [ "$current" = "$branch" ] || git -C "$top" branch -m "$branch"
    tree=$top
else
    tree="$main/.claude/worktrees/$branch"
    git worktree add -q -b "$branch" "$tree" origin/main
fi

if [ "$tree" != "$main" ]; then
    cache="${KERATINE_DISK_CACHE:-$HOME/.cache/bazel-disk-keratine}"
    {
        if [ -f "$main/user.bazelrc" ]; then
            grep -v -e '--disk_cache=' -e '--local_resources=cpu=' "$main/user.bazelrc" || true
        else
            echo "warning: $main/user.bazelrc is missing, so this worktree can't find Rattle" >&2
        fi
        echo "common --disk_cache=$cache"
        # Bazel sets no limit of its own, and this cache once grew to 412G in six days.
        echo "common --experimental_disk_cache_gc_max_size=100G"
        [ -z "$cpus" ] || echo "build --local_resources=cpu=$cpus"
    } > "$tree/user.bazelrc"
fi

rattle=$(sed -n 's/.*--override_module=rattle=//p' "$tree/user.bazelrc" | head -1)
echo "branch    $branch"
echo "worktree  $tree"
echo "base      $(git -C "$tree" merge-base HEAD origin/main | cut -c1-7) (origin/main is $(git rev-parse --short origin/main))"
[ -z "$rattle" ] || echo "rattle    $rattle (its skill: $(dirname "$rattle")/skills/rattle/SKILL.md)"
