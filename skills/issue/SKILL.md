---
name: issue
description: Resolve GitHub issues of this repository from start to end - find the ones that no other session holds, claim each with a branch and a worktree of its own, do the work until the issue's "Done when" holds, land it on main, and close the issue with what was done. Use whenever the user asks to work on, resolve, continue or finish issues, with or without numbers - "남은 이슈를 해결해줘", "github 이슈들을 해결해줘", "다른 세션이 안 하는 이슈를 해결해줘", "#27 진행해줘", or an issue's URL - and before starting any work that an open issue describes, even when the user doesn't say "issue".
argument-hint: "[number ...]"
---

# Resolving issues

Several sessions work on this repository at once.
When they share the main checkout, their uncommitted changes mix, and a commit of one takes files of another.
So each issue gets a branch named `issue-N` and a worktree of its own, and that branch is the claim: a second session that asks for the same number is refused.

The scripts below find the main checkout themselves, so they run from it or from any worktree.

## 1. See what is open and what is taken

```sh
skills/issue/scripts/open.sh
```

It lists each open issue as `free`, `taken`, or `blocked by` an open issue that GitHub records as its prerequisite, and under "Other work under way" the worktrees that no claim names and the folders with uncommitted files in the main checkout.
Read that last part against each free issue's **Where**: a session that started before this skill, or without it, holds an issue with no claim, and its files show there.
When an issue's folders are being edited, treat the issue as taken.
If `ListAgents` is available, the other sessions on this machine show there, and one can be asked with `SendMessage` what it is working on.

When the user named numbers, check them the same way, and say so if one is taken instead of working beside its holder.

## 2. Choose, and read

With numbers, take those.
Without, take every free issue, bugs first, then the ones that others wait on, then the small before the large.
An issue blocked by an open one waits until that one lands, even when the user names it; say so, and start it when the blocker closes.

Read each with `gh issue view N --comments`: the body's **Done when** is the target, and comments hold decisions made since.
An issue that offers options and names no choice needs the user's word before work starts; ask, and carry on with the others meanwhile.

## 3. One issue: do it in this session

```sh
skills/issue/scripts/claim.sh N
```

It makes `.claude/worktrees/issue-N` from `origin/main`, with a `user.bazelrc` that finds Rattle and shares the disk cache, and prints the path.
Enter it with `EnterWorktree` and its `path` (this skill is the instruction that tool asks for), or `cd` to it if that tool isn't there.
Then do the work as `.claude/agents/issue-worker.md` says, from "The work" through "Commit": that file is the one description of how an issue is done here, and a worker follows the same one.

## 4. Several issues: one worker each

Start one `issue-worker` agent per issue, all in one message so that they run together.
Each starts in a worktree of its own and claims its issue itself.

- **How many:** at most half the machine's cores (`nproc`), and give each `--cpus` of the cores divided by the workers, 2 at least, so that the builds don't starve each other.
- **Issues that touch the same files** go to one worker, one after the other, or the second starts when the first has landed.
- **The prompt** names the issue number and the `--cpus`, and adds only what the worker can't find out: what the conversation decided, which issues run beside it and the files those will edit, and anything the user asked for beyond the issue.
  The agent's definition already says how to set up, build, write notes, commit and report, so don't repeat it.

While they run, don't do their work a second time.

When a worker reports, read its diff before believing it:

```sh
git diff origin/main...issue-N --stat
git diff origin/main...issue-N
```

Check each **Done when** criterion against the diff and the evidence in the report.
If something is missing, send it back to the same worker with `SendMessage`, which keeps what it knows.

## 5. Land, one branch at a time

In the issue's worktree:

```sh
git fetch origin && git rebase origin/main
bazel test //...
git push origin HEAD:main
```

- The tests run after the rebase, because the rebase brought in what other sessions landed; Bazel reruns only what that touches.
- A conflict in a file under `notes/decisions/` or in `README.md` is two sessions adding sentences near each other: keep both.
- If the push is refused, another session landed first: fetch, rebase, test and push again, and never force.
- The commit's subject says what the change does, with no prefix, its body says in sentences what now holds, and `Closes #N.` stands on a line of its own.
  Attribution lines follow the user's own instructions.

## 6. Close and release

```sh
gh issue view N --json state -q .state        # "Closes #N." may have closed it already
gh issue comment N --body-file FILE           # "Done in <the commit's URL>: ..."
gh issue close N                              # if it is still open
```

The comment says, criterion by criterion, what now holds and how it was seen, and what was left out and where that went.
An issue that is only partly done stays open, with a comment that starts "Partly done in".

Then give the claim back, from outside the worktree (`ExitWorktree` with `keep` first, if you entered it):

```sh
skills/issue/scripts/release.sh N
```

It refuses if the branch holds anything that `origin/main` doesn't, so it can't lose work.
It also says when the main checkout is behind: bring a clean one forward with `git merge --ff-only origin/main`, and leave one with uncommitted files alone, since those are a session's work in progress.

## 7. Report

Tell the user, for each issue: the commit, whether each criterion was met and how that was seen, what wasn't done and why, and what is still claimed.
List the follow-up work that turned up.
File it as issues, as `skills/file-issues/SKILL.md` says, when the user asked for that; otherwise the list is enough.

## When an issue can't be finished

Commit what stands on the issue's branch, comment on the issue with what is done and what is open, keep the claim, and tell the user.
`release.sh --abandon N` throws the branch away with its commits, so it needs the user's word.
