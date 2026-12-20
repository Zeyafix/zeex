---
name: ze-frontend-design
description: Guidance for distinctive, intentional UI and visual design in ZeEx across its Android app and PC file-access interface. Use when designing new screens, shaping the design system, or refining layouts, typography, motion, and interface copy.
---

# ZeEx UI & Frontend Design

Approach ZeEx UI with the craft of a small design studio building a signature tool that users rely on every day. Reject generic template defaults while keeping every screen immediately obvious to operate: make deliberate, opinionated choices about hierarchy, palette, typography, and layout that fit ZeEx, and spend visual boldness with discipline.

## Ground it in ZeEx

Anchor every design decision in ZeEx's real product scope from [AGENTS.md](../../../AGENTS.md):

- **Android app (primary surface)**: browsing folders and files, switching across multiple tabs (`tab` = a screen displaying folders and files), viewing and editing text files, and viewing and making basic edits to images.
- **Portable Windows client (companion surface)**: browsing and managing phone files from a PC.

Before designing a screen or component, state three things concretely: the target surface (Android or PC), the user's single primary job on this screen, and how it fits ZeEx's existing visual system and adjacent flows. Draw design cues from the subject's real materials — folders, nested paths, tabs, metadata, plain text, image canvases, selection states, and transfer progress. Build with realistic filenames, long paths, empty folders, and real failure states throughout rather than placeholder copy.

## Design principles

**Open with the working canvas, not a marketing hero.** Users open a file browser or editor to act on files immediately. Lead with the primary work surface (folder list, active tab, text document, or image canvas) and unambiguous spatial orientation (current path, active tab, selection state). Reserve expressive focal moments for genuine transitions, empty states, or PC-connection onboarding — never pad utility screens with decorative banners, stat widgets, or gradient fluff.

**One visual system as the single source of truth.** Do not invent a new palette or type stack on each screen. When ZeEx already defines theme tokens, color roles, typography scales, or reusable components, derive every decision from them. Establish a new token system only when introducing a brand-new surface or explicitly redesigning the visual language, and keep the Android and PC surfaces recognizably part of the same product while honoring each platform's ergonomics.

**Typography carries clarity and personality.** Choose deliberate typographic roles that serve file work: a characterful, highly legible UI family for navigation and controls, a crisp monospace role for text editing, file paths, sizes, and timestamps where tabular alignment matters, and restrained display emphasis only where hierarchy genuinely needs it. Treat type scale, weights, spacing, and long-filename truncation as core design decisions, not defaults.

**Structure is information.** Dividers, breadcrumbs, tab indicators, badges, icons, and numbering must encode real file-system or workflow state — never decorate. Question every card wrapper, border, or numbered marker: if removing chrome makes a file list or editor calmer and easier to scan, remove it.

**Design for reversibility and human/agent parity.** Every state-changing UI action (delete, move, rename, overwrite, close tab, crop/rotate image) must surface a clear undo, confirmation, or inverse path — never a one-way dead end. Keep controls explicit, semantically labeled, and wired to the same shared operations available to AI agents; avoid hidden gesture-only actions with no discoverable equivalent.

**Leverage motion deliberately.** Use motion to explain spatial relationships — switching tabs, moving up and down folder hierarchies, expanding an image preview, revealing contextual selection bars, or showing undo feedback. One coherent, purposeful motion language beats scattered micro-effects; respect reduced-motion settings and never slow down repetitive file actions with gratuitous animation.

**Match complexity to the surface.** File lists, tab bars, and text editors reward calm precision in spacing, alignment, and hit targets; image editing and file inspection demand restrained chrome that stays out of the user's content.

## Process: plan, critique, build, critique visually

For calibration: AI-generated UI right now clusters around four generic defaults: (1) a warm cream background (near `#F4F1EA`) with a high-contrast serif display and a terracotta accent; (2) a near-black background with a single bright acid-green or vermilion accent; (3) a broadsheet layout with hairline rules, zero border-radius, and dense newspaper-like columns; (4) generic boxed cards around every row with default purple gradients and oversized padding that wastes screen space on Android phones. Where the developer's brief or ZeEx's existing theme pins down a visual direction, follow it faithfully. Where an axis is genuinely open, choose intentionally for ZeEx instead of spending that freedom on one of these defaults.

Work in two passes. First, write a concise design plan based on the brief:

- **Tokens**: reference existing ZeEx theme tokens, or — only when establishing or redesigning a surface's visual system — specify 4–6 named color roles (covering light and dark themes), 2–3 typographic roles (UI, monospace/metadata, optional display), and spacing/radius rules.
- **Layout**: one-sentence layout concept plus compact ASCII wireframes covering key states (populated, empty, active selection or editing, and narrow mobile vs wide PC where applicable).
- **Signature**: the single functional, memorable detail that makes this ZeEx surface feel unmistakably crafted (for example, how tabs and path navigation interlock, how file metadata aligns, or how editor chrome frames text or images).

Then critique the plan before writing code: if any part reads like a generic template rather than a decision made for ZeEx — or conflicts with single-source-of-truth tokens, reversible interactions, or human/agent parity — revise that part and note what changed and why. Only after the plan holds up should you write the implementation, following the revised plan and deriving every color, type, and spacing choice from it.

Apply platform-appropriate implementation discipline:

- **Android UI**: consume shared theme tokens instead of hardcoded color or dimension literals; respect system insets and safe areas, thumb-reachable primary controls, comfortable touch targets (at least 48dp), portrait and landscape layouts, dynamic text scaling, and light/dark themes.
- **Windows** — Design for a portable Win32 application. Check DPI changes, keyboard navigation, focus, native text input, Explorer transfers and UI Automation. Share presentation and accessible actions with Android through ZeEx Rust code (#52).

Do the exploration and iteration in your thinking first, presenting ideas to the developer once they are coherent and well-justified.

## Restraint and self-critique

Spend boldness in one place. Let the signature detail carry the identity, keep everything around the user's files quiet and disciplined, and cut any decoration that does not serve the task. Build to a quality floor without announcing it: responsive across target screens, accessible semantics and visible keyboard focus, reduced motion respected, clear contrast in light and dark themes, and graceful handling of long filenames and deep paths.

Critique your own work visually as you build using screenshots from the Android emulator/device or native Windows client when available. Store any temporary screenshots, mockups, or design notes strictly inside the ignored `temp/` directory (for example, `temp/reports/ze-frontend-design/`) so they remain untracked and never enter commits. Capture comparable before, after and difference images for affected screens. Record viewport, theme, scale and font settings. Keep visual measurements separate from deterministic layout expectations. Before finishing, look over the screen and remove any visual element that does not earn its space.

## Writing in ZeEx interfaces

Words appear in ZeEx for one reason: to make files and actions easier to understand and safer to operate. Treat copy as design material, not decoration.

Write from the user's side of the screen using ZeEx's vocabulary (`folder`, `file`, `tab`, `PC access`), never internal implementation details. A user manages folders and tabs, not storage providers or sync payloads. Describe what a control does in plain terms rather than selling it; being specific beats being clever.

Use active voice by default and keep action names consistent across the entire flow. A control should say exactly what happens when used: `"Save file"`, not `"Submit"`; `"Rename folder"`, not `"OK"`. The button that says `"Rename"` produces feedback saying `"Folder renamed"`; `"Delete"` pairs with `"Undo"`.

Treat failure and emptiness as moments for direction, not mood. Explain what went wrong and how to fix it in the interface's voice without apologizing or being vague (for example, `"Cannot save — this folder is read-only. Save a copy to another folder."`). Treat an empty folder or tab as an invitation to act.

Keep the register plain and tuned: sentence case, concrete verbs, zero filler. Let each element do exactly one job: a label labels, helper text clarifies, an action acts.
