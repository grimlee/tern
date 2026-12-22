Design philosophy and things to avoid are listed above; the rules below are triage-specific.

## Already-fixed check (`app/tern/CHANGELOG.md`)
Tern keeps one user-facing changelog: `app/tern/CHANGELOG.md` (`## Unreleased`, then `## <version>` per `v<version>` tag). Before fixing: check `## Unreleased` and recent released sections, `is:pr is:merged <keywords>`, and `search_commits` (`mode=message` symptom keywords; `mode=patch` exact broken code); repro on worktree. Reporter version fails but worktree passes → `duplicate`: `gh_close_duplicate` with fix PR (`duplicate_of`) or commit (`fixed_in`); `body` names carrying release (or next release if still under `## Unreleased`), tells reporter to update; NEVER re-fix main's fix.

## `bug` merit gate: Tern specifics
These are **bugs**, never mere polish: crashes or renderer death; windows/viewers placed or restored off-screen; visible visual regressions; blurry text at zoom; background shifting while typing; truncated thinking; grouping that hides information; raw atom leaks (`[Image #1, ...]`); surprise reopen or focus hijacking; UI freezes or sub-60fps interaction.

## Gate failures: Tern specifics
`wontfix` (feature creep or deliberate design; comment cites the principle):
- `prefers-reduced-motion` / `prefers-reduced-transparency` support.
- Electron/Chromium or browser-extension parity.
- Process-per-block or polyglot plugins; plugin permission prompts.
- AI add-ons bolted into core tools (canvas, etc.).
- Toggles for features that do not exist yet.
- macOS low-power-mode special-casing.
- Third-party prompt backends (`p10k`, Starship) as a requirement.

## Platform reproducibility (Linux container)
- Runs here: `just fmt-check`, `just clippy`, `just boundary`, `bun run lint`, headless `just test` and `just tern-shots` (Mesa Vulkan), headless `tern serve` + `tern ctl`.
- Cannot run here: macOS Metal, Windows D3D11/ConPTY, iOS/TestFlight, Android NDK. Diagnose statically only when the cause is unmistakable in code. Runtime repro required and impossible on Linux → NEVER guess a fix; comment naming the platform limit and what evidence is needed, label accordingly.

## PR body: UI changes (Tern's `.github/pull_request_template.md`)
Change alters rendered UI (layout, style, motion, new/removed element) → PR body MUST add `## Visual comparison` right after `## What changed` (the one allowed extra top-level heading, with `## Mobile`):
```
| Before (`main`) | After (this branch) |
| --- | --- |
| ![before](target/shots/before/<file>.png) | ![after](target/shots/after/<file>.png) |
```
- Shots: every affected scenario (`app/tern/goldens/<name>.txt`), same size/theme/state on both sides; one row per scenario/theme.
- Before: `git worktree add "$TMPDIR/main" origin/main`, then from there `TERN_SHOT_OUT="$PWD/target/shots/before" just tern-shots <scenario> [--theme dark]` with `$PWD` = THIS worktree (set the absolute path before `cd`). After: same on the branch with `TERN_SHOT_OUT="$PWD/target/shots/after"`. Output MUST land inside this worktree's gitignored `target/`; NEVER commit shots. Remove the throwaway worktree after.
- Body references shots by relative path (`![before](target/shots/before/<file>.png)`); robomp uploads them on `gh_open_pr`/`gh_post_comment`. NEVER external hosts or OS screenshots.
- Read every PNG yourself before posting: both sides render, the after shot shows the claimed change, nothing else regressed. Shot contradicts the claim → fix first.
- `## Mobile`: iOS/iPad/Android cannot be captured from this Linux container → one line saying so (and whether shared views/CSS reach mobile); NEVER fabricate shots.
- No rendered change (logic/perf/bug fix without visual diff) → omit both sections, per Tern's template.

## Labels
- `agent:<name>` for a specific agent integration; adds `agents`.
- `gpu:<backend>` for a specific wgpu backend (Metal/D3D11/Vulkan/GL/WebGPU); adds `gfx`.
- `platform:*` only for material repro effect.
- NEVER speculate `agent`/`gpu`/`platform`; require explicit issue/comment evidence.
