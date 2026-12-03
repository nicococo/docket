# Changelog

All notable changes to docket are documented here. Format loosely follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions track
the `Cargo.toml` `version` field.

## [0.5.7] - 2026-12-03

### Added

- **Space toggles note subtrees.** In Notes list focus, press Space on
  a group or a note with children to collapse or expand its subtree.
  Triangles show expanded/collapsed state; dots distinguish leaf notes.

## [0.5.6] - 2026-12-02

### Fixed

- **Intermittent CI failures.** Dispatch tests execute a stable fixture runner
  instead of newly written executables, avoiding Linux `Text file busy` errors
  during parallel subprocess launches. Failed response assertions now include
  the underlying error.

### Changed

- **Feed topic navigation.** Topics now group sources into a combined stream,
  with a source selector below the topic row. `t` cycles topics; `a`/`s`
  cycle sources. Settings → Feeds uses a multi-select topic picker with all
  topics selected by default. `docket setup feed add NAME URL --topic TOPIC`
  adds a source to a topic.
- **More starter feeds.** Add sources for electronic music, security, family,
  and ideas topics, and make all configured topics selectable in Settings.
- **Clear feed config semantics.** Sources use `name` and `topic`; older
  `topic`/`category` configs still load and migrate on save. Unclassified
  legacy sources go into `Other`.

## [0.5.5] - 2026-12-02

### Added

- **Feed topic groups.** Group sources under AI, Crypto, World News, Music,
  Markets, Electronic, Hacker, Family, Ideas, Optimising, or custom topics;
  switch with ←/→ or h/l, jump with 1–9 and 0 for the tenth topic, and hide
  topics in Settings → Feeds.
- **Notes list is a tree.** A `>` in a note's title nests it: `Work>TODOs`
  shows as a `TODOs` leaf under a collapsible `Work` group (a note
  titled exactly `Work` becomes the group's own row). In list focus,
  `h`/`l` collapse/expand or step to parent/child, Enter toggles a
  group, and open groups are remembered across restarts. Files stay
  flat on disk (`Work-TODOs.md`).

### Changed

- **docket is now a fixed 4-pane app, not a configurable dashboard.**
  Calendar, Feeds (AI news), Notes, and Email always render in the
  same arrangement — the `[layout]` grid, per-cell placement, and
  `stack` (multi-widget tab multiplexing) are gone. This is a
  deliberate narrowing: docket exists to pull information sources
  together and move content between them, not to be a customizable
  widget canvas.
- **Config collapses to one file**, `~/.config/docket/config.toml`,
  with a table per pane (`[global]`, `[calendar]`, `[feeds]`,
  `[notes]`, `[email]`, `[llm]`) instead of `config.toml` +
  `calendar.toml` + `news.toml`/`feeds@<instance>.toml` +
  `email.toml` + `notes.toml` + `llm.toml` + `colorschemes.toml`.
  `credentials/` is unchanged (still a separate directory with 0600
  perms — secrets don't belong in a file you sync to dotfiles). The
  config watcher now reparses the one file and reapplies every pane's
  config on any change, rather than dispatching by changed filename.
  **Breaking**: existing installs must delete `~/.config/docket/` and
  re-run `docket --init`, or hand-migrate their settings into the new
  single-file shape — there is no migration tool.
- Colour palettes are now compiled into the binary
  (`src/theme/builtin_schemes.toml`) instead of a user-editable
  `colorschemes.toml`; `:scheme <name>` still works, just switching
  between built-in palettes rather than re-reading a file.
- ICS gained a proper setup walkthrough in `INSTRUCTIONS.md`
  (including multi-account via `[[feeds]]`), since it's now the
  documented way to add multiple calendar accounts (CalDAV is
  single-account; the old multi-account docs covered Google/Outlook
  OAuth specifically).

### Removed

- **The Resources and News widgets**, entirely. Resources (CPU/mem
  monitor) had no dependents and was off-thesis for an
  information-distillation tool. News (single-feed RSS reader) had
  been fully superseded by Feeds (the tabbed multi-source RSS reader)
  in every real layout; Feeds never actually depended on News's code
  despite a stale `Cargo.toml` comment claiming otherwise. Also
  removes `ui::chart` and `view_tier::row_split`, which existed solely
  to serve Resources' sparkline/process-list rendering.
- **Multi-instance widgets** (`kind@instance`, e.g. `feeds@ai`,
  `feeds@wsj`). With a fixed one-of-each-kind layout there's no more
  need for multiple instances of the same widget kind — Feeds already
  supports multiple *tabs* within its one pane via repeated
  `[[feeds.feeds]]` entries, which was the only real "multiple
  sources" need.
- **Multi-profile support**, entirely: `src/config/profiles.rs`,
  `src/config/migrate.rs` (the old flat-config → profiles migration
  tooling), the `--profile`/`-p`/`--new-profile`/`--list-profiles`/
  `--rename-profile`/`--delete-profile`/`--migrate-profiles`/
  `--cleanup-flat-config` CLI flags, and `cache::remove_profile_cache`.
  Config now lives flat at `~/.config/docket/` (no `profiles/<name>/`
  nesting) and cache flat at `~/.cache/docket/`; only one dashboard
  identity was ever in use, so the isolation this bought wasn't
  worth the surface area.
- The bundled screenshots and demo-video link in the README (they
  depicted widgets removed in an earlier pass) and three docs written
  for a multi-widget-author / multi-profile story that no longer
  applies: `docs/widget-sdk.md`, `docs/multi-account-spec.md`,
  `docs/profiles-spec.md`.
- **Google and Microsoft OAuth support**, entirely: `src/auth/`
  (`google/`, `microsoft/`, `loopback.rs`, `registry.rs`), the
  OAuth-backed Calendar providers (`calendar/google.rs`,
  `calendar/outlook.rs`) and Email providers (`email/gmail.rs`,
  `email/outlook.rs`), the `--auth <provider>` CLI flag, and the
  seeded `google_oauth_client.toml` / `microsoft_oauth_client.toml`
  credential templates. docket's Calendar backends are now CalDAV,
  ICS/webcal, and local TOML events; Email is IMAP-only. No app
  registration, consent screen, or browser handshake required for
  any supported backend — every credential is a hand-edited TOML
  file under `~/.config/docket/credentials/`.
- The Calendar widget's `o` "open in browser" picker, which only ever
  produced a target for the two removed OAuth providers (CalDAV/ICS/
  Local calendars have no canonical web URL to deep-link to).
- `credentials::save`/the credentials-dir global/per-profile tiering —
  both existed solely to support OAuth token writes and client
  registrations; every remaining credential file is user-written, so
  `credentials::load` is now the module's only entry point.

## [0.5.4] — 2026-11-30

### Changed

- **Arcade is now the default theme.** Paper inherits the terminal background
  to avoid flicker from painting a light background across every pane.
- **Notes theme.** Adds a dark background to the Notes pane only; other panes
  continue using the terminal background. The readability checker also checks
  the Notes background.

## [0.5.3] — 2026-11-30

### Added

- **Five selectable color themes** in Settings → Theme, from terminal-native
  Docket colors to vivid Afterburn, Lagoon, Paper, and Arcade palettes.
  The random generator creates a contrast-aware palette, and the checker
  flags low foreground/background contrast before applying it.

## [0.5.2] — 2026-11-30

### Added

- **One-button Docket transfer between Herdr computers.** Copy accounts,
  settings, calendar file, and Markdown notes directly over SSH from
  Settings → Herdr. No cloud service or Git repository is needed; if
  destination data exists, Docket asks before replacing it. Transfer is
  one-way.

## [0.5.1] — 2026-11-27

### Added

- **Reusable Docket agent skill.** Compatible coding agents can install
  Docket's instructions globally to find its CLI and use source setup,
  shared notes, scoped memory, and cached data commands.

## [0.1.0] — docket fork

docket is a hard fork of [glint](https://github.com/ntrospect0/glint)
(see the README's Origins section) — this version resets from glint's
`0.5.0` line as a new, standalone, more opinionated project. Everything
below `[0.1.0]` is glint's history, kept for provenance.

### Removed

- **Five widgets**: Stocks, Forex, Clock, Weather, Gallery — and their
  Cargo features, default TOML seeds, and the now-dead supporting code
  each one alone justified (`market_data`, `geolocation`, chart-axis /
  braille-render helpers only they used). docket's remaining widget set
  is Calendar, News, Email, Resources, Notes, Feeds.
- **The interactive setup wizard** (`docket --setup`, ~9.7k lines under
  `src/wizard/`). First run now seeds default config files directly to
  disk via `docket --init` — no interactive flow. Non-interactive
  `--new-profile` / `--rename-profile` / `--delete-profile` /
  `--list-profiles` already covered profile lifecycle management and
  are unaffected.

### Changed

- Default `[layout]` (both the seeded `config.toml` and the built-in
  Rust fallback) is now a simple two-pane Calendar + News grid instead
  of the old five-widget Clock/Calendar/Weather/News/Stocks layout.

## [0.5.0] — unreleased

**Focus Zoom + responsive widget views.** Press `z` to enlarge the focused
widget into a framed overlay, and every widget now renders a richer view when
it's given a large (zoomed) pane — while normal grid rendering is left exactly
as before.

### Added

- **Focus Zoom** (`z` / `Shift-Z`): enlarge the focused widget to a centered
  ~90% frame over a dimmed backdrop; the home cell shows a placeholder (never a
  second live copy); state is fully preserved on enter/exit; layered `Esc`;
  `Shift-<letter>` / `Tab` / mouse retargeting; configurable `zoom_margin`
  (CSS-style, with fallback); live-reload safe.
- **`ViewTier` framework** (`Compact`/`Standard`/`Expanded`/`Full`) plus shared
  UI helpers (`row_split`, `CardGrid`, `range_bar`) so widgets can adapt to the
  space they are given.
- **Zoomed (Full-tier) views** — all Full-tier only, unzoomed rendering
  unchanged:
  - **Stocks** — fundamentals panel.
  - **Email** — split list + full-message read pane, with robust HTML→text
    body rendering (via `html2text`): comments (incl. Outlook MSO conditionals),
    `<script>`/`<style>`, and zero-width preheader junk are dropped, the full
    entity set is decoded, and lists/links/blockquotes get readable structure.
  - **Forex** — 52-week range bar (highlight-coloured) in the details column.
  - **Weather** — side-by-side city columns (home pinned, `←/→` scroll,
    prefetch-all-cities), each with a 24h temperature chart (high/low labelled),
    rain-probability bar, and a 7-day forecast.
  - **Clock** — large-digit world-clock grid (bordered cards, day/date +
    day/night glyph), stopwatch lap table, timer burn-down bar.
  - **Resources** — a decorated CPU-history chart (filled braille area with a
    green→amber→red utilisation gradient, a `%` y-axis with gridlines, and a
    time x-axis), taller process list with selection, extra columns.
  - **Feeds** — article panel expanded by default when zoomed.
  - **Calendar** — zoomed Day/Week views place agenda columns above a 3-month
    reference block (prev · current · next) whose days carry event dots
    colour-coded by calendar and are click-to-navigate; a zoomed **wall-calendar
    Month view** with bordered day cells, per-day busyness dots (count scaled to
    the day's events, split across calendars by colour), a bordered month-title
    box, the real current month always accented, clickable days, and arrow-key
    day navigation (`←↑↓→` walk the day, `h`/`l` page months, `j`/`k` scroll the
    agenda). Event data is fetched across the visible months.

### Fixed

- Gallery images render centered (top-aligned) and are never upscaled.
- Weather forecast lines no longer garble on wide panes (cell-width-correct
  layout).
- Mouse input on the dashboard no longer lags: pointer motion/drag reports are
  dropped at the source, inert clicks/scrolls don't force a repaint, and bursts
  of events coalesce into a single redraw — so clicks feel as immediate as
  keyboard navigation, even on the heavy zoomed calendar.

## [0.4.0] — unreleased

**Profiles.** `docket --profile <name>` (or `-p <name>`, or
`DOCKET_PROFILE`) runs an isolated config tree, so one machine can hold a
focused **work** dashboard, a stripped-down **travel** view, etc. — each
with its own layout, widgets, theme, and accounts. Without a profile,
docket uses `"default"`.

### Added

- **Per-profile config trees** under `~/.config/docket/profiles/<name>/`:
  layout, widget configs, the selected theme, account tokens, notes,
  runtime/wizard state, cache, and log are all per-profile.
- **Shared global layer** at the docket root: the colorscheme **library**
  (`colorschemes.toml`, with optional per-profile overrides merged by
  name) and the OAuth **client registrations** (`*_oauth_client.toml`) —
  define/register once, use from every profile.
- **Active-profile indicator** in the dashboard status bar — a
  `Profile: <name>` segment shown for any non-default profile so the
  active context is unmistakable (the default profile is unchanged).
- **Profile Manager in the setup wizard.** A bare `docket --setup` opens a
  front page listing your profiles: pick one to configure, or create /
  clone / rename / delete right there (same ops as the CLI, with a delete
  confirmation). `docket --profile X --setup` edits X directly.
- **Profile management CLI:** `--list-profiles`, `--new-profile <name>`
  (`--from <src>` to clone a profile's *config*, credentials excluded),
  `--rename-profile OLD:NEW`, `--delete-profile <name>`. Guards: names
  are validated, case-insensitive collisions rejected (macOS folds
  case), and `default` / the active profile can't be renamed/deleted.

### Changed

- **On-disk layout — flat configs keep working; migration is opt-in.** A
  pre-profiles flat `~/.config/docket/` is read **in place** by the default
  profile (no automatic move), so an older flat binary can share the
  directory safely. Migrate into `profiles/default/` explicitly — via the
  `--setup` migration prompt (recommended), or `docket --migrate-profiles`.
  The wizard prompt migrates *and* removes the now-dead flat duplicates;
  the CLI copies and leaves them (clean up later with
  `docket --cleanup-flat-config`). The shared colorscheme library + client
  registrations always stay at the root.
- **Cache, notes, and logs are now per-profile.** Notes previously
  defaulted to a shared `~/.docket/notes`; the default profile adopts any
  existing one on first run, and other profiles start empty.

## [0.3.0]

The 0.2 release is the structural refactor of docket into a plugin-style
platform: registries for widgets, auth providers, and LLM providers
became the documented seams for community contributions. The bulk of
this entry captures changes since the initial 0.2 plan — the widget
catalogue grew, two more providers landed, and the runtime got tighter
on memory, HTTP, and rendering.

### Added

#### Widgets
- **Multiple accounts of the same provider in Calendar.** A `[[providers]]`
  block can now carry an `account = "<label>"` field, so a work Outlook
  and a personal Outlook (or two Google accounts) coexist in one calendar.
  Tokens are stored per-account (`…_oauth_token.<account>.toml`); authorize
  extra accounts with `docket --auth microsoft:<label>`. A named account's
  `source` is provider-namespaced as `kind/label` (e.g. `outlook/work`),
  so per-calendar colors don't collide — even across providers. The
  setup wizard stays single-account per provider (the default account);
  extra accounts are hand-added to `calendar.toml` and survive wizard
  re-runs untouched.
- **Forex widget** (`widget-forex`). Watchlist of fiat pairs against
  a configurable primary, intraday + multi-year graphs, period toggle
  shared with Stocks, swap-primary with `s` or Enter (`:fx <code>`
  from the command bar). Pre-launch: also supports **crypto** via a
  separate `crypto_watchlist` config field. Renders Currencies + Crypto
  as visually separated sections.
- **Notes widget** (`widget-notes`, internally `notes`; was briefly
  named `sticky` during development). Vim-flavoured multi-note pad:
  normal mode for view/navigation (no cursor), insert mode for
  editing (blinking cursor). Per-note undo / redo (100-entry cap,
  preserved across note switches), `Ctrl-A` / `Ctrl-E` line jumps,
  `Ctrl-U` delete-line, `Ctrl-Z` / `Ctrl-Shift-Z` undo/redo, mouse
  click to position cursor in insert mode. Per-note `.md` files under
  `~/.config/docket/notes/<instance>/` — users can `cat`, hand-edit,
  back up, or git-track. Multi-instance via `notes@<instance>`.
- **Email widget** (`widget-email`). Unified inbox preview across
  Gmail (OAuth), Outlook (OAuth), and IMAP (app password) — adding
  IMAP brought every standards-compliant mailbox (iCloud, Fastmail,
  Yahoo, self-hosted) into scope without OAuth. Optional per-message
  LLM summaries via `s`; falls back to first N chars of plain body.
- **Stack widget**. Composite cell holding 2+ child widgets with a
  tab-strip header; `.` / `,` rotate the active widget; mouse click on
  a tab switches directly. `Shift+<letter>` focus dispatcher walks
  into stacks. Wizard surfaces a new `AssignStack` sub-page for
  multi-widget cells. Layout cell uses `widgets = [...]` instead of
  `widget = "..."` for stacks. Stack delegates keys to the active
  child first, so widgets that consume text input (Notes in insert
  mode) aren't interrupted by stack-level chord interpretation.

#### Providers + Auth
- **OpenAI LLM provider** alongside Anthropic. `LlmProviderDef`
  registry replaces a hardcoded match arm — adding a third provider
  is one struct literal. Wizard's Global page now picks the active
  provider and writes the matching `credentials/<provider>_key.toml`.
  Default OpenAI model is `gpt-5-mini`; freely overridable in
  `llm.toml` since the field is sent verbatim to the Chat
  Completions API.
- **`AuthProvider` registry consolidation.** Provider knowledge that
  was scattered across four files (wizard credential capture,
  OAuth-template seeding, post-auth folder fetch, OAuth setup form
  schema) folds into a single self-describing registry entry per
  provider. IMAP joined the registry instead of living as a special
  case.

#### Forex / Stocks
- **Crypto support** in Forex. `provider::CRYPTO_CODES` registry maps
  symbols to Yahoo's hyphenated `BTC-USD` URL convention; mixed
  fiat/crypto pairs work via the new USD-pivot path.
- **USD-pivot for every Forex cross pair.** `R(a, b) = R(a, USD) /
  R(b, USD)` with each leg fetched in Yahoo's natural direction
  (`xUSD=X` for fiat, `x-USD` for crypto). Eliminates the sparse /
  404 cases on direct crypto-to-non-USD pairs like `BTC-EUR`.
- **`USD-CRYPTO` direction inversion.** Yahoo only lists `BTC-USD`,
  never `USD-BTC`; the direct fetch path now detects the inverted
  case, fetches `BTC-USD`, and reciprocates the rate so USD-as-primary
  + crypto-as-alternate works.
- **Swap-to-crypto seeds amount = 1.** Buying-power preservation
  makes no sense for crypto primaries; you always want "what is 1 BTC
  worth in X" as the immediate read.
- **Configured primary stays anchored across multi-hop swaps.** The
  user's home-base currency now stays at the top of the Currencies
  section regardless of how many primary-swaps they walk through.
- **Disk cache only persists when live primary matches configured.**
  Earlier closing-on-non-USD-primary seeded the next launch with the
  wrong-direction symbol set and every row rendered blank until the
  first fresh fetch returned.

#### Platform
- **Setup wizard redesign**. Full TUI wizard (was: stdio-only) with
  layout preset picker, per-widget setup pages driven by each widget's
  `WizardDescriptor`, inline OAuth credentials capture, post-auth
  remote-options fetch (Gmail labels, Outlook folders, IMAP folders
  pre-populated into the picker), resume buffer, and per-page Enter
  / [Save & Next] semantics. Re-runs with `docket --setup` are safe;
  the wizard preserves keys it doesn't manage.
- **Unified title bar**. Every widget gets a `▶ … ◀` focus chevron
  pair, the shortcut letter painted into the title text, and a
  right-aligned metadata suffix (Weather's location, Email's account,
  News's article count). Width-aware metadata hides on narrow panes.
  Theme split: `widget_title.focused` / `widget_title.unfocused` +
  `metadata.focused` / `metadata.unfocused`, with helpers for the
  three-tier brightness (dim / plain / brilliant).
- **Shared HTTP client** (`src/http.rs`). Eleven call sites
  (LLM providers, calendar, email, news, weather, geolocation, OAuth
  flows) now use a single process-wide `reqwest::Client` instead of
  each constructing their own. Saves TLS pool memory and lets
  keepalive work across widgets. Stocks/Forex (Yahoo cookie jar) and
  CalDAV (per-request Basic auth) keep bespoke clients.
- **Cache disk sweep**. `Cache::sweep_older_than(30d)` runs at app
  startup to drop orphan cache files left by removed widgets / renamed
  instances.
- **`+ new note · - delete` footer** in the Notes list pane.
- **Brightness signal in Notes**: body text dims when content isn't
  focused; brilliant in insert mode; plain in normal mode. Divider
  between list + content uses the same three-tier scheme.

### Changed

- **OAuth token filenames are now account-scoped.**
  `google_oauth_token.toml` / `microsoft_oauth_token.toml` became
  `…_oauth_token.default.toml` (the `default` segment is the account
  label). Config files are unaffected — an `account` field on a
  `[[providers]]` block is optional and defaults to `default`. Existing
  source builds keep working via a read fallback: when the
  account-scoped file is absent, the default account reads the legacy
  unsuffixed file, and the next token refresh writes the new name (a
  one-time self-migration). Client-config files (`*_oauth_client.toml`)
  are unchanged.
- **Renamed widget kind `sticky` → `notes`** (display name was
  already "Notes"). Module path, Cargo feature, type names, config
  filenames, and layout-cell values all moved. No back-compat
  aliases — pre-launch.
- **Project relicensed to GPL v3-or-later** (was MIT). `LICENSE`
  carries the canonical FSF text; every `.rs` file under `src/` has an
  SPDX header; `CONTRIBUTING.md` documents the DCO sign-off
  requirement and the contributor relicensing grant.
- **LLM toggles moved into per-widget TOMLs.** `summarize_with_llm`
  lives in `news.toml` / `email.toml` instead of a central `llm.toml`
  `[features]` block. The LLM layer is now widget-agnostic.
- **`AGENTS.md` replaces `CLAUDE.md`** as the contributor onboarding
  doc — vendor-neutral naming that other agent toolchains recognise.
- **Default config layout reflects the registry.** Widget registration
  is a single `WidgetDescriptor` entry instead of edits in `app.rs`.
- **News widget fetches article body for richer summaries.** When
  `s` requests an LLM summary, docket can fetch the article page and
  feed its extracted body to the LLM instead of just the RSS excerpt.
  Per-feed `fetch_body = true/false` override; widget-wide
  `fetch_body_for_summary` default. Uses `readability` for extraction.
- **Stocks + Forex series downsampled** to 240 evenly-spaced points
  before they hit memory and disk cache. 10Y daily traces compress
  10× with no perceptible chart-quality loss at TUI resolutions.
- **News in-memory summaries pruned on refresh**. Summaries for
  articles that rotated out of the feed get dropped from memory; the
  summary text remains on disk so re-encounters reload transparently.
- **Email in-memory body length capped** at 4 KB. The expanded view
  caps at 5 lines and the full-message read happens via `o` opening
  the user's mail client — no need to keep multi-KB HTML-stripped
  bodies resident for every message.
- **LLM cache trimmed**. Default capacity 1024 → 128 entries; entries
  now expire 7 days after insertion.
- **List column in Forex is dynamic-width**: targets 28 cells, capped
  at 35% of pane width. Below 60 cells the list auto-hides.

### Removed

- **Single-provider calendar config form.** `provider = "..."` and the
  top-level `calendar_ids` field are gone; use `[[providers]]` blocks.
- **Stocks `display_mode`, clock `tz` / integer-form `hour_format`
  aliases**. The canonical names (`default_display_mode`, `timezone`,
  string `"24h"`) are the only accepted forms.
- **`DataProvider` trait** (`src/providers/`). Implemented but never
  dispatched through; widgets call their concrete providers directly.
- **`--auth outlook`** alias for `--auth microsoft`. Use the registry name.
- **`docs/` folder.** `docs/docket-spec.md` + `docs/stack-spec.md` were
  scratchpads from the initial design phase that drifted from the
  implementation. Their content is captured (and kept accurate) in
  `README.md` and `AGENTS.md`.
- **`dd` in Notes normal mode**. Normal mode is now view-only (no
  cursor); line editing happens in insert mode with `Ctrl-U`.

### Fixed

- **Stack pane swallowing typed `.` and `,`**. Previously, typing
  text containing periods or commas into a widget inside a stack
  rotated the stack on every such character. The stack now offers
  the key to its active child first; rotation only fires when the
  child returns `Ignored`.
- **Forex `USD-CRYPTO` symbol 404s**. See "USD-CRYPTO direction
  inversion" above.
- **Forex configured primary disappearing after a second swap**.
  Multi-hop swaps now anchor `config.primary` to position 0 of its
  category every time.
- **Forex blank rows on relaunch after non-USD primary**. Disk cache
  only writes when live primary matches configured.
- **Memory bloat**. Bounded every accumulating in-memory store
  (News summaries, Email bodies, Stocks/Forex series, Gallery
  thumbnails, LLM cache), consolidated 11 HTTP clients into one
  shared instance, added a 30-day cache sweep on startup. Steady-state
  RSS dropped by roughly a third on the reference dashboard.

### Deferred

- **Custom-page wizard escape hatch** for third-party widgets that
  need a multi-step setup the declarative `WizardField` schema can't
  express.
- **Dynamic widget registry** for out-of-tree widget crates (inventory
  / linkme-style runtime registration). Add when a concrete community
  widget needs it.
- **Tiered credential storage backends.** Replace today's single
  plaintext-with-0600 path with three pluggable backends behind one
  trait: OS keychain (macOS Keychain / Windows Credential Manager /
  Linux Secret Service via the `keyring` crate), host-bound encryption
  (AES-GCM with key derived from the platform machine-ID via the
  `machine-uid` crate, for headless / SSH-only / homelab where Secret
  Service isn't available), and the current plaintext file as
  universal fallback. Selected via `credentials_backend = "auto" |
  "keychain" | "host-bound" | "plaintext"` in `config.toml`; `auto`
  picks the strongest available tier and logs which one won.
  PR-sized chunks: (1) extract `CredentialBackend` trait + refactor
  existing plaintext path through it, (2) add `keychain` backend +
  Linux-headless probe, (3) add `host-bound` backend with HKDF + a
  per-install salt file, (4) wizard integration with explicit
  backend-pick UI, (5) one-shot migration of existing plaintext files
  on first read. Honest framing in docs — host-bound is
  leak-resistant, not encrypted against local processes running as
  your user.
- **Upgrade `imap` dep when `3.x` stabilises** to clear the
  `imap-proto 0.10.2` future-incompat warning (trailing-semicolon
  macro pattern; rust-lang issue #79813). Informational today, not
  blocking. `imap` 2.x pins `imap-proto` `^0.10` so a transitive
  bump isn't an option without forking.
- **`v0.2.0` cut.** The version field bumps when README + INSTRUCTIONS
  + AGENTS + LICENSE land as a final polish pass and the first GitHub
  release is tagged.
