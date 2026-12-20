---
name: tidy
description: Clean up what work on this repository leaves behind - git worktrees, merged and backup branches, stashes, containers named keratine-*, servers still listening, and Bazel output of worktrees that are gone - removing what can't lose work and asking about the rest. Use whenever the user asks to clean up, tidy or clear things after work, or to stop containers - "worktree랑 브랜치 정리해줘", "백업 브랜치는 삭제해줘", "메인 체크아웃 정리해", "컨테이너도 멈춰줘", "그것도 정리해", "다른 세션 끝나면 정리해줘" - and at the end of a session that made worktrees or started containers.
---

# Tidying up

Sessions here leave worktrees, branches, containers and tens of gigabytes of Bazel output.
Most of it is safe to remove, and some of it is another session's work in progress, which looks the same from outside.
So look first, remove what can't lose anything, and ask once about the rest.

## 1. Look

```sh
skills/tidy/scripts/survey.sh            # add --sizes to measure the Bazel output, which takes a minute
```

It changes nothing.
It marks each worktree and branch `SAFE`, when all of it is in `origin/main` and nothing is uncommitted, or `HOLDS WORK`, with what it holds and how long ago it was touched.

## 2. Whose is it

Before removing anything, sort what the survey shows into yours and not yours.

- What this session made is yours.
- A worktree touched within the last hour is in use, whatever its mark; leave it and list it.
- If `ListAgents` is available, it shows the other sessions on this machine, and one can be asked with `SendMessage` whether a worktree or a container is its own.
- Uncommitted files in the main checkout are a session's work in progress unless you wrote them.
  Never discard, stash or commit another session's files to make the checkout clean.
  Say which folders they are in and which open issue they look like, and leave them.

## 3. Remove what can't lose work

No question is needed for these, since everything in them is in `origin/main` or can be made again:

| What | How |
|---|---|
| A `SAFE` worktree, with its branch and its Bazel output | `skills/issue/scripts/release.sh BRANCH` |
| A `SAFE` branch without a worktree | `git branch -d BRANCH` |
| A stale worktree entry | `git worktree prune` |
| Bazel output of a folder that is gone | `chmod -R u+w DIR && rm -rf DIR`, for the paths the survey printed, each `~/.cache/bazel/_bazel_$USER/` and 32 hex digits |
| A running `keratine-*` container that no session is using | `docker stop NAME`, or `skills/live-check/scripts/servers.sh down NAME` |
| A clean main checkout behind `origin/main` | `git merge --ff-only origin/main` |

`release.sh` checks again and refuses when the branch holds anything that `origin/main` doesn't, so a wrong guess stops there.
A stopped container keeps its data and starts again with `docker start`, which is why stopping needs no question and `docker rm` does.

## 4. Ask about the rest, once

For everything that holds work, find out what would be lost, then ask the user about all of it in one question, not one at a time.

- **A branch or worktree marked `HOLDS WORK`:** `git log --oneline origin/main..BRANCH` and `git diff --stat origin/main...BRANCH`.
  A backup branch is often a copy of commits that landed under other hashes: `git cherry origin/main BRANCH` marks those with `-`.
  When every line is `-` and no file is uncommitted, nothing is unique, and it goes with `git branch -D` or `release.sh --abandon` without a question.
- **A stash:** `git stash show --stat stash@{N}`, and say what it holds.
- **A worktree with uncommitted files:** `git -C PATH status --short`.

Only on the user's word: `release.sh --abandon`, `git branch -D` of a branch with commits of its own, `git stash drop`, `docker rm`, deleting a branch on `origin`, and removing the shared disk cache.

## 5. Report

End with what was removed or stopped and how much disk it freed, what was kept and why, and what waits for the user's answer.
