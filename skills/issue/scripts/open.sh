#!/usr/bin/env bash
# Lists the open issues, and for each whether a branch claims it (claim.sh), then the other work that is under way:
# worktrees that no issue-* branch names, and what is uncommitted in the main checkout.
# That last part matters because a session may be working on an issue without having claimed it.
set -euo pipefail

main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
git -C "$main" fetch -q origin 2>/dev/null || echo "(couldn't fetch origin; counts are against the last fetch)"

# "branch<TAB>path" for every worktree that is on a branch.
trees=$(git worktree list --porcelain | awk '
    /^worktree /{p=substr($0,10)} $1=="branch"{sub("refs/heads/","",$2); print $2 "\t" p}')

state() {  # what a worktree holds beyond origin/main
    local ahead dirty
    ahead=$(git -C "$1" rev-list --count origin/main..HEAD 2>/dev/null || echo "?")
    dirty=$(git -C "$1" status --porcelain 2>/dev/null | wc -l)
    echo "$ahead commits ahead, $dirty files uncommitted"
}

repo=$(gh repo view --json nameWithOwner -q .nameWithOwner)
blockers() {  # the open issues that GitHub records as blocking issue $1, as "#N, #M"
    gh api "repos/$repo/issues/$1/dependencies/blocked_by" \
        --jq '[.[] | select(.state == "open") | "#\(.number)"] | join(", ")' 2>/dev/null || true
}

echo "Open issues"
gh issue list --state open --limit 100 --json number,title,labels,assignees \
    --jq 'sort_by(.number)[] | "\(.number)|\([.labels[].name]|join(","))|\([.assignees[].login]|join(","))|\(.title)"' |
while IFS='|' read -r number labels assignees title; do
    holder=""
    for branch in $(git for-each-ref --format='%(refname:short)' 'refs/heads/issue-*'); do
        case "-${branch#issue-}-" in *"-$number-"*) holder=$branch ;; esac
    done
    if [ -n "$holder" ]; then
        path=$(printf '%s\n' "$trees" | awk -F'\t' -v b="$holder" '$1==b{print $2}')
        if [ -n "$path" ]; then
            status="taken  $holder at ${path#"$main"/} ($(state "$path"))"
        else
            status="taken  $holder, a branch with no worktree"
        fi
    else
        waits=$(blockers "$number")
        if [ -n "$waits" ]; then
            status="blocked by $waits"
        else
            status="free"
        fi
    fi
    printf '#%-4s %s\n      %s%s%s\n' "$number" "$title" "$status" "${labels:+  [$labels]}" "${assignees:+  assigned to $assignees}"
done

echo
echo "Other work under way"
found=false
while IFS=$'\t' read -r branch path; do
    [ -n "$branch" ] || continue
    case "$branch" in issue-*) continue ;; esac
    [ "$path" != "$main" ] || continue
    found=true
    echo "  worktree ${path#"$main"/} on $branch ($(state "$path"))"
done <<< "$trees"
dirty=$(git -C "$main" status --porcelain | wc -l)
if [ "$dirty" -gt 0 ]; then
    found=true
    echo "  the main checkout has $dirty files uncommitted, by top-level folder:"
    git -C "$main" status --porcelain | cut -c4- | cut -d/ -f1 | sort | uniq -c | sed 's/^/    /'
fi
$found || echo "  none"
