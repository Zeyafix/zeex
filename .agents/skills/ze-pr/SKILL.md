---
name: ze-pr
description: Draft, review, create, and update pull requests in the ZeEx repository with plain-English outcome-focused titles, a concise body, honest testing results, and before/after evidence for visual changes. Use when preparing a PR title or description, opening a PR, or updating its presentation.
---

# Pull Request

Write every PR title, body section, media label, and generation credit in English. Explain the change to a reader who has not seen the conversation or diff. Favor clarity and brevity over exhaustive detail.

## Branches

Start regular work from `origin/nightly` and target `nightly`. Only accepted stable releases target `main`. After a release, integrate `main` back into `nightly`. Substitute the actual base in all checks and commands below for release or stacked work. Require passing CI before merge.

## Understand the PR

- Identify the requested problem, linked GitHub Issue(s), current branch, target repository (`Zeyafix/zeex`), and working tree state. Read `git status --short`, local diffs, and any new files in scope while preserving unrelated work.
- Inspect the complete diff against the intended base branch (`git log --oneline origin/nightly..HEAD`, `git diff --stat origin/nightly...HEAD`, and `git diff origin/nightly...HEAD`). Keep one problem per PR; if the description needs "also", split unrelated work into separate PRs instead of rewording it. The final diff is the source of truth for the title and body.
- ZeEx follows Issues Driven Development ([AGENTS.md](../../../AGENTS.md)): review linked GitHub Issues and verify every acceptance criterion before claiming completion. If a feature or bug fix has no associated Issue, find the matching one or report/create it before submission (release syncs between `nightly` and `main` do not require a separate Issue).
- Gather the checks actually performed (including `cargo xtask impact` and `cargo xtask compare --markdown origin/nightly HEAD` to inspect deterministic snapshot changes) and determine whether the diff changes the visible UI of the Android app, the portable Windows client, or both, including motion or timing behavior.
- When scope or verification results change during review or rework, rewrite the title and body around the final implementation. Leave out abandoned approaches and conversational history unless they explain a relevant tradeoff.

## Title

Use `type(scope): plain English outcome`, matching [the commit title rules](../ze-commit/SKILL.md#commit-message), recent Git history, and recent merged PR titles. Choose a conventional type (`feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`, or `chore`) and include a short scope when it helps.

Mark breaking changes with `!` immediately before the colon (for example, `refactor(session)!: migrate saved PC sessions to native clients`).

Write a short, human-readable outcome using an imperative verb (`let`, `keep`, `restore`, `prevent`, `expose`) and ZeEx terminology (`developer`, `user`, `tab`, `session`, `PC access`). Aim for about 72 characters or fewer so titles do not truncate in GitHub PR lists. Keep internal crate names, file paths, symbol names, and algorithms out of the description; an established area name may remain in the scope. Omit the final period.

Examples, assuming the diff supports the stated outcome:

- Weak: `feat(tabs): implement tab persistence`
  Better: `feat(tabs): restore open folder tabs when users reopen ZeEx`
- Weak: `fix(image): update rotation layout in zeex-uniffi`
  Better: `fix(image): keep rotate controls reachable on narrow Android screens`
- Weak: `feat(pc): add WebSocket session handler in zeex-server`
  Better: `feat(pc): keep PC sessions open across multiple CLI commands`

## Description

Use the following sections in this exact order. Begin the body with `## Summary`; place no introduction above it. Include `## UI Changes` and `## Breaking Changes & Risks` only when applicable. Always include `## Summary` and `## Testing`, then finish with the generation attribution.

### Summary

In one short plain-English paragraph, explain the user's or developer's problem first, grounded in the linked Issue and request, then explain the solution and resulting behavior. Lead with the user's experience (and AI-agent parity when relevant), describing only behavior supported by the diff.

Do not add a separate `## Changes` section. When a PR spans several distinct user- or developer-visible capabilities that would crowd a single paragraph, add 2–5 short, plain-English outcome bullets directly below the paragraph, starting each bullet with an imperative verb.

Keep file lists, internal symbol names, commit recaps, and raw YAML snapshot counts out of the body — GitHub's diff and the automated `PR Impact` sticky comment from CI already present those. Mention an `impact/` or `tests/fixtures/` shift only when explaining why a non-obvious change or warning is expected.

End `Summary` with a dedicated line (or one line per keyword) linking tracked GitHub Issues when applicable:

- Use `Closes #N` or `Fixes #N` only when the PR targets `nightly` and satisfies every acceptance criterion of that Issue.
- Use `Refs #N` (or `Part of #N`) for partial work, umbrella/epic Issues, or stacked PRs targeting an intermediate integration branch. Format multiple references cleanly on one line per keyword (for example, `Refs #53, #17, #18`) without trailing-space Markdown line breaks.
- Omit the Issue line when there is no tracked Issue (for example, a release sync between `nightly` and `main`).

Hypothetical ZeEx example:

> Closing a modified text file in ZeEx discarded unsaved edits without warning, causing users to lose work. Users now see a save-or-discard prompt backed by the same shared file write action available to AI agents.
>
> Closes #14

### UI Changes (conditional)

Include this section only when the PR changes the visible UI of the Android app, the portable Windows client, or both. Match the evidence to the change and affected platforms:

- Static visual changes: include one `Before` image and one `After` image per affected platform whose visible layout or rendering changed (Windows, Android, or one pair each when both platforms changed). Add a pixel-difference image (`diff.png`) only when it genuinely clarifies subtle layout, spacing, or theme shifts; omit it for new screens, navigation changes, or major redesigns where pixel diffs are mostly noise.
- Dynamic visual changes (animations, transitions, gestures, or timing): include one short `Before` video and one short `After` video per affected platform (or a single `After` video when adding a brand-new transition with no prior behavior):
  - Windows / desktop landscape recordings: actual encoded resolution must be **1920 x 1080 pixels** with readable text during playback.
  - Android / mobile portrait recordings: preserve native portrait aspect ratio at **at least 1080 pixels on the shorter edge** (or native device/emulator resolution if lower, without artificial upscaling) with readable text during playback.
  - Verify the saved videos; window or emulator sizing alone does not establish encoded resolution. Use framing and scale that keep text legible; enlarging an unreadable recording is insufficient.
- New screens or flows: capture the prior entry point or parent view as `Before` (for example, the folder toolbar before adding a new panel) and the new screen as `After`.
- If the PR contains both distinct static and dynamic visual changes, include evidence for both.

Present static `Before` and `After` image pairs side-by-side in a two-column Markdown table (`| Before: ... | After: ... |`) so portrait Android captures and Windows layouts compare without excessive scrolling. Keep each video reference alone in its clearly labeled paragraph so GitHub renders an inline video player cleanly (videos do not support alt text). When showing both platforms, group them under `### Windows` and `### Android`.

Use the same representative data, scenario, Android device/emulator configuration (or native Windows viewport, DPI, and theme), and framing within each pair. Capture real behavior from the PR's base and final versions; never fabricate screenshots, recordings, or visual claims.

Store all temporary PR files — including the Markdown body, intermediate captures, screenshots, and videos — strictly inside the repository's ignored `temp/` directory (for example, `temp/ze-pr/` and `temp/reports/`), following [AGENTS.md](../../../AGENTS.md). Confirm that files under `temp/` remain ignored and untracked. Upload final media as PR attachments only; never stage or commit temporary files or evidence media.

#### Upload media with GitHub CLI

Check `gh pr create --help` or `gh pr edit --help` for `--attach` before choosing another upload route. When supported, prefer `gh` to upload images and videos with its existing authentication (push access is required), following [GitHub's attachment documentation](https://docs.github.com/en/github-cli/github-cli/attaching-files-with-github-cli). Repeat `--attach` for each distinct file and reference the matching paths in `--body-file` (resolved relative to `--body-file`'s directory, with the working directory as fallback) so `gh` rewrites them in place; unreferenced attachments are appended after the body and would displace the final generation attribution.

Example fragment in `temp/ze-pr/body.md`:

```markdown
## UI Changes

### Android

| Before: folder list with five open tabs | After: updated folder tab bar |
| --- | --- |
| ![Before: folder list with five open tabs](temp/reports/android-before.png) | ![After: updated folder tab bar](temp/reports/android-after.png) |

Before: tab switching transition

![](temp/reports/android-tab-before.mp4)

After: tab switching transition

![](temp/reports/android-tab-after.mp4)
```

Run from the repository root with the actual title, branch, and file paths:

```text
gh pr create --base nightly --head <branch> --title "<title>" --body-file temp/ze-pr/body.md --attach temp/reports/android-before.png --attach temp/reports/android-after.png --attach temp/reports/android-tab-before.mp4 --attach temp/reports/android-tab-after.mp4
```

For an existing PR, use `gh pr edit <number> --body-file temp/ze-pr/body.md` with the same attachment flags. A partial attachment failure can exit nonzero after the PR has already been created or updated; inspect the reported URL and check for an existing PR by head branch before retrying, then repair missing media on the existing PR and verify rendered embeds.

If required media cannot be captured or attached (for example, no emulator, device, or preview runtime is available), finish the reviewable text and report the specific missing evidence before submission rather than publishing broken links or placeholders.

### Breaking Changes & Risks (conditional)

Omit this section when none apply; never write "None". Include concise bullets whenever the PR introduces:

- **Breaking changes** (paired with `!` in the title): what becomes incompatible and how users, agents, or older builds migrate or roll back.
- **Accepted risks**: any risk explicitly accepted by the developer per [AGENTS.md](../../../AGENTS.md), why it was accepted, and the follow-up Issue tracking remediation when applicable.
- **Notable tradeoffs or boundaries**: non-obvious architectural tradeoffs, platform limits, or intentionally deferred scope reviewers need to know up front.

### Testing

Keep this section concise, scannable, and strictly honest. State the test environment (OS, toolchain, or device) once at the top, then summarize passing checks in short bullets. When more than about five distinct commands were run, keep a crisp summary visible and place the detailed command list in a collapsible `<details>` block.

Distinguish passed, failed, and blocked or skipped checks. Never present a planned or unavailable check as passed. If no checks were run, say so and explain why. Keep results aligned with the final code and rerun affected checks after review changes when needed.

Record in `Not run` only relevant checks that PR CI does not cover or that were intentionally skipped locally (for example, physical Android hardware such as Galaxy A32, interactive Win32 GUI/DPI/UI Automation verification, or real LAN PC-access sessions). Do not add boilerplate stating that GitHub Actions CI checks are pending — GitHub displays live check status, and that text becomes stale once checks finish.

For `perf` PRs or environment measurements (`cargo xtask bench`, `cargo xtask bench-listing`, RAM, latency, or binary/APK size — separate from deterministic `PR Impact` YAML snapshots), report a compact `Before -> After` (or `First baseline`) table stating the hardware or emulator, build profile (`release`), dataset size, cold vs warm state, and sample count. Keep raw benchmark files under `temp/reports/`. Never infer device performance or UI parity from a core test.

Account for the [AGENTS.md](../../../AGENTS.md) completion checklist without filler:

- When the PR changes product behavior, concisely state how the applicable invariants were verified and call out remaining gaps: reversible states, equivalent human and AI-agent actions through shared commands, single source of truth (contracts, snapshots, zero source comments, Markdown policy), Windows and Android parity (never claim parity from a single-platform check), and temporary files confined to ignored `temp/`.
- When the PR does not change product behavior (CI, tooling, skills, docs, or behavior-preserving refactors), do not pad five boilerplate bullets (such as claiming reversibility via `git revert`). State in one short line that product behavior is unchanged and mention only the invariants that actually apply.

### Generation attribution

Finish the body with a horizontal rule (`---`) followed by one italicized sentence identifying the actual model, application, and harness that generated the PR. Use a consistent human-readable model name from the active runtime's identity rather than raw internal identifiers; do not copy the example as a fixed signature or guess missing details. Mark any unavailable detail as unavailable.

Example for the matching runtime only:

```markdown
---
_Generated by GPT-6 Astra in T3 Code using the Codex harness._
```

## Create or update the PR when requested

For a title or body draft/review request, return the requested text without changing remote state. When asked to create or open a PR, a request to create a PR authorizes the necessary push and PR submission without asking for the same permission again:

1. If commits are needed, read [the commit skill](../ze-commit/SKILL.md) and follow its workflow within the requested scope.
2. Fetch `origin` (`git fetch origin`) and bring the PR branch up to date with `origin/nightly` (or the designated base branch) so `git merge-base --is-ancestor origin/nightly HEAD` succeeds with zero conflicts. Preserve uncommitted work before integration and report any conflict that requires a developer decision.
3. Check for existing PRs for the head branch across all states (`gh pr list --head <branch> --state all`). Reuse an open PR for the same work instead of creating a duplicate; inspect closed or merged PRs before deciding whether remaining changes warrant a new PR. If no changes remain against the base branch, report that and finish.
4. Run the required checks after integration (including `cargo xtask impact` and `cargo xtask compare --markdown origin/nightly HEAD`), collect any required UI evidence, verify all `AGENTS.md` completion criteria (reversibility, human/agent parity, single source of truth, Windows/Android parity, and clean `temp/`), and write the exact Markdown body to an ignored path under `temp/` (for example, `temp/ze-pr/body.md`). Report any blocking failure before submission.
5. Push the branch and create or update the PR explicitly specifying `--base nightly` (or the designated base) and `--head <branch>` with `--body-file`. Recheck for an open PR immediately before creation.
6. When T3 Code PR linking tools are available, register every PR created or worked on with `link_pull_request` immediately after creation or taking over work, and verify with `list_thread_pull_requests` before finishing.
7. Read back the published PR and verify its URL, head, base, linked Issue(s), title, section order, rendered media and tables, testing claims, and final attribution. Report the URL, check results, and any material limitations.

## Scope boundaries

Creating or updating a PR does not authorize merging it, deleting branches, or force-pushing rewritten history. Preserve existing history unless the developer has authorized rewriting it. To withdraw a PR, close it on a separate request; reopen it if requested and supported by its state. Report authentication, permission, or tool failures with their concrete cause rather than retrying unchanged commands.
