# Seera design system

White, Seera green, Seera gold accents and near-black ink, in a light and a dark theme. Green leads; gold is
the accent (see Gold below). Warnings are orange (`--sr-warn`), never gold. Source of the look and motion: the
"aqrgo" redesign (`plans/2026-12-06-aqrgo-redesign.md`) plus the approved gold accents. Everything lives in `frontend/assets/stylesheets/application.tailwind.css`
(variables, tokens, components) and `app/views/shared/_site_scripts.html.erb` (behaviour, `window.Seera`).

Read this before building or restyling a screen. Reuse these variables and classes; do not add new colours,
hard-coded gold, `dark:` utilities or one-off motion.

## Theme

- `app/views/shared/_theme_boot.html.erb` is the first child of every `<head>` (the layout and every
  standalone page). It reads `localStorage["seera-theme"]` (`"light"`/`"dark"`), falls back to the OS
  preference, sets `html[data-theme]`, toggles `html.dark` and adds `html.sr-js`. No server values, so
  edge-cached pages are safe. No JS = light theme.
- Never hard-code `class="dark"` on `<html>`, force dark in a script or add a `theme-color` meta; the boot
  partial owns both theme-color metas.
- The header's sun/moon button (`[data-sr-theme-toggle]`) calls `Seera.setTheme(t)`, which saves the choice.
- `public/*.html` error pages cannot render partials, so each one inlines a copy of the boot script and a
  minimal palette (`test/lib/public_error_pages_test.rb`).

## Variables

Light on `:root`, dark on `:root[data-theme="dark"]`.

| Variable | Light | Dark | Use |
|---|---|---|---|
| `--sr-main` | `#0b7f48` | `#0b7f48` | brand green fills, focus ring |
| `--sr-main-2` | `#2fb374` | `#2fb374` | gradient end, strokes, accents |
| `--sr-main-text` | `#0b7f48` | `#4cc58a` | green text and icons |
| `--sr-tint` / `--sr-tint-2` | `#c6eed9` / `#ecf8f1` | `#c6eed9` / `#10241a` | soft green washes, glows |
| `--sr-gold` | `#d6b877` | `#d6b877` | Seera gold: spark, edge light, accent fills and rings |
| `--sr-gold-2` | `#f1dfae` | `#f1dfae` | light gold for glints |
| `--sr-gold-ink` | `#9a7a2e` | `#e3c98a` | gold text (eyebrows, step numbers) |
| `--sr-gold-deep` | `#b8923f` | `#b8923f` | dark end of the badge gradient |
| `--sr-bg` / `--sr-bg-2` / `--sr-surface` | `#fff` / `#f5faf7` / `#fff` | `#050a07` / `#09110c` / `#0c1511` | page, wells, cards |
| `--sr-ink-rgb` | `10 20 16` | `241 246 243` | `rgb(var(--sr-ink-rgb) / A)` for any alpha |
| `--sr-ink` / `--sr-ink-2` / `--sr-ink-3` | ink, .68, .48 | ink, .7, .5 | body, muted, subtle text |
| `--sr-fill-rgb` | `11 127 72` | `255 255 255` | low-alpha fills: `rgb(var(--sr-fill-rgb) / .05)` |
| `--sr-line` / `--sr-line-2` | ink .09 / .14 | white .08 / .14 | hairlines; stronger hairlines |
| `--sr-glass` | white .72 | `rgb(12 21 17 / .68)` | blurred bars and panels |
| `--sr-flow-op` / `--sr-shine` | .5 / white .75 | .28 / white .09 | `.sr-box` flow and sweep strength |
| `--sr-glow` / `--sr-glow-2` | green .28 / tint .9 | green .42 / main-2 .22 | ambient glows |
| `--sr-shadow` | soft ink shadow | deep black shadow | cards |
| `--sr-ok` `--sr-good` `--sr-warn` `--sr-err` | `#1f9d61` `#6fb67a` `#e0892b` `#d9604c` | `#2fa36b` `#7fbf86` `#f0a04b` `#e0715f` | status only; warn is orange |
| `--sr-ease` / `--sr-ease-out` / `--sr-r` | `cubic-bezier(.32,.72,0,1)` / `cubic-bezier(.22,1,.36,1)` / `24px` | same | motion, card radius |

## Tailwind tokens

Colour tokens are declared with `@theme inline`, so each utility reads the variable and flips with the theme
(and follows local overrides such as `.sr-cta`). Opacity modifiers work: `text-mist/80` compiles to
`color-mix(in oklab, var(--sr-ink) 80%, transparent)`.

- Ink: `text-mist`, `text-ink` (`--sr-ink`), `text-ink-muted` (`--sr-ink-2`), `text-ink-subtle` (`--sr-ink-3`).
- Surfaces: `bg-darkBase`/`bg-bg` (`--sr-bg`), `bg-darkCard`/`bg-surface` (`--sr-surface`),
  `bg-canvas`/`bg-surface-2`/`bg-darkCard-2`/`bg-bg-2` (`--sr-bg-2`).
- Green: `bg-primary` (`#0b7f48`), `bg-action` (`--sr-main`), `text-action-ink`/`text-primary-soft`
  (`--sr-main-text`), `main-2`, `tint`.
- Gold: `gold` (`--sr-gold`), `gold-2`, `gold-ink`, `gold-deep`, e.g. `text-gold-ink`, `bg-gold/15`.
- Lines and fills: `border-line`, `border-line-2`, `divide-line`, `bg-fill/N`.
- Status: `text-ok|good|warn|err`, `bg-ok/10` etc.
- `shadow-glass` (`--sr-shadow`), `shadow-glow` (green button glow).

## Gold

Gold sits next to the green as an accent, never as a fill for whole surfaces or as a warning colour. Where it
is used:

- Logo spark (`shared/_logo_mark`, `svg .spark`, and `#d6b877` inlined in `public/*.html`).
- The light circling the edge of `.sr-primary`, `.sr-dark` and `.sr-outline` (not ghost or danger), the faint
  gold outline on `.sr-primary` and the gold hairline ring on `.sr-dark`.
- `.sr-box` flowing gradient, the third `.sr-glow` orb, `.sr-brand-mark` inner ring, `::selection`.
- `.sr-badge > b` (gold gradient), `.sr-eyebrow` (gold-ink on a gold wash).
- `.sr-bar > i` gradient end, the active `.sr-tabs` count chip (`.sr-ct`), the dot under the current nav link.
- Landing: swash under the hero's green line, how-it-works numbers, pulse, active ring and dashed arc, the
  "new" mini lines.

Use `var(--sr-gold*)` or the gold utilities; for alpha use
`color-mix(in srgb, var(--sr-gold) 45%, transparent)`. The hex values appear only in the token definitions
and in `public/*.html`.

## Cascade

- Most component looks (fill, colour, border, button radius, motion) are **unlayered**, so they beat legacy
  utilities on the same element. Size and display defaults (`display`, `min-height`, `padding`, `gap`, card
  radius) live in `@layer components`, so `hidden lg:flex`, `min-h-[56px]`, `px-6`, `rounded-full` still win.
- Exception: `.glass` and `.glass-soft` are entirely in `@layer components`, so state utilities on the same
  element (`hover:border-line-2`, `has-[:checked]:bg-action/10`, `aria-selected:bg-*`) win. A quiet
  `a.glass-soft`/`button.glass-soft` gets the default green hover only when it has no `hover:` utilities.
- Inline `style` always wins; use it for status tints: `style="border-color: color-mix(in srgb, var(--sr-warn) 35%, transparent)"`.
- Text on a solid green fill (`.bg-action`, `.bg-primary`, `.sr-primary`) is always white.
- `.keep-light` keeps a white paper surface (CV previews) white in dark mode.

## Colour rules (R1-R12)

| # | Find | Use |
|---|---|---|
| R1 | `rgba(238,243,238,A)` | `rgb(var(--sr-ink-rgb) / A)` |
| R2 | `#eef3ee`, `text-[#eef3ee]` | `var(--sr-ink)`, `text-mist` |
| R3 | white background, alpha ≤ .3 | `rgb(var(--sr-fill-rgb) / A)` |
| R4 | white border/outline | `var(--sr-line)` (alpha ≤ .12) or `var(--sr-line-2)` |
| R5 | white text/icon on solid green or black, `inset 0 1px 0 rgba(255,255,255,…)` highlights | keep; no inline `box-shadow` on `.sr-primary` |
| R6 | hard-coded gold (`#d6b877 #f1dfae #9a7a2e #e3c98a #b8923f`, `rgba(214,184,119,…)`); retired golds (`#c9a65e #a8842f #6f5418 #c8a96a`, `rgba(200,169,106,…)`) | `var(--sr-gold)`, `--sr-gold-2`, `--sr-gold-ink`, `--sr-gold-deep` or the gold utilities, `color-mix(…)` for alpha; warning: `--sr-warn` |
| R7 | `#07120d`, `#0f2018`, `#163024` | `--sr-bg`, `--sr-surface`, `--sr-bg-2` |
| R8 | `bg-white/N` (N ≤ 20), `border-white/N`, `divide-white/N` | `bg-fill/N`, `border-line`/`border-line-2`, `divide-line` |
| R9 | `text-white` on anything that is not a solid green, black or photo fill | `text-mist` |
| R10 | `text-darkBase` on `bg-action`/`bg-primary` | `text-white` |
| R11 | `class="dark"` on `<html>`, force-dark scripts, theme-color metas | `<%= render "shared/theme_boot" %>` first in `<head>` |
| R12 | JSX `style={{…}}` and JS colour constants | same rules as strings, e.g. `'rgb(var(--sr-ink-rgb) / 0.6)'`; SVG: vars in `style={{ stroke: 'var(--sr-main)' }}`, never in presentation attributes |

Also: no new `dark:` utilities (use the variables); every new string in Arabic and English; animate only
numbers that already exist; at most ~6 `.sr-box` per viewport.
`test/lib/brand_colours_test.rb` fails on hard-coded gold outside the `--sr-gold*` tokens and `public/*.html`,
on any retired gold or old dark-only colour, and on a forced dark theme, outside emails and PDF/ATS templates.

## Components

| Class / hook | Markup | What it does |
|---|---|---|
| `.sr-btn` | any `a`/`button` | transitions and press shrink only; pick a variant. Keeps `.sr-ico`, `.sr-arrow` (RTL flip). |
| `.sr-primary` | `.sr-btn.sr-primary` (auto on `a/button.bg-primary`, `a/button.bg-action`, `input[type=submit].bg-primary`) | green capsule, circling gold edge light, faint gold outline, hover lift and glow. Text is `#fff !important`; never add `text-*`. |
| `.sr-outline` | `.sr-btn.sr-outline` | `--sr-line-2` border, circling gold edge light; green border, wash and text on hover |
| `.sr-dark` | `.sr-btn.sr-dark` | ink fill, white text, gold hairline and circling gold edge light, hover lift (use inside `.sr-cta` and for downloads) |
| `.sr-ghost`, `.sr-danger`, `.sr-sm` | modifiers | muted text button; red outline; 40px high. Variants default to `inline-flex`, 48px, `0 22px` padding. |
| `.glass` | cards (`section`, `article`, `aside`) | `--sr-surface`, `--sr-line` border, `--sr-shadow`, radius `--sr-r`. No blur. |
| `.glass-soft` | wells, secondary rows, quiet `a`/`button` | `--sr-bg-2` + `--sr-line`; quiet buttons get the outline hover |
| `.sr-box` (`.sr-plain`) | card, with or without `.glass` | flowing gradient and shine sweep, staggered timings; override with `style="--sr-dur:…; --sr-sdur:…"`. `.sr-plain` = no motion. |
| `.sr-rv` (`--sr-rd`) | any block | reveal on scroll (`.is-in`); hidden only under `html.sr-js`. `.sr-reveal`, `.sr-mask` still work. |
| `.sr-w` (`--i`) | one `<span>` per word | blur-in word, delay `--i * 110ms + 150ms` |
| `.sr-fade` (`--sr-fd`) | block | fade-up with blur |
| `.sr-glow` (`.is-fixed`) | `<div class="sr-glow" aria-hidden="true"><i class="sr-orb1"></i><i class="sr-orb2"></i><i class="sr-orb3"></i></div>` | drifting glows; parent isolated automatically |
| `.sr-frame` | `.sr-frame > .sr-frame-bar(> .sr-dots > i×3, .sr-url) + .sr-frame-body` | glass browser frame, hover lift |
| `[data-sr-follow="Label"]` | preview cards | a pill follows the mouse (fine pointers only) |
| `.sr-nav`, `.sr-nav-in`, `.sr-brand`, `.sr-brand-mark`, `.sr-nav-links`, `.sr-nav-act`, `.sr-icon-btn`, `.sr-lang`, `.sr-credit-chip`, `.sr-burger`, `.sr-menu`, `.sr-menu-i`, `.sr-menu-row`, `.sr-foot*` | header and footer partials only | floating pill nav (`.is-pill` after scrolling past `#sr-nav-sentinel`), phone menu (`body.menu-open`). Pages may reuse `.sr-icon-btn` and `.sr-brand-mark`; do not restyle the others in page CSS. |
| `.sr-sec-head`, `.sr-eyebrow`, `.sr-badge` | section headers | |
| `.sr-stat` | `.sr-stat > .sr-stat-k + .sr-stat-v[data-sr-count] + .sr-bar` | stat block, number in `--sr-main-text` mono |
| `[data-sr-count]` | element whose text is the real final number (`86`, `86%`, Arabic-Indic digits) | counts up when visible; the last frame restores the server text exactly |
| `.sr-bar` | `<div class="sr-bar"><i style="--v:72%"></i></div>` | fills to `--v` when visible; final width without JS |
| `.sr-meter` | `<div class="sr-meter"><svg viewBox="0 0 160 160"><circle class="sr-meter-trk" cx="80" cy="80" r="70"/><circle class="sr-meter-val" cx="80" cy="80" r="70" data-sr-ring="86"/></svg>…</div>` | score ring; give the wrapper a size |
| `.sr-tabs` | container of `a`/`button`/`[role=tab]`; active = `[aria-current]`, `[aria-selected=true]` or `.is-on`; counts in `.sr-ct` | sliding highlight; follows attribute changes, so React needs no calls |
| `.sr-side` / `.sr-scrim` | `<aside id="X" class="sr-side" role="dialog" aria-modal="true" aria-hidden="true" aria-labelledby="X-title">`; opener `[data-sr-panel="X"]`; closer `[data-sr-panel-close]` | side panel from inline-end, Esc/scrim close, focus in and back, `inert` when closed |
| `.sr-st.ok/.warn/.err/.neu`, `.sr-tag.ok/.miss` | status label, keyword chip | status dot and colour |
| `.sr-input` + global field rule | inputs, selects, textareas | 48px, radius 16px, green focus with tint ring |
| `.sr-faq` | `.sr-faq details > summary(h3 + .sr-pm) + .sr-faq-a` | smooth open/close, plus turns to minus |
| `.sr-strip` / `.sr-track` | items twice, second set `aria-hidden` + `tabindex=-1` | marquee, pauses on hover |
| `.sr-cta` | box | always light in both themes (overrides the variables locally); use a `.sr-dark` button inside |
| `.sr-app-page` | wrapper | fixed faint glow behind app screens |

Kept from the old look and restyled: `.sr-page a`, `.sr-mono`, `.sr-lift`, `.sr-orb1-3`, `.sr-spin`,
`.sr-float`, `.sr-dot`, `.sr-shim`, `.sr-up`, `.sr-grow`, `.sr-ring`, `.js-hover-active`, `.sr-hit`, `.sr-step`.
Page-only CSS goes in the page's `<style>` with its own prefix (the landing uses `lp-`).

## Behaviour (`window.Seera`)

`shared/_site_scripts` is rendered by the layout and every standalone page. It is idempotent and binds new
nodes through a debounced `MutationObserver`, so React screens get counters, bars, meters, tabs, panels and
FAQs without importing anything.

- `Seera.setTheme("light" | "dark")`, `Seera.scan(root)`, `Seera.count(el)`, `Seera.tabs(el)`,
  `Seera.openPanel(id)`, `Seera.closePanel()`, `Seera.faq(root)`.

## Reduced motion

`prefers-reduced-motion: reduce` shows every component in its final state: no word blur, reveal, drift, edge
light, flow, sweep, marquee (strip scrolls by hand), count-up or follow pill; bars and meters at their final
value; panels and the menu open without sliding.
