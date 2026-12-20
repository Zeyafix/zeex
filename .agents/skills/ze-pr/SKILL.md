---
name: ze-pr
description: Use when the developer asks to create or open a pull request for changes in the ZeEx repository.
---

# Pull Request

Create a pull request in `Zeyafix/zeex` for the developer's requested change. Write the entire PR in English, including the title, body, media captions, and generation attribution.

## Branches

Start regular work from origin/nightly and target nightly. Only accepted stable releases target main. After a release, integrate main back into nightly. Substitute the actual base in all checks and commands below for release work. Require passing CI before merge.

## Workflow

1. Identify the requested problem, linked GitHub issue(s), current branch, target repository (`Zeyafix/zeex`), and working tree state. Read `git status --short`, local diffs, and any new files in scope. Preserve unrelated work. ZeEx follows Issues Driven Development ([AGENTS.md](../../../AGENTS.md)): if the PR implements a feature or fixes a bug without an associated GitHub issue, find the matching issue or report/create one before submission. If commits are needed, read [the commit skill](../ze-commit/SKILL.md) and follow its workflow within the requested scope. This step is complete when the proposed PR has one clear purpose, its issue link is clear, and every intended change is accounted for.
2. Before opening the PR, fetch the latest integration branch with `git fetch origin` and bring the PR branch up to date with `origin/nightly` (when `origin/nightly` exists). Follow repository integration conventions; otherwise merge `origin/nightly` into the PR branch to preserve existing history. Preserve uncommitted work before integration. Resolve conflicts within the requested scope; report conflicts that require a developer decision. Stale branches and their conflicts cause failures during review. This step is complete when the fetched `origin/nightly` is an ancestor of the PR branch (`git merge-base --is-ancestor origin/nightly HEAD` succeeds) and no conflicts remain.
3. Check whether a PR already exists for this branch, including open, closed, and merged PRs. Use the repository's available GitHub tool or CLI, for example `gh pr list --head <branch> --state all`, and confirm the source repository for fork branches. Reuse an open PR for the same work instead of creating a duplicate; inspect closed or merged PRs before deciding whether the remaining changes warrant a new PR. Review the local comparison with `origin/nightly`: `git log --oneline origin/nightly..HEAD`, `git diff --stat origin/nightly...HEAD`, and `git diff origin/nightly...HEAD`. Keep one problem per PR. If the description needs "also", split the unrelated work into separate PRs instead of merely rewording it. This step is complete when every changed file serves the requested problem and the existing-PR decision is explicit; if no changes remain, report that and finish.
4. Run the checks required for the final changes after integration and collect any required UI evidence. Apply the completion checklist from [AGENTS.md](../../../AGENTS.md): reversible states for functionality, equivalent user actions for humans and AI agents, single source of truth, and temporary files confined to `temp/`. Write the title and body using the rules below. This step is complete when required checks pass, required evidence is available, and the description accurately represents the final diff; report any blocking failure before submission.
5. Push the prepared branch and create the PR, or update the existing open PR for this work. A request to create a PR authorizes the necessary push and PR submission; do not ask for the same permission again. Use an available GitHub tool or `gh`; prefer structured title/body arguments. With `gh`, write the exact Markdown body to a temporary file inside the ignored `temp/` directory (for example, `temp/ze-pr/body.md`), confirm it stays ignored and untracked, and use `--body-file` to preserve real newlines. Specify the head branch and `nightly` base explicitly. Recheck for an open PR immediately before creation. This step is complete when GitHub confirms the created or updated PR.
6. Read back the PR and verify its URL, head, base, linked issue(s), title, body, and published changes. Report the URL, check results, and any material limitations. This step is complete when the remote PR matches the reviewed local changes and all required description sections are present in English.

## Title

Use a standard Conventional Commit in plain language. Follow the repository's commit title conventions; consult [the commit title rules](../ze-commit/SKILL.md#commit-message), recent Git history, and recent merged PR titles for type and scope examples. Prefer a short, human-readable title that explains why the change matters and uses ZeEx terminology (`developer`, `user`, `tab`). Describe a concrete outcome supported by the diff.

BAD

`feat(tabs): implement tab persistence`

GOOD

`feat(tabs): restore open folder tabs when users reopen ZeEx`

BAD

`fix(image-editor): update crop overlay layout`

GOOD

`fix(image-editor): keep crop handles reachable on narrow Android screens`

## Description

Use the following section order. Scale the detail to the change, keeping the explanation understandable without the original conversation.

### Summary

Start the body with `## Summary`. Explain the problem in simple language, grounded in the linked issue and the developer's request, then explain the solution and resulting behavior. Lead with the user's experience (and AI-agent parity when relevant). Link the related GitHub issue(s) at the end of Summary using `Closes #<number>` when merging the PR fully resolves the issue, or `Refs #<number>` for partial work under a parent issue.

BAD

`Updated the text editor view model and refactored the save pipeline to reuse the shared file write helper.`

GOOD

`Closing a modified text file in ZeEx discarded unsaved edits without warning, causing users to lose work. Users now see a save-or-discard prompt backed by the same file write action available to AI agents.`

`Closes #14`

These examples illustrate wording, not claims about the current implementation. Describe only behavior supported by the PR.

### Changes

After Summary, add `## Changes`. Describe the actual changes with imperative verbs, for example:

```markdown
- Prompt users to save or discard changes before closing a modified text file.
- Route UI saves and AI-agent file writes through the same storage action.
```

### Impact

Include an Impact section in every PR after Changes. Run `cargo xtask impact` and `cargo xtask compare origin/nightly HEAD` on the reviewed revision. Report relevant before and after values, units, quality and dependency changes, user-visible behavior, regressions, and reasons for changed expectations. Flag a first baseline explicitly. Distinguish reproducible counters from measurements. Compare both builds with the same scenario, hardware and profile for performance claims. State which dimensions were unchanged, inapplicable or unmeasured. Keep raw reports under temp/reports/. Never infer device performance or UI parity from a core test.

### UI Changes

For UI changes in either the Android app or the PC file-access interface, add `## UI Changes` after Impact. Include actual before, after and difference images showing comparable states on the same Android device/emulator configuration (or the same native Windows viewport, DPI and theme) and clearly identifying the changed behavior. For motion or timing changes, include a short video demonstrating the behavior (native device/emulator resolution for Android UI, or 1920x1080 for Windows UI).

Store all temporary PR files, including images, videos, and the Markdown body, in the repository's ignored `temp/` directory (for example, `temp/ze-pr/`). Confirm that files stored under `temp/` are ignored by Git and remain untracked. Upload evidence media as PR attachments only; do not stage or commit temporary files. Before submission, verify that the PR diff contains no temporary files or evidence media.

Upload this evidence through GitHub CLI with `--attach`, following [GitHub's attachment documentation](https://docs.github.com/en/github-cli/github-cli/attaching-files-with-github-cli). Push access is required. Repeat the flag for each distinct file. Reference the same local paths in the body's UI Changes section so the CLI replaces them with uploaded URLs in place; unreferenced attachments are appended after the body and would displace the final generation attribution.

For example, save the complete PR body to `temp/ze-pr/body.md` with this fragment:

```markdown
## UI Changes

![Before: folder tab bar with five open tabs](temp/reports/before.png)

![After: folder tab bar with five open tabs](temp/reports/after.png)

![Difference](temp/reports/diff.png)

Tab switching transition

![](temp/reports/tab-switch.mp4)
```

Run from the repository root, using the actual title, branch, and file paths:

```text
gh pr create --base nightly --head <branch> --title "<title>" --body-file temp/ze-pr/body.md --attach temp/reports/before.png --attach temp/reports/after.png --attach temp/reports/diff.png --attach temp/reports/tab-switch.mp4
```

For an existing PR, use `gh pr edit <number> --body-file <path>` with the same attachment flags. Omit the video reference and flag when motion or timing is unaffected. Keep each video reference alone in its paragraph to render a player; videos do not support alt text. Verify the published media renders within UI Changes.

Capture evidence using the environment's permitted Android emulator/device or native Windows tools. If required media cannot be captured or attached (for example, no emulator, device, or preview runtime is available), finish the other preparation and report the specific missing evidence before submission.

### Testing

After Impact and any UI Changes section, add `## Testing`. List the checks actually performed for this PR and their outcomes. Include relevant automated tests, manual or emulator checks, and verification of the `AGENTS.md` checklist (reversibility, human/agent parity, single source of truth, Windows/Android parity, and clean `temp/` handling). Distinguish passed, failed, and skipped checks; explain material coverage gaps. Never present a planned or unavailable check as passed.

### Generation attribution

End the body with a sentence identifying the actual model, tool or application, and harness used to make the PR. For example:

`Generated by GPT-6 Astra in T3 Code using the Codex harness.`

Use only identities established by the current environment. The example is not a default attribution; mark any unavailable identity as unknown instead of guessing.

## Scope boundaries

Creating a PR does not authorize merging it, deleting branches, or force-pushing rewritten history. Preserve existing history unless the developer has authorized rewriting it. To withdraw a PR, close it on a separate request; reopen it if requested and supported by its state. Report authentication, permission, or tool failures with their concrete cause rather than retrying unchanged commands.
