---
name: ze-issue
description: Draft, review, create, and update GitHub Issues in the ZeEx repository with clear problem or goal framing, checkbox-free verifiable acceptance criteria, explicit boundaries, and native GitHub Sub-issues. Use when filing a bug, feature, performance investigation, or epic, or when refining existing Issues.
---

# GitHub Issues

Write every ZeEx GitHub Issue in English using ZeEx terminology (`developer`, `user`, `tab`, `session`, `PC access`) from [AGENTS.md](../../../AGENTS.md). Favor clarity, verifiable outcomes, and a single source of truth over exhaustive task prose.

## Core rules

- **No Markdown task-list checkboxes (`- [ ]` / `- [x]`).** Write acceptance criteria and scoped lists as plain Markdown bullets (`- ...`). Acceptance criteria are the contract for what "done" means, not a mutable progress tracker. Progress and completion live in authoritative GitHub state: Issue state (`OPEN` / `CLOSED`), native **GitHub Sub-issues**, linked pull requests (`Closes #N` / `Refs #N`), CI, and tests.
  - The only permitted exception is a one-off manual human release checklist executed step by step during a release.
- **No duplicate `## Tasks` section.** State every required capability, constraint, and verification expectation once under `## Acceptance criteria` as verifiable outcomes. If an Issue needs independent progress tracking across multiple deliverables, split it into native GitHub Sub-issues instead of adding inline checklists.
- **Use native GitHub Sub-issues for epics.** Do not maintain a duplicated child-task checklist in an epic's Markdown body. Mention child Issue numbers (`#N`) in prose only when explaining ordering, boundaries, or cross-issue dependencies.
- **Keep Issue specs separate from PR execution reports.** Do not edit an Issue body during implementation merely to log progress or mark completed items; record verification results, measurements, and remaining gaps in the PR (`## Testing` and `## Breaking Changes & Risks`, see [the PR skill](../ze-pr/SKILL.md)). Edit an Issue body only when requirements, scope, or architectural decisions intentionally change, and preserve all still-valid constraints when updating it.
- **Keep one cohesive problem per Issue.** Avoid bundling unrelated defects or features into a single Issue.

## Before creating or editing an Issue

1. Check existing Issues across open and recently closed work (`gh issue list --state all --limit 50` and `gh issue view <number>`) to avoid duplicates and identify the parent epic, related Issues, and prior decisions.
2. Check available repository labels (`gh label list`) and pick accurate labels:
   - Role/type: `bug`, `enhancement`, `epic`, `documentation`, `ci`, `accessibility`, `security`
   - Area: `core`, `android`, `windows`, `server`, `cli` (do not apply the retired `web` label to new native work)
3. Ground bugs and performance Issues in reproducible facts: exact revision, platform/device, dataset, observed error or numbers, and reproduction steps.

## Title

Write a short, concrete, plain-English title (aim for ~72 characters or fewer, without a trailing period):

- **Tasks / features / refactors:** state the concrete outcome or capability (for example, `Bound directory listing memory and support incremental updates for native clients`).
- **Bugs / performance:** state the concrete failure or bottleneck and affected surface (for example, `Android shared storage returns ENOSYS on locks for uploads, text saves, Trash and local CLI sessions`).
- **Epics:** prefix with `[Epic] ` (for example, `[Epic] Shared native presentation in zeex-ui`).

## Structure by Issue kind

Match the repository's YAML Issue Forms under `.github/ISSUE_TEMPLATE/` so Issues created through GitHub's web UI and through `gh` share one structure. Omit optional sections when they add no value rather than writing "None".

### Task, feature, or refactor

Optional reference lines above the first heading when useful (for example, `Parent epic: #51` or `Related: #22, #52`).

- `## Goal` — what needs to change and why, from the user's, developer's, or AI agent's perspective.
- `## Context` (optional) — architectural rationale, design rules, or platform constraints that cannot be inferred from the code alone.
- `## Acceptance criteria` — plain bullet list (`- ...`) of concrete, verifiable outcomes and invariants (such as reversible states, human/agent parity over shared commands, Windows/Android parity, `impact/` or fixture expectations, and required evidence).
- `## Boundary` (optional) — explicit non-goals, crate/layer ownership limits, or intentionally deferred follow-ups.

### Bug or performance investigation

Optional reference lines above the first heading (for example, `Follow-up to #56. Related to #52.`).

- `## Problem` — concrete observed defect or measured bottleneck, including error codes, numbers, platform/device, and commit revision when known.
- `## Reproduction` — minimal, repeatable steps, commands, dataset, and environment to reproduce the issue.
- `## Acceptance criteria` — plain bullet list (`- ...`) of verifiable fix or optimization requirements, regression tests, and evidence expectations (for performance work: comparable `Before -> After` release measurements kept under `temp/reports/`, adopting changes only when measured gains justify maintenance cost).
- `## Boundary` (optional) — scope limits or constraints the fix must not violate.

### Epic

Optional reference lines above the first heading (`Parent epic: #N`, consumer epics, or baseline references).

- `## Goal` (or `## Decision` when recording a major architectural shift) — why the epic exists and what end state it achieves.
- `## Context` or `## Boundaries` (optional) — shared invariants, cross-platform ownership, and sequencing notes across child tasks.
- `## Acceptance criteria` — plain bullet list (`- ...`) of end-to-end epic completion criteria verified across child deliverables before closing the epic.

Link child tasks to the epic using native GitHub Sub-issues rather than listing them with checkboxes in the body.

## Creating and updating Issues with GitHub CLI

Store temporary Issue bodies strictly inside the repository's ignored `temp/` directory (for example, `temp/ze-issue/body.md`) and confirm `temp/` stays untracked and ignored. Pass `--body-file` instead of inline multi-line shell strings so newlines and Markdown quoting stay intact.

Create an Issue:

```text
gh issue create --title "<title>" --label "<label1>" --label "<label2>" --body-file temp/ze-issue/body.md
```

Update an existing Issue:

```text
gh issue edit <number> --body-file temp/ze-issue/body.md
```

Attach a child Issue to a parent epic as a native GitHub Sub-issue (using the child Issue's numeric database `id`, not its issue number):

```text
gh api repos/Zeyafix/zeex/issues/<child_number> --jq '.id'
gh api repos/Zeyafix/zeex/issues/<parent_number>/sub_issues -X POST -F sub_issue_id=<child_database_id>
```

Remove a mistaken Sub-issue link if needed:

```text
gh api repos/Zeyafix/zeex/issues/<parent_number>/sub_issue -X DELETE -F sub_issue_id=<child_database_id>
```

After creating or taking over an Issue:

1. When T3 Code issue-linking tools are available, call `link_issue` with the Issue URL and `#<number>`.
2. Read the Issue back (`gh issue view <number>`) to verify the title, labels, parent/sub-issue links, headings, and zero `- [ ]` / `- [x]` checkboxes.

## Linking Issues to PRs

Follow [the PR skill](../ze-pr/SKILL.md):

- Use `Closes #N` or `Fixes #N` only when the PR targets `nightly` and satisfies every bullet in `## Acceptance criteria`.
- Use `Refs #N` (or `Part of #N`) for partial progress, stacked PRs, or umbrella epics.
- Never silently drop an acceptance criterion; if scope narrows or a risk is explicitly accepted by the developer per [AGENTS.md](../../../AGENTS.md), document it in the PR and update or file a follow-up Issue.

## Scope boundaries

For a draft or review request, return the proposed Issue text without mutating remote GitHub state. Do not close, reopen, or rewrite closed historical Issues unless the developer explicitly asks. Report authentication, permission, or API errors with their exact cause instead of retrying unchanged commands.
