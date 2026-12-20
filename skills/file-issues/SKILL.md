---
name: file-issues
description: File GitHub issues for this repository in its own form - a title that states the lack and the remedy, then Where, What and Done when - one issue per piece of work that a session can finish. Use whenever the user asks to register, record or open issues for follow-up work, next steps, candidates, ideas or things that don't work yet - "이슈로 등록해줘", "다음 할 일은 이슈로 등록해줘", "후보도 이슈로 등록해줘", "새로운 이슈로 등록해줘" - also when the request comes in the middle of other work.
---

# Filing issues

An issue here is read later by a session that wasn't in this conversation, and often worked on by an agent that sees nothing else.
So it carries the reasoning that the conversation reached, names the files, and ends with a test of doneness that can be checked.
The repository is public: write nothing that isn't meant for it, such as a path under a home directory, a password that isn't a test fixture's, or a link to a session.

## Before writing

- **Find what is already filed:** `gh issue list --state all --limit 100`, and `--search WORDS` for the topic.
  Add to an open issue with a comment instead of filing a second one, and refer to related ones as `#N`.
- **Check the claim against the code.**
  An issue that says something is missing is wrong if a later commit added it; look before you write.
- **Split by what one session can finish.**
  A general piece and its user are two issues, as `kera-hpack` (#28) and HTTP/2 in the client (#29) are, and the second says that it waits on the first, in its text and as a GitHub relation ("Relations" below).
- **Take the reasoning from the conversation.**
  When the user and you weighed options, the issue says which were weighed and what was decided, or that it is undecided and what the choice turns on.

## The form

**Title:** the lack as a fact, a colon, and the remedy.

- `A waiting connection holds a worker thread: serve idle and stalled clients without one`
- `HTML escaping is tested, not proved: give escape_html a contract in kera-template`
- `A head that arrives whole is taken past max_head_bytes: refuse it with 431 as an unfinished one is`

**Body**, in English, one sentence per line:

```markdown
**Where:** `keratine-core/src/server.rs` (`advance`), `notes/decisions/server.md`

**What**
What is the case now, why it matters, and how it came up, in a few sentences that someone new to the topic can follow.
Name the standard or the precedent that the work follows, such as an RFC's section or how Spring does it.

- One piece of the work, with the detail that would otherwise be rediscovered.
- A test, and what it uses as the source of truth.
- For a proof: what the contract should say, and "plant a bug for each contract before trusting it".

**Done when**
Something that can be seen: a command that passes, an output line, a contract that the build proves, and what the file under `notes/decisions/` says afterwards.
```

- **Where** lists the files and functions to change and the notes to update; a crate that doesn't exist yet is "a new `kera-name`".
- **What** states starting points as starting points.
  For a review, say "these came up, as starting points, not conclusions", so that the worker checks them.
- **Done when** is what the worker aims at and the lander checks, so "works well" is not one.
  Say what is allowed to be left out, and where that has to be written down.

**Label:** `bug` for behaviour that is wrong now, `documentation` for notes and skills alone, `enhancement` for the rest.

## Filing

Write each body to a file in the scratch directory, then:

```sh
gh issue create --title "TITLE" --label enhancement --body-file FILE
```

### Relations

What an issue waits on is also a GitHub relation, "blocked by", so that GitHub shows it on both issues and `skills/issue/scripts/open.sh` doesn't offer the blocked one as free.
An issue waits on another when it builds on what the other makes, or when both change the same code and one has to land first; say which in the text, since the relation doesn't.
The API takes the blocking issue's `id`, not its number:

```sh
blocker=$(gh api repos/{owner}/{repo}/issues/56 -q .id)
gh api -X POST repos/{owner}/{repo}/issues/59/dependencies/blocked_by -F issue_id=$blocker
gh api repos/{owner}/{repo}/issues/59/dependencies/blocked_by -q '[.[].number]'   # read it back
```

`{owner}/{repo}` is filled in by `gh` from the checkout.
A wait on something outside the repository, such as a release upstream (#40), has no issue to point at: it goes in the text, with the `blocked` label.
An issue split into steps that each stand alone, as #37, #38 and #39 were for HTTPS, chains them by "blocked by", one after the other.
Sub-issues (`gh api -X POST repos/{owner}/{repo}/issues/N/sub_issues -F sub_issue_id=ID`) are for an issue that is only the sum of its parts; this repository has used none so far.
A prerequisite found after filing gets the relation then, with a comment that says why.

Then tell the user each issue's number, title and URL, and which waits on which.

A decision made after an issue is filed goes on it as a comment that starts with the date, as "Decided on 20 December 2026: …", so that the issue's reader finds it.
