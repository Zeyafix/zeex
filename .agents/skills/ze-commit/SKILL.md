---
name: ze-commit
description: Use when the developer asks to commit changes in the ZeEx repository, including requests to stage changes and create a local Git commit.
---

# Commit

Stage the selected changes, including new files and deletions, and create a local Git commit within the scope of the developer's request.

## Workflow

1. Determine the commit scope from the request, `git status --short`, `git diff`, and `git diff --cached`; read any new files to be included. If the developer names files, use that set; if they request all current changes, include the full set; otherwise, include changes from the current task. Preserve unrelated changes, including those already staged. Never include temporary files from `temp/`. If you cannot confidently separate unrelated changes, clarify the commit scope. This step is complete when every included change is accounted for within the request.
2. Review recent history with `git log -12 --format=%s` when the branch already has commits, and prepare a message using the rules below. Confirm that the checks required for these changes have run and that the relevant completion rules in [AGENTS.md](../../../AGENTS.md) are met (reversible states, human/agent parity, single source of truth, Windows/Android parity, temporary files kept inside `temp/`); run missing checks without repeating successful ones unless there is a reason. This step is complete when the message matches the actual changes and required checks pass; stop and report the cause of any blocking failure.
3. Stage the selected changes with `git add -- <paths>`, including new files and deletions. For partially included files, stage only the relevant hunks. Confirm no files under `temp/` are staged, and review `git diff --cached` and `git diff --cached --check`. If unrelated changes are already staged, preserve their staged state while excluding them from the commit being created. This step is complete when the exact contents of the upcoming commit have been verified; if there are no changes to commit, report that and finish.
4. Create the commit with `git commit`. For a multiline message, write it to a temporary file inside the ignored `temp/` directory (for example, `temp/ze-commit/message.txt`), confirm it remains ignored and untracked, and pass it with `git commit --file temp/ze-commit/message.txt` to preserve actual newlines. A request to commit authorizes creating the commit without asking for confirmation again. If Git or a hook fails, identify the cause; do not bypass hooks or repeat the same command without addressing the cause. This step is complete when Git confirms that the commit was created.
5. Check `git log -1 --format=fuller`, `git show --stat --oneline HEAD`, and `git status --short`. Report the hash, title, check results, and any remaining changes. This step is complete when you have confirmed that the commit contains the selected changes and all other changes are preserved.

## Impact

Run `cargo xtask impact` and inspect any changes in impact/ and tests/fixtures/ against the linked issue. Keep intentional generated deltas with the code that caused them. Never refresh a failing snapshot blindly. Keep benchmark reports and screenshots under temp/ out of the index. Include only the approved Markdown paths.

## Commit message

The title is a standard Conventional Commit in plain language (`type(scope): outcome`). Follow the repository's commit title conventions; look at recent Git history for examples, including language, type, and scope, once history exists. Mark breaking changes with `!` immediately before the colon (and add a `BREAKING CHANGE:` footer explaining incompatibility and migration when helpful). Prefer a short, human-readable title (aiming for ~72 characters or fewer) that explains why the change matters and uses ZeEx terminology (`developer`, `user`, `tab`, `session`, `PC access`). Name a concrete outcome supported by the changes; numerical improvements require measurements.

BAD

`feat(tabs): implement tab state persistence`

GOOD

`feat(tabs): preserve folder scroll position when users switch tabs`

BAD

`fix(editor): update text file save handler`

GOOD

`fix(editor): keep original line endings when saving edited text files`

The body may contain a list of changes in the imperative mood. Because ZeEx follows Issues Driven Development, reference the related GitHub issue in the body or footer when applicable (for example, `Refs #12`), avoiding auto-closing keywords in intermediate commits unless the commit itself intentionally resolves the issue:

```text
- Restore each tab's scroll position after switching between open tabs
- Share tab selection state between touch controls and agent actions

Refs #12
```

## Scope boundaries

Create a new local commit. Pushing and rewriting existing history require a separate request. Unstage selected changes with `git restore --staged -- <paths>`; undo a created commit upon a separate request with `git revert <hash>`.
