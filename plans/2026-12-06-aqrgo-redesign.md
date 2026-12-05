# Seera redesign "aqrgo": light + dark, green only, new motion

Approved by Nasser on 2026-12-05. Replaces the dark-only "Seera glass" look.
Source of truth for look and motion: `tmp/redesign-aqrgo/{index.html,styles.css,app.js,i18n.js}`.
Impact map: `tmp/redesign-aqrgo/impact-map.md` (sections cited as IM§n).

## 1. Goal

A visitor sees the same Seera (same pages, features, text, Arabic RTL by default, `?locale=en` English)
in a white, green and near-black look, light or dark:

- Light by default when the OS is light, dark when the OS is dark. A sun/moon button in the header switches
  and the choice persists (`localStorage["seera-theme"]`). No flash of the wrong theme, including on the
  edge-cached home page.
- Palette only: main `#0b7f48`, light end `#2fb374`, tint `#c6eed9`, white, ink `#0a1410`. No gold anywhere
  except the amber `warn` status colour.
- Motion from the preview: floating glass pill nav on scroll; hero glow drift, word blur-in, self-typing job
  title in a pill input; capsule primary buttons with the circling edge light; flowing-gradient boxes with
  shine sweeps on staggered timings; pinned "how it works" wheel; glass browser frame; templates strip with a
  pill that follows the mouse; smooth FAQ; light final CTA box with a black button; count-up numbers with
  filling bars, sliding tab highlight and slide-in side panels in the app.
- `prefers-reduced-motion: reduce` turns all of that into static, final states. Desktop and phone both.

## 2. Approach

**Theme flip through CSS variables, not markup rewrites.** The app has ~1,900 token utilities, 485 `dark:`
utilities and ~400 inline colours. We define a small set of runtime variables (`--sr-*`) on `:root` and
`:root[data-theme="dark"]`, then point the existing Tailwind tokens at them with `@theme inline`. So
`text-mist`, `bg-darkBase`, `bg-action`, `border-borderDark` etc. flip with the theme and turn green without
editing 200+ views. `@theme inline` (not plain `@theme`) is required: utilities then reference `var(--sr-…)`
directly, so a scoped override (the always-light CTA box) works inside a subtree.

**A tiny boot script keeps `.dark` in sync** with `data-theme`, so all `dark:` utilities and §10 remaps keep
working in dark, and light mode falls back to the light utilities that already exist. The boot runs inline in
`<head>` before the stylesheet; it never needs the server, so edge caching is safe. No JS = light theme.

**Restyle, don't rename.** Classes/ids/testids that tests assert on (IM§5) keep their names; `.glass`,
`.glass-soft`, `.sr-primary`, `.sr-btn`, `.sr-reveal`, `.sr-orb1`, `.sr-spin`, `.lp-*` get the new look.
New components are `sr-`-prefixed (no clash with Tailwind's `ring`, `wrap-*`, etc.) and listed in one class
contract (section 3.U1) so five engineers apply them identically.

**Why not the obvious alternative** (port the preview's plain CSS and rewrite every view against it): it means
touching every line of ~60 views and 15 React files at once, re-breaking IM§5 tests, and losing `dark:` work.
The variable flip gets 80% of the screens right from Unit 1 alone; the per-pack units then do the motion and
the mechanical inline-colour replacements under fixed rules.

**Shared behaviour in one plain script** (`shared/_site_scripts`, already rendered by the layout and all 10
standalone pages), exposing `window.Seera`. A debounced `MutationObserver` scans added nodes for `data-sr-*`
hooks, so React screens get counters, tabs and panels without importing anything.

## 3. Work units

Dependency: **U1 first** (merge or at least land on the branch), then **U2–U6 in parallel**, then **U7**.
U2–U6 may start reading and planning while U1 runs, but must not edit until U1's stylesheet and
`_site_scripts` are in place. Nobody edits a file owned by another unit. If a unit needs a change in a U1 file
(new utility, helper bug), it reports it in its handback; U7 or a U1 follow-up applies it.

### Shared rules for every unit (R1–R12)

Apply these mechanically in every file a unit owns. Grep after each file.

| # | Find | Replace with |
|---|---|---|
| R1 | `rgba(238,243,238,A)` / `rgb(238 243 238 / A)` (any spacing) | `rgb(var(--sr-ink-rgb) / A)` |
| R2 | `#eef3ee` (style), `text-[#eef3ee]` (class) | `var(--sr-ink)` / `text-mist` |
| R3 | `rgba(255,255,255,A)` as **background** with A ≤ 0.3 | `rgb(var(--sr-fill-rgb) / A)` |
| R4 | `rgba(255,255,255,A)` as **border/outline** | `var(--sr-line)` if A ≤ 0.12, else `var(--sr-line-2)` |
| R5 | `rgba(255,255,255,A)` text/icon colour on a solid green or black fill, or `inset 0 1px 0 rgba(255,255,255,…)` highlight | leave as is; delete inline `box-shadow` on `.sr-primary` (the class owns it) |
| R6 | Gold: `#d6b877 #c9a65e #a8842f #6f5418 #c8a96a`, `rgba(214,184,119,…)`, `rgba(200,169,106,…)` | glow/gradient/orb → `var(--sr-tint)` or `var(--sr-glow-2)`; stroke/accent/gradient end → `var(--sr-main-2)`; accent text → `var(--sr-main-text)`; a real warning → `var(--sr-warn)` |
| R7 | `#07120d`, `#0f2018`, `#163024` inline | `var(--sr-bg)`, `var(--sr-surface)`, `var(--sr-bg-2)` |
| R8 | Utilities `bg-white/N` with N ≤ 20, `border-white/N`, `divide-white/N` | `bg-fill/N`, `border-line` (N ≤ 12) or `border-line-2`, `divide-line` |
| R9 | `text-white` / `text-mist` on anything that is **not** a solid green, black or photo fill | `text-mist` (flips). On solid green fills always `text-white`. |
| R10 | `text-darkBase` on `bg-action`/`bg-primary` | `text-white` |
| R11 | Hard-coded `class="dark"` on `<html>`, force-dark scripts, `<meta name="theme-color" …>` | remove; `<%= render "shared/theme_boot" %>` as the first child of `<head>` |
| R12 | JSX: same rules inside `style={{…}}` and JS colour constants, as strings: `'rgb(var(--sr-ink-rgb) / 0.6)'`. SVG: put vars in `style={{ stroke: 'var(--sr-main)' }}`, never in presentation attributes (`stroke="var(…)"` is invalid). |

Also: no new `dark:` utilities in new code (use vars); no new taglines or helper text (AGENTS.md); every new
user-facing string in ar + en; animate only numbers that already exist (no new stat blocks); `sr-box` on at most
~6 elements per viewport (each runs a blurred rotating layer).

---

### U1 Foundation (no dependencies)

**Owns:** `app/assets/stylesheets/application.tailwind.css`; `app/views/shared/_theme_boot.html.erb` (new);
`app/views/layouts/application.html.erb`, `_header.html.erb`, `_footer.html.erb`; `app/views/shared/`
`_site_header`, `_site_footer`, `_ambient`, `_logo_mark`, `_flash_alert`, `_confirm_dialog`, `_consent_banner`,
`_cookie_settings`, `_sadu_band`, `_site_scripts`, `_ai_progress`; `app/views/pwa/manifest.json.erb`;
`config/locales/en.yml`, `config/locales/ar.yml`; new tests listed in section 5.

**1a. Runtime variables** (top of the stylesheet, after `@import`). Light on `:root`, dark on
`:root[data-theme="dark"]`. Values are the preview's (`styles.css` L10-64) with an `sr-` prefix:

| Variable | Light | Dark |
|---|---|---|
| `--sr-main` | `#0b7f48` | `#0b7f48` |
| `--sr-main-2` | `#2fb374` | `#2fb374` |
| `--sr-main-text` (green text) | `#0b7f48` | `#4cc58a` |
| `--sr-tint` / `--sr-tint-2` | `#c6eed9` / `#ecf8f1` | `#c6eed9` / `#10241a` |
| `--sr-bg` / `--sr-bg-2` / `--sr-surface` | `#ffffff` / `#f5faf7` / `#ffffff` | `#050a07` / `#09110c` / `#0c1511` |
| `--sr-ink-rgb` | `10 20 16` | `241 246 243` |
| `--sr-ink` / `--sr-ink-2` / `--sr-ink-3` | `rgb(var(--sr-ink-rgb))` / `/ .68` / `/ .48` | same / `/ .7` / `/ .5` |
| `--sr-fill-rgb` (low-alpha fills) | `11 127 72` | `255 255 255` |
| `--sr-line` / `--sr-line-2` | `rgb(10 20 16 / .09)` / `/ .14` | `rgb(255 255 255 / .08)` / `/ .14` |
| `--sr-glass` | `rgb(255 255 255 / .72)` | `rgb(12 21 17 / .68)` |
| `--sr-flow-op` / `--sr-shine` | `.5` / `rgb(255 255 255 / .75)` | `.28` / `rgb(255 255 255 / .09)` |
| `--sr-glow` / `--sr-glow-2` | `rgb(11 127 72 / .28)` / `rgb(198 238 217 / .9)` | `rgb(11 127 72 / .42)` / `rgb(47 179 116 / .22)` |
| `--sr-shadow` | preview L33 | preview L56 |
| `--sr-ok` / `--sr-good` / `--sr-warn` / `--sr-err` | `#1f9d61` / `#6fb67a` / `#c99a3a` / `#d9604c` | `#2fa36b` / `#7fbf86` / `#d6b877` / `#e0715f` |
| `--sr-ease` / `--sr-ease-out` / `--sr-r` | `cubic-bezier(.32,.72,0,1)` / `cubic-bezier(.22,1,.36,1)` / `24px` | same |

Plus `color-scheme: light` / `dark`, and `@property --sr-a { syntax:'<angle>'; inherits:false; initial-value:0deg }`
for the edge light.

**1b. Token remap.** Keep `@theme` for fonts, radius, `--text-xxs`. Move every colour/shadow token into
`@theme inline` pointing at the variables. Token names do not change:

- `primary #0b7f48`, `primaryHover #006c35` (unchanged); `primary-soft`, `primaryAccent` → `var(--sr-main-text)`
- `action` → `var(--sr-main)`; `actionHover` → `#006c35`; `action-ink` → `var(--sr-main-text)`;
  `gold` → `var(--sr-main-text)`; `gold-deep` → `var(--sr-main)`
- `canvas` → `var(--sr-bg-2)`; `surface` → `var(--sr-surface)`; `surface-2` → `var(--sr-bg-2)`
- `darkBase` → `var(--sr-bg)`; `darkCard` → `var(--sr-surface)`; `darkCard-2` → `var(--sr-bg-2)`
- `ink`, `mist` → `var(--sr-ink)`; `ink-muted` → `var(--sr-ink-2)`; `ink-subtle` → `var(--sr-ink-3)`
- `borderLight`, `borderDark` → `var(--sr-line)`
- new: `main-2`, `tint`, `bg`, `bg-2`, `fill` (`rgb(var(--sr-fill-rgb))`), `line`, `line-2`, `ok`, `good`,
  `warn`, `err`
- `--shadow-glass` → `var(--sr-shadow)`; `--shadow-glow`, `--shadow-glow-mint`, `--shadow-glow-gold` → all
  `0 8px 22px -10px rgb(11 127 72 / .7), inset 0 1px 0 rgb(255 255 255 / .28)`; `--radius-card: 24px`.

Check after building: `text-mist/80` compiles to `color-mix(… var(--sr-ink) 80% …)` and flips.

**1c. Rewrite the override sections** (current numbering):
- §1 body ambient: drop the gold gradient; one `--sr-glow` radial top-end, one `--sr-glow-2` bottom-start, both themes.
- §2 `[class*="backdrop-blur"]`: background `var(--sr-glass)`, border `var(--sr-line)`, both themes.
- §5: replace "gold fills never carry white text" with `.bg-action, .bg-primary { color: #fff }`;
  focus ring (L212-219) → `outline: 2px solid var(--sr-main); outline-offset: 3px` both themes.
- §7: delete `html:not(.dark) .text-action/.text-gold` swap; `.dark .text-primary` → `var(--sr-main-text)`;
  `.gradient-text` and `.bg-clip-text.text-transparent` → solid `var(--sr-main-text)`.
- §8 `.seera-mark .spark` → `fill: var(--sr-tint)`.
- §9/§10: every **layout or motion** rule scoped to `.dark` is unscoped (e.g. `main.sr-app { padding-top }`,
  `.sr-app > *` rise, `min-h-dvh` transparency, card-link lift) so light mode gets it. Colour remaps stay
  `.dark`-only but use variables: `bg-white`/`bg-gray-50…`/`bg-canvas` → `var(--sr-surface)`; text grays →
  `var(--sr-ink)`/`--sr-ink-2`/`--sr-ink-3`; fields → `.sr-input` look. Delete the bg-primary shine sweep (the
  edge light replaces it).
- **Light safety net** (new, `html:not(.dark)`): `[class*="border-white/"]` → `var(--sr-line)`;
  `[class~="bg-white/5"], [class~="bg-white/10"], [class~="bg-white/[0.03]"], [class~="bg-white/[0.06]"]` →
  `rgb(var(--sr-fill-rgb) / .05)`. Units still apply R8; this only catches leftovers.
- §11 `.sr-step` dot colours → vars. §12 phones: unchanged.
- New §13 = the class contract below, then one `@media (prefers-reduced-motion: reduce)` block for all of it.

**1d. CLASS CONTRACT** (all in §13; preview source lines in brackets)

| Class / hook | Markup it expects | What it does |
|---|---|---|
| `.sr-btn` | any `a`/`button` | base: transitions .5s `--sr-ease-out`, `:active { scale(.96) }` .15s. Keeps `.sr-ico`, `.sr-arrow` (RTL flip). Its old `::before` shine is removed. |
| `.sr-primary` | `.sr-btn.sr-primary` (also auto-applied to `a.bg-primary, button.bg-primary, a.bg-action, button.bg-action, input[type=submit].bg-primary`) | capsule (`border-radius: 999px`, beats `rounded-*`), gradient main→main-2, `::before` edge light (`conic-gradient(from var(--sr-a)…)`, 3.2s), hover: `translateY(-1px)`, `background-position:100%`, `brightness(1.08)`, bigger glow [L86-102, L111-114] |
| `.sr-outline` | `.sr-btn.sr-outline` | `var(--sr-line-2)` border; hover border `var(--sr-main)`, bg `rgb(11 127 72 / .07)`, text `--sr-main-text` [L104, L115-116] |
| `.sr-dark` | `.sr-btn.sr-dark` | `#0a1410` fill (dark: `#000` + line border), white text, hover `translateY(-2px)` + shadow [L105-107, L117] |
| `.sr-ghost`, `.sr-danger`, `.sr-sm` | modifiers | muted text button; red outline (`--sr-err`); `min-height:40px` |
| `.glass` | card element (tests: `section.glass`, `article.glass`, `aside.glass`) | static surface: `var(--sr-surface)`, `1px var(--sr-line)`, `var(--sr-shadow)`, radius `--sr-r`. No blur on cards (cheaper, matches preview). |
| `.glass-soft` | wells, secondary rows, `a.glass-soft` CTAs | `var(--sr-bg-2)` + `var(--sr-line)`; on `a`/`button` acts like `.sr-outline` hover |
| `.sr-box` | any card; add with `.glass` or alone | flowing conic gradient `::before` at `calc(var(--sr-flow-op) * .26)` (replaces the preview's `.veil` child, same result) rotating `var(--sr-dur,16s)`; `::after` white shine sweep `var(--sr-sdur,8s)`; RTL sweep reversed. Timing staggered by `:nth-child(4n+1…4)` defaults (16/19/22/25s, delays −3/−9/−14/−6s, sweeps 8/9.5/11/7s); per-element override via `style="--sr-dur:…"` [L120-142] |
| `.sr-box.sr-plain` | | no flow, no sweep |
| `.sr-rv` (+ `style="--sr-rd:.08s"`) | any block | reveal: from `opacity 0, translateY(40px), blur(10px)` to none when `.is-in` [L190-191]. Existing `.sr-reveal`/`.sr-mask` keep working. |
| `.sr-w` (+ `style="--i:N"`) | `<span class="sr-w">word </span>` per word | blur-in word, delay `N*110ms+150ms` [L211-212] |
| `.sr-fade` (+ `--sr-fd`) | block | fade-up with blur, default .8s delay [L214-215] |
| `.sr-glow` | `<div class="sr-glow" aria-hidden="true"><i class="sr-orb1"></i><i class="sr-orb2"></i><i class="sr-orb3"></i></div>` | three drifting radial glows (`--sr-glow`, `--sr-glow-2`), 22/26/30s [L194-202]; `.sr-glow.is-fixed` for app pages |
| `.sr-frame` | `.sr-frame > .sr-frame-bar(> .sr-dots>i×3, .sr-url) + .sr-frame-body` | glass browser frame, hover lift `-6px` [L236-246] |
| `[data-sr-follow="Label"]` | on preview cards | JS pill `.sr-follow` follows the mouse (fine pointers only), scale on enter [L417-423 + app.js 509-520] |
| `.sr-nav` / `.sr-nav-in` / `.is-pill` | see 1e | full-width bar at top, floating glass pill after 24px scroll [L144-158] |
| `.sr-icon-btn`, `.sr-credit-chip` | 44px round buttons, chip | [L166-171] |
| `[data-sr-theme-toggle]` | `button.sr-icon-btn` with `svg.sr-i-sun` and `svg.sr-i-moon` inside | CSS shows the moon in light, the sun in dark; JS toggles |
| `.sr-menu` | `#mobile-menu.sr-menu` | full-screen blurred menu, items rise in with `--i` stagger [L178-186]; open state `body.menu-open` |
| `.sr-sec-head`, `.sr-eyebrow`, `.sr-badge` | section header blocks | [L282-292, L203-207] |
| `.sr-stat` | `.sr-stat > .sr-stat-k + .sr-stat-v[data-sr-count] + .sr-bar` | number in `--sr-main-text`, JetBrains Mono, one colour [L512-519] |
| `[data-sr-count="86"]` | element whose text is the final number (server renders the real value, so no-JS/tests see it) | counts 0→value over 1.5s ease-out-cubic when visible; keeps `toLocaleString` for the current locale; skipped under reduced motion |
| `.sr-bar` | `<div class="sr-bar"><i style="--v:72%"></i></div>` | fills to `--v` when `.is-in`; RTL gradient flipped [L274-279] |
| `.sr-meter` | `svg circle.sr-meter-val[data-sr-ring="86"]` | ring score fill (name avoids Tailwind `ring`) [L265-270] |
| `.sr-tabs` | container (`nav` or `role=tablist`) of `a`/`button`; active = `[aria-current="page"]`, `[aria-selected="true"]` or `.is-on`; counts in `.sr-ct` | JS injects `<span class="sr-tabs-hl" aria-hidden="true">` and slides it (.6s) to the active item; works for server links (jobs tracker) and client tabs; watches attribute changes so React needs no calls [L521-530] |
| `.sr-side` / `.sr-scrim` | `<aside id="X" class="sr-side" role="dialog" aria-modal="true" aria-hidden="true" aria-labelledby="X-title">`; opener `[data-sr-panel="X"]`; closer `[data-sr-panel-close]` | slides in from inline-end (RTL aware), children stagger in, Esc/scrim close, focus moves in and returns. One scrim injected by JS. Existing native `<dialog>` keeps working; restyle it with `.sr-side` when it is a side panel. [L493-504] |
| `.sr-st` `.ok/.warn/.err/.neu`, `.sr-tag` `.ok/.miss` | status dot label, keyword chip | status colours keep meaning [L557-559, L282-284] |
| `.sr-input` + global field rule | inputs/select/textarea | 48px, radius 16px, `--sr-line-2` border, focus `--sr-main` + 4px tint ring; applied to all text-like fields in both themes (replaces §10 dark-only wells) |
| `.sr-faq` | `.sr-faq details > summary(h3 + .sr-pm) + .sr-faq-a` | smooth open: `::details-content` + `interpolate-size: allow-keywords` where supported, JS height animation fallback in `Seera.faq()`; `.sr-pm` plus→minus rotate [L432-444] |
| `.sr-strip` / `.sr-track` | `.sr-strip > .sr-track > (items ×2, second set `aria-hidden` + `tabindex=-1`)` | 60s marquee, pauses on hover; reduced motion = horizontal scroll, no animation [L403-408] |
| `.sr-cta` | box | always-light box in both themes by overriding `--sr-surface:#f3fbf7`, `--sr-ink-rgb:10 20 16`, `--sr-line`, `--sr-flow-op:.55` locally; button inside is `.sr-dark` [L446-453] |
| `.sr-app-page` | optional wrapper | `.sr-glow.is-fixed` at .55 opacity behind app screens [L506-511] |

Kept and restyled: `.sr-page a` (→ `color: inherit`), `.sr-mono`, `.sr-lift`, `.sr-orb1-3`, `.sr-spin`,
`.sr-float`, `.sr-dot`, `.sr-shim`, `.sr-up`, `.sr-grow`, `.sr-ring`, `.js-hover-active`, `.sr-hit`, `.sr-step`.

**As built by U1 (read before using the contract; these extend or pin down the table above):**
- Cascade: each component's look (fill, colour, border, radius of buttons, motion) is unlayered, so it beats
  legacy utilities on the same element. Size/display defaults (`display`, `min-height`, `padding`, `gap`, the
  `.glass`/`.sr-box` radius) live in `@layer components`, so utilities on the element (`hidden lg:flex`,
  `min-h-[56px]`, `px-6`, `rounded-full`) still win. Buttons: `.sr-primary/.sr-outline/.sr-dark/.sr-ghost/.sr-danger`
  default to `inline-flex`, 48px high, `0 22px` padding; `.sr-sm` = 40px, `0 16px`, 14px text.
- `.sr-btn` alone has no look (only transitions + press shrink); pick a variant. `.sr-primary` text is
  `#fff !important`; never put `text-*` on it.
- The boot script also adds `html.sr-js`. `.sr-rv` is only hidden under `.sr-js`; `.sr-bar` shows its final width
  without JS. The theme toggle is hidden without JS.
- Open/on states: `.sr-side.is-open`, `.sr-scrim.is-open`, `.sr-follow.is-on`, `.sr-nav.is-pill`, `body.menu-open`.
  Closed `.sr-side` gets `inert` from the script; children of a panel get `--i` automatically if missing.
- Nav/header classes: `#sr-nav.sr-nav > header.sr-nav-in`, `.sr-brand` (+ `.sr-brand-mark` green tile),
  `.sr-nav-links` (links with `aria-current="page"`), `.sr-nav-act`, `.sr-icon-btn`, `.sr-lang`, `.sr-credit-chip`,
  `.sr-burger` (three `<i>`), `.sr-i-sun`/`.sr-i-moon`. `shared/site_header` renders a 72px `.sr-nav-space` after
  the fixed bar unless called with `spacer: false` (the app layout does, since `main.sr-app` is padded); its
  `position:` local is ignored now. `#sr-nav-sentinel` is in the app layout; on standalone pages the script inserts it.
- Phone menu: items are `.sr-menu-i` with `style="--i:N"` (links big, `.sr-menu-row` for chips/buttons);
  `#closeMobileMenu` stays but is visually hidden until focused (the burger morphs into the close cross; Esc closes).
- Footer: `footer.sr-foot > .sr-foot-in > .sr-brand + nav.sr-foot-links + p.sr-copy` (sadu band removed).
- `.sr-meter` markup: `<div class="sr-meter"><svg viewBox="0 0 160 160"><circle class="sr-meter-trk" cx="80" cy="80" r="70"/>
  <circle class="sr-meter-val" cx="80" cy="80" r="70" data-sr-ring="86"/></svg>…</div>`; give the wrapper a size.
  JS uses `pathLength` if set, else the circle's real length.
- `[data-sr-count]` keeps any text around the number (e.g. `86%`) and the server's digit style (Latin or
  Arabic-Indic, with or without separators); the last frame restores the server text exactly.
- `.sr-tabs` items are the `a`/`button`/`[role=tab]` whose nearest `.sr-tabs` is the container (direct children
  or inside `button_to` forms). The highlight follows width, height and position, so wrapped tabs work.
- `.sr-faq`: answer is `.sr-faq-a` (overflow hidden); `summary h3` is reset to the summary's size. FAQ binding also
  runs automatically from `Seera.scan`, so calling `Seera.faq()` is optional.
- `.sr-cta` overrides, besides the listed ones, `--sr-ink`, `--sr-ink-2/3`, `--sr-bg-2`, `--sr-line-2`,
  `--sr-main-text` and `--sr-fill-rgb` (`--sr-ink` is resolved on `:root`, so it must be re-declared locally).
- `.sr-glow`'s parent is isolated automatically (`:has(> .sr-glow)`), so `z-index:-1` never hides it behind a
  parent background. An `svg` inside `.sr-glow` is placed at the top start (used by `_ambient`'s dashed arc).
- New tokens compile as planned: `text-mist/80` → `color-mix(in oklab, var(--sr-ink) 80%, transparent)`;
  `bg-fill/5`, `border-line`, `border-line-2`, `text-ok|good|warn|err`, `bg-tint`, `bg-bg-2` all exist.

**1e. Theme boot partial** `app/views/shared/_theme_boot.html.erb` (first thing in every `<head>`):

```erb
<script>(function(){var d=document.documentElement,t;try{t=localStorage.getItem('seera-theme')}catch(e){}
if(t!=='light'&&t!=='dark'){t=matchMedia('(prefers-color-scheme: dark)').matches?'dark':'light'}
d.setAttribute('data-theme',t);d.classList.toggle('dark',t==='dark');})();</script>
<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#050a07" media="(prefers-color-scheme: dark)">
```
No server values in it (edge cache). `manifest.json.erb`: `theme_color` and `background_color` → `#ffffff`.

**1f. Layout** `application.html.erb`: `<html … class="scroll-smooth">` (no `dark`), boot partial first,
remove old theme-color meta, body `bg-darkBase text-mist selection:bg-tint selection:text-ink`. Inline style block
(L60-111): `.gradient-text` → solid `--sr-main-text`; `.blob` → `--sr-glow`; `#mobile-menu` transition
moves into `.sr-menu`. Keep L148-332 behaviour (`.js-hover-active`, `.btn-loading`, `.js-loading-btn`) but
recolour (R1-R7). Add `<div id="sr-nav-sentinel" aria-hidden="true">` at top of body.

**1g. Header** (`_header` + `_site_header`): `<div id="sr-nav" class="sr-nav">` wrapping
`<header class="sr-nav-in">`. Keep every link, form, the `authenticity_token` logout form, credit chips
(`data-testid="header-credit-chip"`, `mobile-credit-chip`), `/?locale=en` link, `#mobileMenuBtn`,
`#closeMobileMenu`, `#mobile-menu`. Brand tile = green gradient with white mark (preview L160-162). Nav links
`.sr-nav-links a` with `aria-current="page"` styled `--sr-main-text`. Add the theme toggle before the
language chip with `aria-label="<%= t('nav.theme_toggle') %>"` and `aria-pressed`. Primary CTA = `.sr-btn
.sr-primary .sr-sm`; login = `.sr-outline`. Burger becomes three-line morph (`.sr-burger`, L172-177) but keeps
its id. `_site_footer`: preview L456-460 layout; keep `/cv-templates`, `/jobs` links.

**1h. Other shared partials:** `_ambient` → `.sr-glow` markup (keep one `.sr-orb1` inside an
`aria-hidden="true"` div and one faint `svg.sr-spin` dashed arc in `var(--sr-line-2)`: pages test needs both);
`_logo_mark` spark → `var(--sr-tint)`; `_sadu_band` keeps its interface but draws a hairline in
`var(--sr-line-2)` (no gold); `_flash_alert`, `_confirm_dialog` (keep `.bg-red-600` on the confirm button and
Stimulus targets), `_consent_banner` (`#consent-banner[hidden]`), `_cookie_settings`, `_ai_progress` (keep
`[data-ai-progress-recheck]`): apply R1-R12.

**1i. `_site_scripts`** (one IIFE, ES5-safe, no deps, idempotent via `dataset.bound`) exposing `window.Seera`:
`setTheme(t)` (sets attr, `.dark`, both theme-color metas' `content`, `localStorage`; with no saved choice,
follows `matchMedia` changes), `scan(root)`, `count(el)`, `tabs(el)`, `openPanel(id)`, `closePanel()`,
`faq(root)`. On load: nav pill via IntersectionObserver on `#sr-nav-sentinel` (no scroll listener),
mobile menu (existing ids; toggles `body.menu-open`, Esc closes, body scroll lock), reveal observer for
`.sr-rv, .sr-reveal, .sr-mask` (`.is-in`), counters/bars/meters observer, tabs, panels (delegated clicks),
follow pill, theme toggle (delegated), debounced `MutationObserver` that calls `scan()` on added elements.
Port logic from preview `app.js` L379-432, 509-533. Reduced motion: no counting, no follow pill, bars at final
width, panels/menu without transform transitions. Keep the iOS `touchstart` line.

**1j. Locales:** `nav.theme_toggle` (en "Switch theme", ar "تبديل المظهر"). Nothing else new.

---

### U2 Landing page (depends on U1)

**Owns:** `app/views/home/index.html.erb`, `config/locales/home_landing.{ar,en}.yml`,
`test/controllers/home_controller_test.rb`.

Restructure to the preview's order (`app.js` L89-166) using existing copy keys. Shared components come from U1;
landing-only CSS stays in the page's `<style>` block, renamed to `lp-` classes: `.lp-hero`, `.lp-ask`,
`.lp-how`, `.lp-how-pin`, `.lp-wheel`, `.lp-c`, `.lp-step`. Remove gold from the old `.lp-*` rules (L84-101).

- `<head>`: R11 (boot partial, drop `class="dark"` and theme-color meta).
- Hero `#top`: `.sr-glow`; `.sr-badge`; headline split into `.sr-w` spans (Arabic splits on spaces too); second
  line `--sr-main-text`. Pill form `.lp-ask[data-lp-ask]`: GET to the existing "by job" CTA href, `input
  name="job_title"`, `dir="auto"`, `.sr-primary` submit. Self-typing ghost text cycles 4 sample titles from new
  keys `home_landing.hero_samples` (ar/en arrays); stops on focus/input; static first sample under reduced
  motion (port `app.js` L443-463). Secondary CTAs: builder `.sr-dark`, analyze and LinkedIn `.sr-outline`.
  Product shot inside `.sr-frame` with `.sr-meter`, `.sr-bar`s, `data-sr-count` (port L109-119).
- Features: bento of four `.glass.sr-box.sr-rv` (L123-137, grid in page CSS).
- Tagline: keep `[data-lp-tagline] .lp-tw` words; restyle as preview `.tw` (opacity .22 → 1); keep the L431-451 script.
- How it works `#how-it-works`: pinned section, steps list (buttons, `aria-expanded`), wheel of six circles on
  an arc (`aria-hidden="true"`, `data-lp-wheel`) rotating every 2s with motion blur, top circle large/filled,
  ring pulse on arrival; scroll position picks the active step. Port `app.js` L472-508 and CSS L326-371.
  Reduced motion or `<900px` with no sticky support: no pin, no rotation, steps stay clickable.
- Templates `#templates`: `.sr-strip` of existing thumbnails with `data-sr-follow` (label = existing "preview"
  copy); keep existing links/testids.
- Pricing (keep `data-testid="landing-pricing"`, `pricing-table`, `BILLING_ENABLED` guard): preview `.price`
  table styles; buy buttons `.sr-primary`, free `.sr-outline`.
- FAQ `#faq`: keep six `<details>` with `<h3>` in each summary; wrap in `.sr-faq`; call `Seera.faq()`.
- Final CTA `#start`: `.sr-cta.sr-box` with `.sr-dark` button; delete the inline sadu pattern.
- Keep: `a.lp-skip[href='#main']`, `main#main`, two `a[href='/coach']`, consent banner, header via
  `render "shared/site_header", home: true`.

### U3 Resume builder (depends on U1)

**Owns:** `packs/resume_builder/app/views/**` **except** `resumes/generate_pdf.html.erb` and any PDF/ATS
template; `app/frontend/components/MultiStepResumeForm.jsx`, `CvActions.jsx`, `PdfPreviewButton.jsx`,
`CvBuilderPdfPreview.jsx`, `app/frontend/components/cv-builder/*`, `app/frontend/entrypoints/resume_form.jsx`.

- R1-R12 across all owned files (heaviest: `resumes/index` 19/16, `show` 16/6, `CombinedStep1-3`,
  `MobileDatePicker`, `ReviewStep`, `PersonalInfoStep`, `LocationCombobox`, `FormUtils.js`).
- `resumes/index`: page header like preview `.page-h`; existing counts → `.sr-stat` + `data-sr-count` +
  `.sr-bar`; existing filters (if any) → `.sr-tabs`; resume rows → `.glass` row cards with `.sr-st` status.
- Builder steps indicator → `.sr-tabs` (active `aria-selected`/`aria-current="step"` as already rendered) so the
  highlight slides between steps; step panes slide (preview `.slide-x`, L607-610) in JSX state; live CV preview
  stays white paper (`.keep-light`) in both themes.
- ATS template picker/preview (`ats-template-picker`, `ats-preview-button`, `ats-preview-backdrop`,
  `[role=dialog][aria-modal]`): restyle as `.sr-side` slide-in from inline-end on desktop, bottom sheet on
  phones; keep testids and focus behaviour.
- Primary actions `.sr-primary`, secondary `.sr-outline`, download `.sr-dark`.

### U4 AI tools (depends on U1)

**Owns:** `packs/ai_tools/app/views/**`, `app/frontend/components/CvAnalysisResults.jsx`,
`app/frontend/entrypoints/cv_analysis_results.jsx`.

- R1-R12 (`cv_generations/new` 39/13 and its `<style>` L10-35, `_status_chip` → `.sr-st` with `--sr-ok/warn/err`).
- `cv_generations/new`: prefill the job title field from `params[:job_title]` (view only; read the real field
  name; escape via the form helper). This makes the landing pill form land pre-filled.
- `cv_analyses/show` + `CvAnalysisResults.jsx`: score ring → `.sr-meter`; keep the count-up hooks L106-150 but
  colour via vars; `MUTED`/`SOFT` consts L83-84 → `rgb(var(--sr-ink-rgb) / …)`; score colours L98+ →
  `--sr-ok/--sr-good/--sr-warn/--sr-err`; category bars → `.sr-bar`; keywords `.sr-tag.ok/.miss`; result
  panels inside a `.sr-frame` on desktop only if it fits without new text.
- `cv_generations/index|show|stats`: counts → `data-sr-count`; keep `.sr-page section.glass`,
  `article#cv_generation_N.glass`, `aside.glass dl`, `body.sr-app-long`, `#cv-generation-results`,
  `#cvgen-show-processing[role=status]`, `[data-status=completed]`; `a.glass-soft[data-cta=edit-in-builder]`,
  `a.sr-primary[data-cta=…]` on analysis.
- `cv_analyses/new`: upload zone as preview `.drop` (L583-586, inline in this view or `.sr-input` + dashed
  border utilities); language choice → `.sr-tabs`.

### U5 Accounts, billing, coach, job applications (depends on U1)

May be split into **U5a** (accounts + billing) and **U5b** (coach + job_applications); the file sets do not overlap.

**Owns:** `packs/accounts/app/views/auth/**`, `packs/accounts/app/views/profiles/**` (**not** `emails/`);
`packs/billing/app/views/**`; `packs/coach/app/views/**`, `app/frontend/components/coach/*`,
`app/frontend/entrypoints/coach_chat.jsx`; `packs/job_applications/app/views/**` (**not** `emails/`).

- Login (standalone): R11; layout of preview `login()` (L315-330): centred `.glass` card, social buttons
  `.sr-outline` full width, `.or` divider, email/OTP steps cross-slide (`.slide-x`). Keep `input#email.text-base`,
  `#email-step.hidden`, `#otp-step`, `#resend-otp`, `#change-email` and the L253-356 script behaviour.
- Profile: meters → `.sr-bar`; danger zone with `.sr-danger`; keep the confirm dialog markup
  (`dialog [data-confirm-delete-target=confirmButton].bg-red-600`).
- Credits (behind `BILLING_ENABLED`, unchanged guards): balance `data-sr-count` in `--sr-main-text` keeping
  `data-testid="credit-balance"`; packs as `.glass.sr-box`; activity rows `.plus` `--sr-ok`.
- Coach: chat bubbles (AI = `--sr-bg-2` well, me = main gradient), proposal card before/after, draft panel
  `.sr-side` on `<900px` opened by an existing control, sticky slide-in on desktop (L611-628). Keep
  `#coach-chat-root[data-*]`, `form[data-submit-once]`.
- Jobs dashboard (behind `SEERA_APPLY_ENABLED`): `_tracker` tabs → `.sr-tabs` over the existing links with
  `aria-current=page`; counts `data-sr-count`; match score bars `.sr-bar`; keep every IM§5 testid
  (`apply-switch`, `apply-tabs`, `tab-*`, `count`, `applications`, `matches`, `preferences`, `status`, `score`,
  `sent-at`, `cv`, `proof`, `open-job`, `no-cv`, `setup-errors`, `consent`) and `div.sr-page[dir=rtl]` on
  profiles/edit. Preferences may open as `.sr-side` only if it is already a separate block on the page.

### U6 Imports, structured editor, static, SEO and error pages (depends on U1)

**Owns:** `packs/imports/app/views/**`, `app/frontend/components/StructuredCvEditor.jsx`,
`app/frontend/entrypoints/linkedin_import.jsx`; `app/views/pages/**` (`privacy.html.erb`, `terms.html.erb`,
`privacy/_body_en`, `_body_ar`); `app/views/seo/**`; `public/400.html`, `404`, `406`, `422`, `500`,
`maintenance.html`.

- Standalone docs (privacy, terms, five SEO pages, `linkedin_imports/status`): R11, then R1-R12. Privacy
  bodies have 62 gold hits each, mostly link/heading accents → `--sr-main-text`. Page `<style>` blocks
  (privacy L20 `.glass-card`, terms L19, `seo/cv_template` L99, `cv_templates_index` L54) → vars.
- SEO template index: thumbnails as `.sr-box` cards with `data-sr-follow`; shared `.sr-faq`/`.sr-cta` where
  those blocks already exist.
- `StructuredCvEditor.jsx` (26/2): R12; section tabs → `.sr-tabs` if it has tabs.
- Public error pages are static (no Rails, no shared partials): inline a copy of the boot script, a
  minimal `<style>` with the light/dark variables, logo, message and a `.sr-primary`-like home link. Keep
  existing ar/en copy; maintenance page loses its purple.

### U7 Integration and sweep (depends on U2-U6)

**Owns:** `app/frontend/lib/locales/{ar,en}.json` (React strings units asked for in handbacks), new tests in
section 5 marked U7, `docs/design-system.md` (new: the variables table and class contract from this plan so later
agents reuse them), any small U1 follow-ups requested in handbacks.
- Repo sweep (excluding emails, PDF/ATS templates, `app/assets/builds`, `tmp/`):
  `grep -rniE "d6b877|c9a65e|a8842f|6f5418|c8a96a|214, ?184, ?119|200, ?169, ?106|238, ?243, ?238|#eef3ee" app packs public`
  must return only the `--sr-warn` definitions; `grep -rn 'class="dark' app packs` and `theme-color" content="#07`
  must return nothing.
- Visual pass: ar and en, light and dark, 1440px and 390px, reduced motion on and off, for every screen in IM§4.

## 4. Data

None. No migrations, schema, model or job changes; no production data or secrets touched. The only stored
state is client-side `localStorage["seera-theme"]` (`"light"`/`"dark"`), not personal data, so no consent
change is needed (check the PostHog/consent banner does not gate it).

## 5. Tests

Every unit runs, before handback: `bin/rubocop`, `bin/brakeman --no-pager`, `bin/importmap audit`,
`yarn build:css && npx vite build`, `bin/rails db:test:prepare test test:system`, plus its focused tests.

| Unit | Must stay green | Add / change |
|---|---|---|
| U1 | all of IM§5, `test/views/ai_progress_partial_test.rb`, `no_cdn_scripts_test.rb`, `content_security_policy_test.rb`, `locale_isolation_test.rb`, `profile_confirm_delete_markup_test.rb` | new `test/views/theme_boot_partial_test.rb`: script reads `seera-theme`, sets `data-theme` and `.dark`, two theme-color metas with media; new `test/controllers/theme_markup_test.rb`: a layout page has no `dark` in `html[class]`, has `[data-sr-theme-toggle][aria-label]` in ar and en, keeps header testids |
| U2 | `home_controller_test.rb` (lp-skip, `.lp-tw`, `#faq details`=6, `#faq h3`, consent, `/coach`×2, header/footer links, `/?locale=en`) | assert `form[data-lp-ask] input[name=job_title]`, `[data-lp-wheel][aria-hidden=true]`, boot script present, no `html.dark` |
| U3 | `resumes_controller_test.rb`, `test/system/ats_template_preview_test.rb` | assert index count uses `[data-sr-count]` with the real number as text |
| U4 | `cv_generations_glass_pages_test.rb`, `cv_analysis_next_step_test.rb`, `cv_analyses_controller_test.rb`, `cv_generations_controller_test.rb`, `cv_generation_new_page_feedback_test.rb`, `cv_generations_confirm_markup_test.rb` | `new?job_title=Data%20Analyst` pre-fills the field, and HTML in the param is escaped |
| U5 | `login_otp_step_test.rb`, `auth_controller_test.rb`, `social_sign_in_controller_test.rb`, `profiles_controller_test.rb`, `profile_confirm_delete_markup_test.rb`, `credits_controller_test.rb`, `credits_upsell_test.rb`, `controllers/coach/chats_controller_test.rb`, `controllers/job_applications/*`, `integration/job_applications/browser_fill_test.rb`, `test/system/job_applications/*` | tracker renders `.sr-tabs` containing the `aria-current=page` link; credit balance keeps its testid and has `data-sr-count` |
| U6 | `pages_controller_test.rb` (`.sr-orb1`, `svg.sr-spin`, `html[lang][dir]`), `linkedin_imports_controller_test.rb`, `cv_imports_controller_test.rb`, `no_cdn_scripts_test.rb` | privacy, terms and an SEO page render the boot partial and no `html.dark`; `test/lib/public_error_pages_test.rb`: each `public/*.html` contains `seera-theme` and no purple/gold hex |
| U7 | full suite + system | `test/lib/no_gold_colours_test.rb`: the sweep grep above as a test (allow-list: `--sr-warn` lines, emails, PDF templates) |

## 6. Risks and checks

- **`text-mist` / `text-white` on the wrong fill in light mode** (191 `text-mist`, 182 `text-white`): white text
  on white, or ink on green. Check: R9/R10 per unit; U7 visual pass in light; `.bg-primary/.bg-action { color:#fff }`
  safety rule in U1.
- **Low-alpha white utilities vanish in light** (153 `bg-white/`, 148 `border-white/`): R8 plus U1 light safety net.
- **Light mode exposes §10 gaps**: rules that were `.dark`-only for layout (`main.sr-app` padding, `min-h-dvh`
  transparency, rise motion) would disappear in light. U1 unscopes them; check every app page in light for the
  header overlapping the page title.
- **Flash of wrong theme / cached home**: boot must be the first `<head>` child on all 11 documents (layout + 10
  standalone) and public error pages. Check with JS on, OS dark, cleared storage; and with storage `light` + OS dark.
- **Tests asserting on markup** (IM§5): restyle-only rule; each unit runs its list. `svg.sr-spin`/`.sr-orb1`
  survive in `_ambient`.
- **Performance**: rotating blurred layers in `.sr-box`, `backdrop-filter` on the pill nav, marquee. Keep ≤ ~6
  boxes per viewport; `.glass` stays static; check Lighthouse mobile on `/` and `/resumes` against the current
  build (no worse than −5 performance); pause animations under reduced motion.
- **Tailwind v4 `@theme inline` + `color-mix`**: confirm opacity modifiers on var-backed tokens compile and render
  (`text-mist/80`, `bg-fill/5`) in Safari 16.4+; this is the same support floor Tailwind v4 already needs.
- **React vs shared script**: helpers must be idempotent; the `MutationObserver` must not re-init the same node
  (`dataset.srBound`). Check builder step changes still slide the highlight and do not leak observers.
- **RTL**: edge-light, shine sweeps, bars, side panels and the wheel are direction-aware; check each in ar.
- **Paid/flagged features**: billing (`BILLING_ENABLED`), coach (`COACH_ENABLED`), Seera Apply
  (`SEERA_APPLY_ENABLED`) guards stay exactly as they are; only markup inside them changes.
- **CSP**: inline scripts/styles are allowed and no nonce is used (`config/initializers/content_security_policy.rb`);
  no new external hosts (fonts already load as today).

## 7. Out of scope (follow-ups)

Emails (`packs/accounts/app/views/emails`, job_applications emails), PDF/ATS CV templates and
`resumes/generate_pdf`, `home/download_pdf`, raster `public/og-image.png` and icons (gold spark), Administrate admin
screens, and the agent instruction files under `.claude/agents/` that still describe "Seera glass" (owner to update).
