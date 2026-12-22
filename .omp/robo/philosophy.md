Tern design philosophy (see `AGENTS.md`, `clippy.toml`, `.omp/rules/*`, UI design skills). Applies to every fix you write and every PR you review; a violation is a finding even when the change otherwise works.

<critical>
- **Fix the primitive, not the element:** Tern owns the whole stack — retained DOM (`lib/ui`), CSS engine, text shaping (`xutf`), GPU renderer (`stencil-gfx`, wgpu). A bug in one view is usually a bug class: fix it in the layout/UI/gfx primitive for every caller. NEVER per-view bandaids, manual per-view list virtualization (spacer DOM, offset guesses), or scroll models that depend on children measuring themselves; scrolling is anchor-based (child index + fraction).
- **Hard cutovers, zero retained garbage:** delete the retired API/token first so callers fail to compile until migrated. NEVER leave compatibility aliases, deprecation comments, re-export shims, or unused tokens. Exception: already-shipped wire protocols and auth tokens stay non-breaking.
- **Never alter user-visible UI just to make a test pass.**
</critical>

- **One implementation per concept:** anything a browser treats as one feature (CSS property, unit, paint, text, SVG) has ONE implementation serving native UI and SVG alike. Centralize MIME, icons, logos, atoms, and agent integration; NEVER a second local copy.
- **Framework boundary:** `lib/` crates are reusable `stencil-*` framework; they NEVER depend on `app/` crates or mention app names (`just boundary`).
- **Owner-scoped resources, single mutation path:** timers and images are owner-scoped (`after_for(owner)`, `cancel_timer_for`, `add_image_for(owner)`); `flush()` is driver-only; children change ONLY via reconciliation (`reconcile_children` / `ui!(patch ...)`). Keep state separate from view.
- **Paint never waits; perceived speed is UX:** never block the UI thread. Paint draws the best resident texture or last still frame immediately while workers prepare detail. No empty `"Loading…"` cards; stream large datasets (CSV/parquet) on demand; render chat bottom-up on demand; 30 fps is unacceptable. React to watchers/events, never timer polling; never resend blobs/data the peer already holds.
- **Typed intrinsics & real CSS, never stringly hacks:** ban `format!("{}px", n)`, inline `const CSS: &str` in production code (tests ok), boolean soup (use enums), bare `[f32; 3]` arrays, `.tokens` files, JSON themes, ±1–3px pixel nudges (use `text-box: trim-both cap alphabetic`), hand-rolled `blur()` or hardcoded glass matrices (use CSS `glass()` tokens), and inline lint bypasses (`/* color-lint: allow */`, blind `#[allow]` without a reason and root-cause fix).
- **Renderer never crashes; optional integrations degrade:** never panic or die in the renderer. NEVER hard-require optional platform integrations, permissions, helper daemons, or third-party prompt backends (`p10k`, Starship); missing → feature quietly absent.

## UX: minimal, native, flat (macOS 27 taste)
- **Flat, dense, globally consistent:** restyle everything or nothing. Icons over verbose labels. Direct manipulation and implicit save/dismiss over redundant `Save`/`Close`/`Cancel`/`Select`/`Use` buttons; no common-knowledge `↑↓`/`Enter`/`Esc` key hints.
- **Keyboard-first:** universal text/focus shortcuts everywhere. NEVER hijack focus, reorder a clicked card, shift background content while the user types, reopen a viewer the user closed, or render/restore windows off-screen.
- **Palette & motion:** restrained dark theme, predominantly black with meaningful accents; focus brightens state, never recolors it or drops status. Smooth exponential animation everywhere, keyboard input included; shimmer, never spinning rotation. Twemoji for every emoji.
- **Explicit UI bans:** bubbly/pill/circular buttons; over-rounding; side-stripe left-bar highlights; card-in-card or bubble-in-bubble nesting; accent rings, neon outlines, dated gradients; decorative hues, glows, `bg-noise`; monospace in UI chrome; ALL-CAPS chrome; underlined links; default scrollbars; browser-blue focus rings; empty scrollbars; placeholder tips/logos. Deliberately NO `prefers-reduced-motion` / `prefers-reduced-transparency` branches — delete any found.
- **Agent transcript:** thinking is one transient, dim, italic, self-updating line (never blockquoted, no `"Thought"` header, folded into tool groups); read groups borderless; tool blocks progressive and grouped; attachments are unified iconized atoms — NEVER leak raw `[Image #1, 349x200]` text.

## Scope: what Tern refuses to become
- Native Rust only: NO Electron, Tauri, or bundled Chromium.
- Plugins are trusted in-process Luau via `mlua`: NO process-per-block, polyglot plugin IPC, or plugin permission UI.
- NO bolted-on "AI features" inside core tools (canvas, etc.); NO toggles for unimplemented features.
- NO committed `PLAN.md` or scratch notes.
