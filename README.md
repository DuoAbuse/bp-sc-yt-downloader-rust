# beatport-downloader-rs (bpdl)

Rust rewrite of the Beatport/SoundCloud/YouTube downloader
(`E:\Strata Workspace\Beatport Downloader`, v2.3.15 on disk).

## Ground rules

- The original project is READ-ONLY. Never edit it.
- `reference\` is a source-level copy of the original (manifest below).
- The rewrite lives in this folder, its own git repo.
- Skills: ponytail (full) for build discipline, frontend-design for GUI
  identity, grilling for plan decisions.
- Pain point driving the rewrite: GUI load/render speed, not the engines.
  Tk's retained-mode widget model is the ceiling; the rewrite must draw
  rows from state, not sync thousands of widgets.

## reference\ manifest

Copied 2027-01-01 (29 files, 1.43 MB):

- `beatport-downloader.pyw` - 14,347 lines (13,612 non-blank), Tk GUI +
  orchestration
- Engines: `beatport_engine.py`, `pro_engine.py`, `bp_match.py`,
  `scyt_match.py`, `source_router.py`, `rekordbox_sync.py`,
  `signup_window.py`, `signup_host.py`, `bp_media_probe.py`,
  `gen_scyt_match.py`, `refresh_syt_titles.py`, `clean_core.py`
  (clean_core came from the workspace root; shared with Rekordbox)
- Tests: `test_bp_match.py`, `test_scyt_match.py`, `test_source_router.py`
- Docs: `ROADMAP.md`, `BEATPORT_GUI_ROADMAP.md`, `FUSED_APP_ROADMAP.md`,
  `MISSION_WORKLOG.md`, `audit-compare-strip.md`
- State/schema samples: `bp-plan-last.json`, `yt-dlp-gui-config.json`,
  `beatport-client-id.json`, `beatport-pro-session.json`,
  `beatport-tokens-link.json`, `beatport-tokens.json`, `icon.ico`,
  `.gitignore`
- `facts\` (working digests by subagents): `docs-digest.md`,
  `engines.md`, `support-and-schemas.md`, `pyw-architecture.md` - all
  four done

Deliberately NOT copied:

- `ffmpeg\` (338 MB binaries) - Rust app references the existing
  `Beatport Downloader\ffmpeg\ffmpeg.exe` via config; bundle later
- `bp-search-cache.json` (22.4 MB runtime cache) - not copied; structure
  mapped from the live file in `facts\support-and-schemas.md` §5
- `_probe\` (~300 MB probe artifacts), `download-log*`, `bp-signup-*`
  runtime junk, `__pycache__`

## Established facts (2027-01-01)

- Toolchain: rustc/cargo 1.98.1 stable, x86_64-pc-windows-msvc
  (`C:\Users\Luka\.cargo\bin`).
- yt-dlp is driven IN-PROCESS as a Python library: `yt_dlp.YoutubeDL(opts)`
  at pyw lines 1275, 1288, 1537, 1724, 3305; `build_options(cfg,
  ffmpeg_path)` at line 2026 builds the options dict. The Rust port maps
  these to yt-dlp CLI flags (same postprocessor options, flag form).
- ffmpeg: `LOCAL_FFMPEG_DIR = <pyw dir>\ffmpeg` (pyw line 4409), plus a
  startup BtbN auto-update check (history at pyw line 294).
- `clean_core.py` is the single title-cleaning engine shared with the
  Rekordbox tool (pyw lines 39-57, imports from candidate dirs).
- `cfg` is a config dict, not a module (pyw line 7615 docstring).
- `__version__ = "2.3.15"` on disk.

From the docs digest (`facts\docs-digest.md`, citations therein):

- Product is a two-step flow: paste SC playlist → Plan routes every
  track through the source router (BP search → match gate → tier
  EXACT/STRONG/WEAK/NONE → quota policy) → reviewable plan table
  (dblclick WEAK to accept/reject) → Download executes BP rows via the
  Beatport worker and SC rows via yt-dlp with the untouched DRM→YT
  fallback [FUSED §2].
- The matcher is the risky core: "when in doubt → SC", duration ±10s is
  the arbiter (never the edit name), leet-fold normalize + remix-group
  split + artist tokens → search → same-song filter → duration → ISRC
  veto [FUSED §3]. Porting bp_match/source_router is the engine-side
  crown jewel.
- Quota: lane 1 (PRO demo) = 10 FLAC/24h + 50 AAC/day; lane 2 (own
  streaming account) unmetered; overflow opt-in = two checkboxes
  (Beatport AAC 256, SoundCloud) [FUSED §4.1–4.2a].
- Headless CLI house rule: `--plan ENTRIES.json --out PLAN.json` runs
  the whole cascade without Tk — the Rust rewrite should mirror it
  (entries in, plan out) [FUSED §5.2].
- The compare strip (SC-vs-BP card pair under the plan table, async
  cover pool, verdict panel, ≤8 signal chips) is the most-audited GUI
  feature; the redesign must cover it [AUDIT].
- Plan-row schema (the GUI data model, `facts\support-and-schemas.md`
  §2): `{generated, policy(10), lanes, summary, rows}`; each row 16
  keys with nested `entry` (13-key SC source row), `chosen_variant`
  (15-key BP candidate), `gates` (20 keys incl. `rows` = full candidate
  pool). Config is source of truth: plan `policy` block mirrors
  `yt-dlp-gui-config.json` keys (32 keys total, facts §3).
- Rekordbox sync is LIVE post-download (pyw 12359, 13166-13362), not
  just parked: SQLCipher4 write into `master.db`, key recovered via
  Blowfish-ECB on the rekordboxAgent `options.json` blob; 78-column
  djmdContent insert; 5 safety gates (facts §1).
- Engines (`facts\engines.md`): three module globals the pyw mutates -
  `bp_match.DUR_OK` (set per plan by the router, L388),
  `scyt_match._CLEAN_CATS` (rewired via exec-into-globals; the `_sm`
  name is shadowed by a source_mode string at pyw L6752),
  `beatport_engine._LAST_TS` throttle. Both lanes hold ROTATING
  credentials (lane 2 refresh rotates the token pair; lane 1 cookie
  rotates via Set-Cookie capture). Quota taxonomy: FLAC-limit downgrades
  inside the sign-fetch loop vs daily-cap halting the batch.
  `test_scyt_match.py` is a differential contract test - the extracted
  module must stay output-identical to the pyw region it came from.
  `clean_core` is the only fully-stateless module - the cleanest Rust
  port target. Ranked port hazards: end of engines.md.
- Line-count artifact: the pyw is 14,347 total lines, 735 blank
  (13,612 non-blank). `Measure-Object -Line` skips blanks; all agent
  line numbers are true file lines.
- pyw architecture (`facts\pyw-architecture.md`): the plan table is a
  Treeview with FAKE cells - every cell is a band-relative child widget
  on a clip canvas (PIL images for FROM badge, before/after titles,
  WHY), scroll only moves bands, row events are re-synthesized onto the
  tree; right-click = plain BP-decision toggle via one write path
  `_plan_set_conf`. egui draws the same table honestly from state - the
  widget-sync bug class dies with the port. Threading: one
  `(kind, payload)` queue (19 kinds) drained on the Tk thread every
  120 ms; ~12 daemon workers touch queue/cfg/files only, never Tk;
  cancel is between-entry only, pause between tracks. `build_options`
  (2026-2127) is the yt-dlp flag surface: 7 custom app keys ride the
  opts dict and are stripped before YoutubeDL; no `noplaylist` on
  purpose (the app expands playlists itself). `bp-plan-last.json` is
  written on every render (8396) but never read back - write-only
  artifact; the Rust plan viewer is its first reader. Palette constants
  at 1064-1076 (BG/CARD `#25272e`, ACCENT `#4f7cff`, WARN `#ff7b72`,
  weak amber `#e8c46a`) seed grill round 2 design tokens. CLI token
  resolution is link-file-first (`beatport-tokens-link.json` over
  `beatport-tokens.json`).
- Rewrite candidate list + "already shipped, don't rebuild" list:
  `facts\docs-digest.md` §6.

## Module map

Roles from the docs digest (product level, `facts\docs-digest.md`);
the engines agent refines APIs and call sites as its port proceeds.

| Module | Size | Role |
|---|---|---|
| beatport-downloader.pyw | 14,347 lines | Tk GUI: plan table + overlay widgets, compare strip, quota meter, signup flow, download orchestration, headless CLI, yt-dlp options |
| beatport_engine.py | 67 KB | Lane 2: own Beatport Streaming account, v4 API (OAuth2 password grant / LINK token, 10-min expiry + rotation); FLAC 44.1/16, no documented quota cap |
| pro_engine.py | 55 KB | Lane 1: PRO demo site (search + sign-download unauthenticated); FLAC 16/44.1 native-source + AAC 128 fallback; quota 10 FLAC/24h + 50 AAC/day |
| bp_match.py | 54 KB | Search + gate → `{tier, reason, chosen_variant, gates}`; duration arbitration, ISRC veto; pinned by test_bp_match.py |
| scyt_match.py | 61 KB | SC/YT matching core, extracted verbatim from the pyw (clean_core optional-import; in-file defs stay as fallback); generated by gen_scyt_match.py |
| source_router.py | 30 KB | `plan(entries, policy)` → plan rows `{entry, source, format, tier, reason, quota_cost}` |
| rekordbox_sync.py | 32 KB | Rekordbox library sync (SQLCipher4 `master.db`, key via Blowfish-ECB) + `prune_replaced`; live post-download hook, P6 rewire parked |
| signup_window.py + signup_host.py | 19+5 KB | 2-process signup flow: GUI probes webview dep, spawns host (CREATE_NO_WINDOW), polls atomic result file; only `beatport_account_session` cookie enters the jar |
| clean_core.py | 32 KB | Title-cleaning engine, shared with Rekordbox |
| bp_media_probe.py | 4.7 KB | Standalone diagnostic, zero pyw call sites: delivery-door probe (renditions, Range-GET, `/download` X-LINK gate matrix) |
| gen_scyt_match.py | 6 KB | Build tool, zero runtime call sites: AST-extracts the matcher block from the pyw into `scyt_match.py` |
| refresh_syt_titles.py | 4.2 KB | Maintenance CLI, zero runtime call sites: og:title repair of the SC corpus TSV |

Per-module APIs, external touchpoints, test coverage and ranked port
hazards: `facts\engines.md`. Section map, GUI inventory, data flow,
startup, CLI surface and the threading contract:
`facts\pyw-architecture.md`.

## Rust source layout (phase 1: GUI shell + mock plan)

| File | Role |
|---|---|
| src/main.rs | Entry: `--version` / `--help`, config load, 1280x820 viewport (min 1024x640), `run_native` |
| src/config.rs | Config struct, `%APPDATA%\bpdl\config.json` load/save (serde JSON) |
| src/model.rs | Platform / MatchTier / Track / PlanRow data model |
| src/plan.rs | Plan rows + plan-bar chip counts (real builder lands with phase 2) |
| src/routing.rs | Source routing + overflow policy (stub, phase 2) |
| src/library.rs | On-disk library / dup detection (stub, phase 2) |
| src/mock.rs | 8 preview plan rows + detail-strip + log mocks for the viewer |
| src/ui.rs | Palette (dark/light), JetBrains Mono setup, egui style, topbar, rail (9 setting groups), plan table, plan bar, detail strip, log panel |
| src/fonts/ | JetBrains Mono Regular + Bold (SIL OFL) |

Build: `cargo build --release` -> `target\release\bpdl.exe` (~5.8 MB, stripped).

## Decisions (grill round 1, answered 2027-01-01)

- Q1 GUI framework: **egui/eframe** - Rust GUI library the whole app is
  written in (explained to the user; confirmation pending).
- Q2 First milestone: **(a) read-only plan viewer** over real
  `bp-plan-last.json` + Beatport search, no downloads wired.
- Q3: **Redesign** - same data model + plan semantics (bands, tier,
  quota, red cleansed text, ask underline), new visual identity;
  design tokens in grill round 2.
- Q4: **Shared state files for now** (plan, tokens, cache, config,
  `C:\Music`), same schemas, no migration. Later: bpdl gets its own
  config/settings, tokens may split off too.
- Q5: **yt-dlp via CLI** + ffmpeg from the original's `ffmpeg\` via
  config path (explained: "bundling later" = distribution beyond this
  machine; confirmation pending).
- Q6: **Windows-only for now**; Linux possible later (egui/winit ride
  cross-platform anyway).
- Q7: **Own repo** - local `git init` done (commit `8215388`); its own
  GitHub repo, not the workspace repo. `gh` CLI not installed - user
  creates the empty repo (or provides a token), then `remote add` +
  push. Crate/binary name `bpdl`.

## Grill round 2 (asked + answered 2027-01-01; Q10 pending preview)

- Q8 Identity: **BP/SC/YT badge colors stay** (green/orange/red) plus
  the semantics (red cut text, amber ask/weak, tier colors); **dark
  default + light mode as a setting**; the rest of the palette is
  rework-at-discretion if the design pass can make it better.
- Q9 Type: delegated -> **Segoe UI + Consolas numerals** (system
  fonts, zero bundle).
- Q10 Layout: preview of (b) - hero plan table + collapsible left rail
  + bottom log strip - requested; delivered as
  `design\layout-b-preview.html` (row 1 = real plan data, rows 2-8
  synthetic fillers); answer pending.
- Q11 Port order: delegated -> **config+schema -> viewer shell over
  real bp-plan-last.json -> Beatport search -> plan generation** last.
- Q12 Tests: delegated -> **golden-file differential vs pyw outputs +
  unit tests**; live side-by-side returns as 1.0 acceptance testing.
- Q5+Q13 merged (tools): **resolve yt-dlp + ffmpeg on the PC -> use
  them + update-check on every start** (same checks as the current
  app: pip yt-dlp, BtbN ffmpeg); if not present -> install/bundle.
  No forced copy when they resolve.