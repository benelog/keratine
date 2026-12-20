#!/usr/bin/env bash
# Lists the live checks that a change can reach: every live_check target that depends on a package the change touches.
#
#   affected.sh [BASE]    the change is BASE (origin/main by default) to the working tree, uncommitted files included
#
# It prints one label a line, and nothing when the change reaches no live check.
set -euo pipefail

base=${1:-origin/main}
cd "$(git rev-parse --show-toplevel)"

packages=""
for folder in $( { git diff --name-only "$base"; git ls-files --others --exclude-standard; } | grep / | cut -d/ -f1 | sort -u); do
    case "$folder" in third_party) scope="//third_party/..." ;; *) scope="//$folder/..." ;; esac
    if [ -n "$(find "$folder" -name BUILD.bazel -print -quit 2>/dev/null)" ]; then
        packages="$packages $scope"
    fi
done
[ -n "$packages" ] || exit 0

bazel query "filter(':live_check\$', rdeps(//..., set($packages)))" 2>/dev/null | sort
