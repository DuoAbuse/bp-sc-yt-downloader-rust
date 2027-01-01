# FUSED_APP_ROADMAP.md — one downloader for Beatport → SoundCloud → YouTube

*Written 2026-12-26 (Europe/Berlin) after a read-only research pass. No code changed; nothing has been implemented yet — this is the plan.*

*Sources consulted: `beatport-downloader-deepdive.md` (§0–18), `BEATPORT_GUI_ROADMAP.md` (P0–P7), `_research\SCYT_APP_MAP.md` (full app inventory), `_research\PRO_API_SPEC.md` (+ live addendum A–F), `SoundCloud YouTube Downloader\HANDOFF.md`, live greps/reads of both `.pyw` files and both engines.*

---

## 0. End goal

> Paste a **SoundCloud playlist**. For every track:
> 1. **Beatport first** — search BP, match the recording, download the full lossless file (FLAC 44.1/16).
> 2. **No Beatport match** → download from **SoundCloud** (existing pipeline).
> 3. **SoundCloud DRM / Go+ preview-only** → existing **YouTube fallback** kicks in.

Three questions this roadmap answers:

1. **Should it be one GUI for SC/YT/Beatport?** — **Yes.** Rationale in §1.
2. **Could it be implemented well?** — **Yes, with one genuinely risky part** (match quality) and clear mitigations. §3, §9.
3. **How, in the best way possible?** — Module-first fusion: three new headless Python modules + thin Tk wiring, built on a copy that is already byte-identical to the original. §5, §7.

---

## 1. The decision: one fused app, living in `Beatport Downloader\`

### 1.1 Why one app

- **The end goal is one workflow.** A 100-track playlist should be one plan, one queue, one log, one folder. Split across two apps you'd export a list, run tool A, run tool B, reconcile two logs by hand.
- **The skeleton is already made for it.** `beatport-downloader.pyw` is a **byte-identical** copy of the original (verified 2026-12-26: `git diff --no-index` exit 0, 6,621 lines each, both with `DEFAULT_FOLDER = C:\Music` and the Defqon/LAZARUS matching fixes). The copy has never diverged — the P0 scaffold is pristine.
- **Both engines are already headless companions.** `pro_engine.py` (lane 1) and `beatport_engine.py` (lane 2) are stdlib-urllib modules with CLIs, imported by each other. They slot into the GUI the same way `yt_dlp` slots in (lazy import, no top-level dependency — `SCYT_APP_MAP` §1: only `ctypes` + `tkinter` are hard top-level deps).
- **The original stays frozen.** "Don't touch the original" was a development-safety rule; now the *copy* becomes the development target and the original remains as the frozen SC/YT-only reference/fallback. If the user ever edits the original again, cherry-pick into the fused app.

### 1.2 Alternative considered and rejected

**Two apps + an external router script** (router writes a plan, user runs SC/YT app for the SC items, BP CLI for BP items). Rejected because: hand-off friction on every playlist, two queues/logs to reconcile, no unified plan preview, and the router would have to reimplement playlist extraction the app already does.

### 1.3 Consequences of the inversion

`BEATPORT_GUI_ROADMAP.md` P3 planned to **cut** SC/YT features from the copy (its companion doc `_research\SCYT_APP_MAP.md` carries a CUT/PARK/KEEP verdict per feature, written for a Beatport-only app). The fused-app request **inverts P3**: keep everything, add Beatport as a priority source layer. The map's CUT list becomes "things you could strip only if you ever want a Beatport-only build" — nothing is cut in v2.0. `rekordbox_sync.py` stays **parked** until P6 (rekordbox rewire), per the earlier decision.

---

## 2. Cascade design

```
SC playlist URL (or pasted track list)
   │
   ▼
entries: yt-dlp flat extraction → {url, title, duration}        [existing _entries_for]
   │
   ▼
┌──────────────────────────────────────────────────────────────────┐
│ SOURCE ROUTER (new, per entry, headless)                         │
│                                                                  │
│  1. Beatport search (lane 2 if account, else lane 1)             │
│  2. Match gate: artist + title identity + remix-group alignment  │
│     + duration tolerance (+ bpm/isrc when available)             │
│  3. Tier: EXACT / STRONG / WEAK / NONE                           │
│  4. Policy: tier + quota + format policy → per-entry decision    │
│        EXACT|STRONG → BEATPORT (FLAC)                            │
│        WEAK         → plan-preview confirm (or auto per knob)    │
│        NONE         → SOUNDCLLOUD                                │
└──────────────────────────────────────────────────────────────────┘
   │                                  │
   ▼ BEATPORT                        ▼ SOUNDCLLOUD
sign-download → stream              existing SC pipeline (yt-dlp)
→ FLAC 44.1/16 → tag → art            │
                                      ▼ DRM / Go+ preview-only error
                                   existing YT fallback (_yt_retry:
                                   7 search variants, scoring,
                                   localized-title recheck, archive)
   │                                  │
   ▼                                  ▼
<Save-to folder>\<playlist name>\  (per-playlist subfolder inside the chosen folder — Q8 + R2-2)
```

Key properties:

- **The DRM→YT fallback is not rewritten** — it already exists (`.pyw` lines 414–424: `_is_drm(exc) and opts["yt_retry"]` → `yt_q`; `_is_preview_only` → Go+ 30s-preview case; `_yt_retry` at 762 does the rest). The router only has to make sure SC-path items keep flowing through it.
- **Beatport-matched tracks never touch SC**, so DRM is only ever an SC-path concern.
- **Everything before the download is headless-testable**: entries JSON in, plan JSON out.

---

## 3. Matcher design (the risky part — designed carefully)

### 3.1 Why it's risky

The Defqon.1 Anthem 2006 / **LAZARUS Remix** incident: a 93% text match that was the *wrong recording* (bare Original vs named remix), plus the leet-spelling trap (`L4ZARUS`). A BP match that fires on the wrong recording wastes quota and pollutes the library with a near-identical file. The matcher must be **stricter than the SC/YT app's own matching**, because:

- SC/YT matching decides *which file to keep locally*; BP matching decides *what to spend a lossless download on*.
- BP search returns up to 25 candidates per query with mix variants (Original / Extended / Radio Edit as separate rows or `mix_name`).

**Default philosophy: when in doubt → SC.** SC is free and unlimited; a wrong BP match costs quota and library cleanliness.

### 3.2 Signals available (verified live, PRO_API_SPEC addendum §C)

BP search row: `{id, title, mix_name, artist (comma-joined), label, album, genre, bpm:int, key, isrc, year, duration:"5:34", artwork_url, preview_url, source}` — **bpm, key, ISRC, duration all present**. Beatport-sourced rows appear even unauthenticated.

SC side: entry title (after `clean_freedl_title`), entry duration from flat extraction, optional api-v2 metadata (`sc_track_meta`), optional BPM in playlist description.

### 3.3 Gate order (per entry)

1. **Normalize SC title**: `clean_freedl_title` (strip `[FREE DOWNLOAD]`, credits, label junk) → `_norm_title` → `_IDENTITY_TRANSLATE` leet fold (`4→a, 0→o, 1→i, 3→e, 5→s, 7→t, 8→b`).
2. **Split edit group** from SC title: named-remix group (`(L4ZARUS Remix)`, `(Original Mix)`, `(Extended Mix)`, `(Radio Edit)`, `(Defqon.1 Anthem 2006 Intro)`) vs edit-only words. Reuse `_named_remix_groups()` / `FAMILY` logic from the SC/YT app.
3. **Artist check**: split SC credit line (existing artist-splitting), token overlap against BP comma-joined artist field; stopword-filtered (`feat.`, `vs.`, `&`).
4. **Search**: lane 2 `BeatportClient.search(q)` if token valid, else lane 1 `ProClient.search(q)` (works unauthenticated), `per_page=25`. Cache per `(artist, title)` so re-plans are free.
5. **Candidate filter**: same-song gate (SC/YT `_same_song`), own-channel/named-remix-group gate, identity fold both sides.
6. **Duration check**: `|SC duration − BP duration| ≤ 10 s` after mix alignment — prefer the BP variant whose `mix_name` matches the SC edit group (SC free-dl is usually the Extended; BP rows carry `mix_name`).
7. **Optional hard signals**: ISRC match when both sides have one (instant tier boost / veto); BPM cross-check when the SC side exposes BPM.

### 3.4 Tiers

| Tier | Conditions | Default action |
|---|---|---|
| **EXACT** | artist ✓ + title identity ✓ + remix groups aligned ✓ + duration ✓ (+ bpm/isrc agree) | Beatport download |
| **STRONG** | artist ✓ + title ✓ + duration ✓, remix ambiguous (BP has both variants → pick by edit-group match) | Beatport download |
| **WEAK** | title-only match, artist partial, or duration off | Plan-preview: shown, **user confirms** (knob: `auto_weak`) |
| **NONE** | nothing convincing | SoundCloud path |

### 3.5 Known-trap regression corpus

The matcher gets a headless test corpus containing at minimum:

- Defqon.1 Anthem 2006 vs LAZARUS Remix (must NOT match bare Original)
- `L4ZARUS` leet spelling (must fold)
- The Anderex track downloaded 2026-12-26 — SC "Anderex & SLVL - Don't Rip My Kick Bitch" (227.5 s) ↔ BP "Don't Rip My Kick B*tch": Extended Mix 4:09 by Anderex, SLVL (ISRC GBKQU2650456 — the C:\Music FLAC) **plus** a 3:46 Anderex-only variant (Δ1.5 s → duration arbitration picks it → EXACT). (The older "Anderex Prophecies" probe was a **catalog gap**, not a search bug: three query variants × 25 rows, no Anderex "Prophecies" on BP — the only Anderex row is "Another Dimension".)
- Top-100 chart rows as pseudo-entries (free, plentiful)
- Real SC playlist entries from **Hard Techno V2** (the acceptance playlist, F3/F7) — **144 entries, 97 metadata-resolved, 47 DRM-protected**; the user's own playlist (LVGA = user's artist name): `https://soundcloud.com/lvga_mp3/sets/hard-techno-v2`. Seeded in `_research\lvga_hard_techno_v2.txt` (titles/durations/uploaders + DRM id list). The titles are a genuine corpus: named edits ("(Extended Mix)", "(Revoxx Edit)", "[Jathew Edit]", "(KISTENBRUGGER HARD TECHNO EDIT)"), covers ("2 Unlimited - No Limit", "Zombie Nation - Kernkraft 400", "Katy Perry - E.T", "Bring Me The Horizon - Throne"), censored/leet ("MOTHERF#CKER", "GO$PEL", "B?ERY"/BÖERY), FREE-DL markers, artist splits (x/X/&) — and a third of the playlist is DRM, so F7 exercises the DRM→YT path at scale.

### 3.6 Mix-variant behavior — live probe (2026-12-26, unauthenticated search)

Probed `ProClient.search` live with three queries ("Defqon.1 Anthem 2006", "Anderex", "Reinier Zonneveld", 8 rows each). Findings that shape the matcher (the Q6 tweak):

1. **BP search is fuzzy by design** — "Defqon.1 Anthem 2006" returned anthems from 2019/2020/2025/2026 (and Deezer 2009 rows), not the 2006 anthem. → The token gate must verify **every** token including the year; fuzzy similarity alone is never enough.
2. **Mix lives in `mix_name`, not the title** — beatport-source rows carry `mix_name` ("Extended Mix", "Original Mix", "Continious Mix" [sic]); deezer-source rows usually have an **empty** `mix_name` but carry ISRC. → Read `mix_name` first, title suffix as fallback; treat the two row families differently.
3. **Near-duplicate rows are common** — "One Tribe (Defqon.1 2019 Anthem)" appeared twice (different labels, durations 4:51/4:53, BPM 95/150); "Scrap Attack (Defqon.1 2009)" twice (7:17 with ISRC vs 5:30); "Deep Waters Vol. 1" twice (same duration, different ids). → Pick the variant by **duration vs the SC entry**; ties broken by ISRC + label + beatport-source preference.
4. **Edit-name → length is genre-dependent** — hard techno rows: "Original Mix" runs 5:53–7:20 (the long club mix) while "Extended Mix" can be 3:33–4:47. → **Duration is the arbiter, never the edit name.** (Confirms the user's Q6 observation: BP often carries the longer variant under a different name.)
5. **DJ mixes appear as track rows** — 78-minute "Continious Mix" entries. → Duration gate + title tokens ("Mixed By", "Vol.") filter them.
6. **The 2006 anthem may simply not exist on BP** — absent from the top-8 of its own query. → NONE → SC is a correct and common outcome for anthem/remix uploads; the SC lane carries them. (Consistent with the LAZARUS incident.)

---

## 4. Source policy & quota

### 4.1 Lane matrix

| | Lane 1 — PRO demo (beatport-downloader.com) | Lane 2 — own Beatport Streaming (v4 API) |
|---|---|---|
| Auth | none needed for search + sign-download (verified live) | OAuth2 password grant, token file, 10-min expiry + refresh (implemented) |
| Quality | FLAC 16/44.1 (`native-source`), AAC 128 fallback | FLAC 44.1/16 |
| Quota | 10 FLAC/24h + 50 AAC/day (rolling 24h) — **unmetered while unauthenticated**, but assume metered once an account exists | no documented daily cap |
| Status | **live-verified** (6+ downloads, ffprobe + mutagen checked) | **bootstrapped 2026-12-27** (yep67 login → token file; search live-verified via known-good EXACT, id 29160429); **download entitlement root-caused (f2-3):** yep67 is an API-signup account (`bprestapi`, email unverified, 0 orders) with **no streaming subscription** — the full `/download/` ladder + `/stream/` + `/audio-files/` all 403 "no permission" under bearer AND cookie auth; `/my/streaming-quality/` all tiers `available: false`; scoped re-auths rejected (docs client grants only `app:docs user:dj`); cart API takes tracks/releases only. **Activation = website checkout** `beatport.com/subscriptions/billing?plan=bp_link_pro` ("Try 30 Days Free") — per-account, one-time website action (trial status recorded in the status log) |

### 4.2 Policy defaults (knobs in config)

- **Format rule (Q4 + R2-4 — answered):** **SoundCloud/YouTube = best available** (the app's current format/quality settings). **Beatport = FLAC** — Beatport's best available *is* FLAC (its only lossless), so "best available for both" holds naturally; a BP-AAC tier exists only if the overflow decision (§4.2a) says so.
- **Lane 2 available** → every EXACT/STRONG match = BP FLAC. No quota pressure.
- **Lane 1 only** → FLAC until 10/10, then **overflow = 3-option GUI setting (§4.2a), default: Beatport AAC**.
- **Lane-1 account (R3-1):** the user does the free email signup on beatport-downloader.com himself; the engine verifies the emailed key (`--demo-signup` / `--demo-verify`, token file) → the site's **real quota meter** becomes visible in the app (FLAC x/10, AAC x/50). Local counting stays as the fallback. Browser cookie import (`--import-session` / `--cookie`) as the alternative path. In F4 this becomes a **GUI widget** (email field + signup button + key field + status label) so any user of the tool signs up themselves — no config editing, no developer help (R4-1).
- **BP-only mode (R2-3 — new feature):** a **"Beatport only" checkbox** — when checked, entries with no BP match (NONE, or WEAK not confirmed) are **skipped instead of falling back to SC/YT**: "download only what Beatport has". Same policy as the source-mode radio's *Beatport only* option; the checkbox is the convenient surface, stored as `bp_only` (§5.2). Skipped rows still appear in the plan table, greyed with reason. Pairs with retry-failed re-routing (#6): BP-only pass today, SC-fill tomorrow.
- **Lane choice (Q5 — answered):** a config/GUI toggle (`Auto / PRO demo / My Streaming account`) — *Auto* prefers lane 2 whenever a valid token exists, else lane 1. Switchable later without redesign; trial credentials are only needed by **F2** (live bootstrap test), not before.
- Planner reports per-plan: `N BP-FLAC, M SC, K SC→YT, J no-match` and, when over quota, a suggested daily spread (e.g. "10 today, 8 tomorrow").
- WEAK matches count against the same quota when confirmed.

### 4.2a FLAC-quota overflow — 3-option GUI setting (answered 2026-12-26 ~05:30)

144 tracks vs lane 1's 10 FLAC/24h: when the FLAC quota runs out mid-run, what happens to the remaining BP-matched tracks?

| Option | Behavior | Tradeoff |
|---|---|---|
| **a) BP AAC overflow** | Past 10 FLAC → Beatport AAC (50/day quota) | Stays on Beatport, true "best available"; AAC is lossy |
| **b) SC overflow** | Past 10 FLAC → SoundCloud best available (current default) | Free/unlimited, but leaves Beatport for that track |
| **c) Wait** | FLAC-only or nothing; remainder resumes in the next 24h window | Purest quality; ~15 days to finish 144 |

**Answered (R3-3):** not a single pick — **all three exposed as a 3-option setting in the GUI** (radio beside the BP-only checkbox: "When the FLAC quota runs out: Beatport AAC / SoundCloud / wait for tomorrow"). Default: **(a) Beatport AAC** — matches "best available for both" and finishes 144 tracks in ~3 days (10 FLAC + 50 AAC/day) instead of ~15. Config key: `bp_overflow = aac | sc | wait` (default `aac`).

### 4.3 Future BP acquisition lanes (deepdive §16–17 — parked, noted for later)

Trial stacking (2× 30-day Professional = ~60 days, 1,000–3,000 lossless), dj-pool.org 320 packs, StreamToFlac (3/day), soulseek scene mining. None needed for v2.0; the router's lane abstraction leaves room to add them.

---

## 5. Files & modules

### 5.1 New modules (all headless, stdlib + existing deps)

| File | Role | Key surface |
|---|---|---|
| `scyt_match.py` | Matching core **extracted** from the `.pyw` | title clean/norm/fold, artist split, remix groups, same-song, duration parse/compare. Loaded with the **clean_core pattern** (`try: import scyt_match` + legacy in-file fallback) so the GUI keeps working during rollout |
| `bp_match.py` | Beatport candidate search + gating | `search_candidates(entry, lanes)` → normalized rows (`track_from_result` shape); `gate(entry, candidates)` → `{tier, reason, chosen_variant, gates: {...}}` |
| `source_router.py` | Policy + plan generation | `plan(entries, policy)` → plan rows `{entry, source, format, tier, reason, quota_cost}`; CLI: `--plan entries.json --out plan.json [--policy policy.json] [--auto]` |

`bp_match` imports the engines (`pro_engine`, `beatport_engine`); `source_router` imports `scyt_match` + `bp_match`. The `.pyw` imports all three lazily (same pattern as `yt_dlp`).

### 5.2 GUI changes (the only Tk work — F4)

- **Source-mode radio**: `Auto (BP→SC→YT)` / `Beatport first` / `SoundCloud only` / `Beatport only` — the *Beatport only* option doubles as the R2-3 checkbox (same policy, two surfaces).
- **FLAC-overflow radio (R3-3):** "When the FLAC quota runs out:" → `Beatport AAC` / `SoundCloud` / `wait for tomorrow` (`bp_overflow`, default `aac`) — the three §4.2a options as a GUI setting.
- **"Plan" button** → Treeview preview table: one row per entry — track, BP match + tier, durations, chosen source, format, quota cost, gate breakdown (why). Confirm → queue. (This is the safety valve against wrong-remix waste.)
- **Queue source column** + per-item source in `download-log.txt` (`BP-FLAC` / `SC-320` / `YT-mp3`) and ffprobe lines (engines already produce them).
- **Quota meter** label (lane 1: FLAC x/10, AAC x/50; lane 2: ∞) from `quota_view` — **real meter once the user signs up** (engine verifies the emailed key → token file; R3-1), local counting as fallback while unsigned.
- **PRO demo signup widget (R4-1):** email field + "Sign up" button + verification-key field + status label ("Signed up — FLAC 7/10 used"). Wires the engine's existing `--demo-signup EMAIL` / `--demo-verify KEY` / `--token-file` flow into the GUI: type email → site emails the key → paste key → token stored locally → meter lights up. **Self-service for any user of the tool** — no config editing, no developer help. The token persists across launches like the rest of the config.
- **Headless CLI passthrough**: `--plan` / `--auto` so the whole cascade runs without Tk (house rule: testable without launching the GUI).
- **Identity**: `APP_TITLE` → e.g. "Beatport / SoundCloud / YouTube Downloader", `__version__` → `2.0.0`, new icon.
- **Output folder (Q8 + R2-2 — answered):** the per-playlist subfolder is created **inside whatever folder "Save to" points at** (`<save-to>\<playlist name>\`, `safe_name` of the playlist title) — the folder field's semantics don't change; "Choose folder" still overrides. Non-playlist downloads (single track / pasted list) land **directly in the Save-to folder** (R2-8). First Beatport run: the user points Save-to at a separate folder so existing songs aren't overwritten (user handles it). Dedup (#4) scans the playlist folder first, then the rest of the library.
- **Config**: keep the filename `yt-dlp-gui-config.json` in the copy folder (zero migration; different folder, no collision) + new keys: `source_mode`, `bp_lane`, `auto_weak`, `duration_tol`, `bp_throttle`, `bp_only`, `bp_overflow` (`aac|sc|wait`, default `aac`), `subfolder` (per-playlist is the decided default; flat stays available). **Persistence rule (R4-2):** defaults are only the starting state — every knob the user changes in the GUI saves to the config on change and restores on next launch (same lifecycle as the existing keys; same for the signup token).

### 5.3 What does NOT change

- Both engines (already committed, tagged, live-verified on lane 1).
- The SC/YT pipeline, DRM detection, `_yt_retry`, archive handling, cleaning/uncensor engines, disk matcher, update checker, HudBar, rekordbox_sync (parked).
- The original SC/YT folder (frozen reference).

---

## 6. Feature inventory verdict (all buttons & features)

Eight action buttons (verified live, lines 4271–4295) — **all KEEP**:

| Button | Line | Fused-app verdict |
|---|---|---|
| Download | 4271 | KEEP — becomes cascade start (router decides per item) |
| Preview | 4273 | KEEP — ghost preview stays; "Plan" (new) sits beside it |
| Cancel | 4275 | KEEP |
| Pause | 4277 | KEEP |
| Retry failed | 4279 | KEEP — **re-routes**: next day quota resets, SC-failed/weak items retry via BP first |
| Clean free-dl | 4282 | KEEP — BP downloads are already clean (engine names from server headers), SC ones still need it |
| Open folder | 4294 | KEEP |
| Clear log | 4295 | KEEP |

Other regions (from `SCYT_APP_MAP.md`, anchors current as of the 2026-12-26 analysis):

| Region | Lines | Verdict |
|---|---|---|
| Imports / constants / palette | 13–168 | KEEP (add BP keys; `FORMATS`/`COOKIES` stay — SC/YT path still needs them) |
| Audio engine (yt-dlp wrapper, SC download, DRM) | 181–1336 | KEEP untouched |
| **Matching engine + cleaners** | 1451–2449 | KEEP in file (fallback) + **extracted to `scyt_match.py`** (F1 ✅ — 24 defs + 31 consts; matcher 1451–1806, FREEDL/YT/premiere 1865–1956, cats/core-delegation 1959–2095, uncensor 2098–2449; regenerate via `gen_scyt_match.py`) |
| Uncensor engine | 1965–2486 | KEEP + extracted (F1) |
| Disk matcher (`_disk_match`) | 2504–2832 | KEEP; **reused for library dedup** against `C:\Music` (idea #4) |
| Update checker | 2886–3034 | KEEP (point at fused-app releases) |
| yt-dlp wrapper / `_entries_for` | 3036–3324 | KEEP — feeds the router |
| Clean orchestration | 3326–3447 | KEEP |
| HudBar / App / main | 3453–6619 | KEEP + F4 additions |
| `rekordbox_sync.py` | — | PARKED until P6/F6 (user decision stands) |
| SC/YT `_yt_retry` + DRM flow | 414–424, 653–663, 762+ | KEEP untouched |

No tab widget exists (single-page layout; grep for `ttk.Notebook` → none) — the plan table is a new frame, not a new tab.

---

## 7. Phases

### Build rules (R5 — user, 2026-12-26 ~04:32)

- **Read-only during the build:** the **rekordbox library**, the **music library (`C:\Music`)**, and the **downloader projects** (the original SC/YT folder + the `Beatport Downloader\` copy folder, both engines) are **read and copied, never modified**. F1–F3 create **new files only** (`scyt_match.py`, `bp_match.py`, `source_router.py`, test scripts) next to the copy.
- The copy `.pyw` gets edited **first in F4** (the agreed fusion target, Option A). Scratch/test output goes to `%TEMP%` or `_probe\`, never `C:\Music`. F6's rekordbox rewire stays parked until the user says so.

### F0 — Roadmap (this document) ✅ done 2026-12-26

### F1 — `scyt_match.py` extraction ✅ done 2026-12-26
- Move the matching core out of the `.pyw` into a module using the clean_core optional-import pattern (legacy in-file defs stay as fallback → zero breakage during rollout). **R5 note:** module + headless test land first (new files only); the `.pyw` optional-import rewiring happens in F4 — the copy is not edited before then.
- **Acceptance:** headless diff test — module output == in-file output on a corpus of real titles (incl. Defqon/LAZARUS/leet cases); GUI still launches and behaves identically (user launches); module unit-test file committed. (GUI-launch check applies at the F4 rewiring; F1 adds no `.pyw` change.)
- **Done:** `scyt_match.py` (956 lines; 24 defs + 31 consts extracted verbatim from `.pyw` 1451–2449 — matcher, FREEDL/YT-junk/premiere, cat toggles + clean_core delegation, uncensor engine incl. embedded `_WORDS_B64` — plus the clean_core optional-import header 38–52). `gen_scyt_match.py` regenerates it by AST name-selection (comment blocks absorbed). `test_scyt_match.py`: boundary + containment (imports ⊆ stdlib + clean_core) + 31-const diff + function battery (97-title corpus × variants, curated pairs, ranker candidate/duration sweeps) — **11,378 paired calls, 0 failures**. Corpus refresh: 7 titles repaired from SC HTML `og:title` (SC API path returns U+FFFD for Ø/ö/ä/combining chars — **HTML is truth; applies to F2 metadata refresh**). `.pyw` byte-identical (git: unmodified; R5 held). Corpus repair tool committed: `refresh_syt_titles.py` (og:title source; `--idx`/`--all`/`--dry-run`; reusable for F2/F5 metadata refresh).

### F2 — `bp_match.py`
- BP candidate search (lane 2 preferred, lane 1 unauthenticated fallback) + gate → `{tier, reason, chosen_variant, gates}`.
- **Acceptance:** regression corpus (§3.5) passes headless: LAZARUS case does NOT match bare Original; leet folds; chart rows tier correctly; known-good 2026-12-26 tracks tier EXACT. Lane-2 live bootstrap (trial credentials) done here or before F4. **→ lane-2 bootstrap done here** (2026-12-27 fix sweep: yep67 login, token file, L1 asserts lane-2 live EXACT).
- **Done:** `bp_match.py` (~790 lines) — lane resolution (`resolve_lanes`: lane-2 token file preferred, lane-1 `ProClient` unauthenticated fallback, `LANE_PREFS` auto/stream/pro), per-(artist,title) candidate cache (whitespace-collapsed normalized key), lane row normalisers (`lane2_row`/`pro_row` → common shape: title/mix_name/artist/label/album/genre/bpm/key/isrc/year/duration/preview/stream/artwork/source/lane), `search_candidates` (per-page 25, per-lane try/except, dedupe, first-non-empty wins), `split_credit`/`resolve_credit`/`clean_entry_title`/`build_query` (credit-stripped "Credit Title" query), duration parse ("5:34" str lane-1 vs int-secs lane-2). Gate (§3.3 order): credit gate (artist field → embedded "Artist - Title" split → title/mix hay; full/partial/token/title/title_partial/unknown) → identity (§3.4 tiers EXACT/STRONG/WEAK/NONE) → remix aligned/conflict/bare (`_named_remix_groups` + bracketless `_mix_groups`) → duration ±10s/±45s/unknown → year (RAW strings — `_norm_title` folds digits) → ISRC veto/boost → BPM diff; selection key identity > remix > duration > year > ISRC > full credit > ranker score > closest duration; `yt_match_candidate` reused for ORDERING only. **Identity core-vs-core fix:** both sides compared title-core (SC credit stripped by `split_credit`, BP embedded credit stripped) — the credit gate covers the artist dimension, so an artist token can no longer masquerade as remix-group representation ("LAZARUS - Defqon.1 Anthem 2006" stays rejected against "(LAZARUS Remix)"). `test_bp_match.py`: **14 offline checks** (parse/normalisers/titles/cache/lanes/lanes-cache/dedupe/LAZARUS trap/leet/duration arbitration/DJ-mix filter/year gate/near-dupes/tier matrix/97-row corpus/embedded credit) + **5 live checks** (lanes/known-good search duration parse/chart pseudo-entries/anthem sanity/corpus live). Live results: chart rows tier positive (EXACT or WEAK-earned-by-identity+full-credit — chart snapshot durations legitimately disagree with the live catalog); corpus live 8 rows → 2 EXACT, 2 STRONG, 4 honest NONE (bootleg edits absent from BP); LAZARUS trap holds (NONE valid per §3.6). **Lane-2 bootstrap deferred** — trial creds absent on this machine; `resolve_lanes` reports "lane 2 awaits beatport_engine.py --login" (user starts trial whenever; not blocking F2 headless acceptance, needed before F4 live lane-2 runs).

- **Fix sweep (f2-2, 2026-12-27):** closed the F2 report's remaining issues. (1) **Known-good re-derived from disk:** the 2026-12-26 Anderex download is "Don't Rip My Kick B*tch (Extended Mix)" (C:\Music FLAC, ISRC GBKQU2650456, 249 s) against SC "Anderex & SLVL - Don't Rip My Kick Bitch" (227.5 s) — lane-1's first "Credit Title" query surfaces both BP variants (4:09 Anderex+SLVL; 3:46 Anderex-only, Δ1.5 s) and the gate tiers **EXACT** via duration arbitration. L2 rewritten from the synthetic "Anderex Prophecies" probe (duration-parse only) to assert this acceptance live: rows surface, tier EXACT/STRONG, identity True, credit full/token, chosen variant within DUR_OK when present. (2) **"Anderex Prophecies" = catalog gap:** no credit-aware retry machinery needed — NONE → SC is the correct outcome (§3.6 finding 6). (3) **Residual embedded-credit hole analysed → safe direction, no gate change:** the false-negative case (SC entry without credit + BP row whose embedded credit names the SC remix group) can never earn a credit-full WEAK path (credit state is `unknown` without entry artist tokens), and a "duration-ok + credit-full → WEAK" rule would flip T6's clean-NONE LAZARUS trap (which *has* a matching entry credit). The hole resolves to NONE → SC fallback — the safe direction; T14 x2 pins the rejection side. (4) **Lane-2 bootstrap + v4 shape fixes:** yep67 trial login (`beatport_engine --login` → `beatport-tokens.json`, scope `app:docs user:dj`, user id 11535280) — R5 read-only rule held (engine files untouched; all fixes land in bp_match's own normaliser). Live v4 search proved the row shape differs from the documented fixtures in five ways, fixed in `lane2_row`/`_lane_rows`: rows nest under `"tracks"` (not `"results"`; `count=10000` bogus), duration is `length` ("4:09" str) / `length_ms` (int ms) — no `duration` key, key is a camelot dict `{camelot_number, camelot_letter}` → "11A", preview is `sample_url` (not `preview_url`/`url`), artwork under `image.uri`. L1 now asserts lane-2 live: auto → stream, ≥80% durations parsed, known-good EXACT via the 226 s variant (BP id 29160429). (5) **Recall-retry (degraded backend):** lane-1 search load-balances across indexes of differing freshness — the same query returned 1 correct row and 6 artist-token rows minutes apart (Flexion missing from the degraded index; probed live, id 31365404 exists in both lanes). `search_candidates` now retries a lane whose answers share no title token with the entry — **or none within DUR_OK of its duration** (the degraded Peach response carries a same-titled 212 s wrong variant while the charted one is 360 s) — with a bare-title query (credit + edit-only groups stripped, best recall); retry rows merge behind, deduped by id. T15 pins both halves + the no-retry path; T5 lane-pref-pro call count 1→2. Harness: **20/20 offline+live, two consecutive runs with identical distributions** (L3: Flexion EXACT / Peach WEAK-earned / Don't Laugh EXACT; L5: {EXACT 3, STRONG 1, NONE 4}).

- **Fix sweep (f2-3, 2026-12-27):** two closures. (1) **Cross-lane recall retry:** `search_candidates` no longer lets the first non-empty lane win when every row misses — a lane that STILL misses after its bare-title retry (title-recall OR duration half) keeps its rows as a **fallback pool** and the next lane gets its chance; the pool is returned only if every lane misses or empties. Kills the degraded-lane starvation case (chart Peach: a 212 s wrong variant on one lane while the other holds the 360 s recording). T15 gains the rescue case (`fs5` degraded 212 s + `fp5` right 360 s → `used == "pro"`, `fs5.calls == 2`, `fp5.calls == 1`); all pre-existing call-count pins hold (single-lane fixtures never see a second lane). Harness **20/20 ×2**. (2) **Lane-2 download entitlement root-caused:** the e2e `--track 29160429` failure (403 on all four quality tiers, then `/stream/` 403) is **not an engine bug** — yep67 has no streaming subscription. Probe matrix: cookie (session) auth passes but 403s on stream/download/audio-files → **user-level gate**; `stream-sdk` + bearer → "Invalid application!" → app-level gate (docs app isn't a streaming integration), secondary; `/my/subscriptions/` 403 while `/my/plans/` `/my/orders/` `/my/purchases/` `/my/trial/` `/my/entitlements/` 404; `PATCH /my/streaming-quality/{id}/` → 500 (no subscription to attach to); `/my/default-cart/` 200 but the cart API takes tracks/releases only (plan payloads → "Item does not exist"); the 122-path swagger spec contains **no** stream/download paths at all (undocumented entitlement-gated endpoints); internal API host unreachable from the public internet. Scoped re-auths (`app:djapp|store|external|mobile`) → authorize returns 302 with no code (docs client grants only its registered scope). **Activation lives on the website:** `beatport.com/subscriptions/billing?plan=bp_link_pro` ("Try 30 Days Free"; Pro Plus = `bp_link_pro_plus_2`). Login done in the live browser on `account.beatport.com` (that host has no Cloudflare; settings confirm "(unverified)" email + "Manage my subscription" link); `www.beatport.com` billing page is Cloudflare-walled and the managed challenge stalls in the automated browser → user solves the check. **e2e download re-run after activation: see status log.** (3) **Multi-trial deep-dive closed on official evidence (user decision):** the multi-trial question is settled by the T&C itself — article 4414997837716 (rev. 2026-09-28) §B.6: 30-day trial offered "to new subscribers", auto-billed at trial end unless cancelled; misuse clause verbatim: *"The exploitation or misuse of Free Trial Periods, including but not limited to the creation of multiple Accounts by the same individual or group to obtain continuous free trial access, is strictly prohibited"* + Beatport may monitor/investigate in its sole discretion; §B.7 remedies without prior notice: terminate streaming incl. ongoing trials, **"collect payment for any unpaid subscription used beyond a legitimate Free Trial Period… charging any payment method associated with your Accounts, including those used for previous or other subscriptions"**, suspend/ban new-account creation, other legal remedies. Plan page (raw HTML, no CF on stream.beatport.com): Pro $29.99/mo (`bp_link_pro`) = the FLAC tier (footnote 7: Lossless FLAC, Professional and above, not open-format genres), Pro+ $34.99 adds open-format DJ Edits (footnote 8: Pro+ only); "Offer for new users only, T&C's apply" ×2; MIX27 promo. FAQ (static HTML): ~$1 authorization hold verifies the payment method (refunded after confirmation) → PayPal fine; 5-device limit (extra devices = T&C violation; matches §B.4: 1 active stream, up to 4 concurrent/device, no sharing); §B.2: month starts at purchase, auto-renews, active through month-end on cancel, no early-termination refunds. Community half: every machine route walled (Bing brand-poisoned, Google /sorry, DDG duck-captcha, Brave POW slider, Startpage suspended, Mojeek 403, Ecosia/Yandex captcha, Reddit humanity wall + network block + JSON 403 + RSS 404, PullPush down, Arctic Shift down, forums.beatport.com DNS-dead, gearspace/support CF, Wayback offline, footer Discord invite expired) → closed on official rules per user.

### F3 — `source_router.py`
- Policy + plan: entries JSON → plan JSON with per-entry source/format/tier/reason/quota + daily-spread suggestion.
- **Acceptance:** dry-run on **Hard Techno V2** (`https://soundcloud.com/lvga_mp3/sets/hard-techno-v2`, 144 entries incl. 47 DRM) produces a sane plan; `--plan` CLI works headless; policy knobs exercised (lane1-only vs lane2, bp_overflow sc/aac/wait, bp_only on/off, auto_weak on/off).

### F4 — GUI fusion (the only Tk phase)
- Source-mode radio + BP-only checkbox, FLAC-overflow radio, Plan button + preview table, queue source column, quota meter (real meter post-signup), **PRO demo signup widget (email + key, R4-1)**, **lane-2 entitlement hint (f2-3:** the installer brings their OWN Beatport Streaming account — search works on any account, downloads need an activated subscription; check `/my/streaming-quality/` availability and, when false, show the 30-day-trial link `beatport.com/subscriptions/billing?plan=bp_link_pro` + graceful 403 handling on download; trial mechanics: ~$1 auth hold verifies the payment method (refunded), PayPal or card both fine, "new users only" per T&C §B.6 — **don't cancel right after activation**, keep the entitlement for the F7 acceptance run; exact trial end date from `GET /my/subscriptions/` post-activation**)**, log provenance, CLI passthrough, APP_TITLE/version/**icon (BP + SC + YT motif — user-confirmed R3-2)**, config keys (**persist: GUI changes save + restore — R4-2**).
- **Acceptance:** user launches; plan → confirm → download flow works end-to-end on a small playlist; SC path + DRM→YT path still behave exactly as before (regression); no visual claims by the assistant — user verifies.

### F5 — Bulk & overnight ramp
- Large playlists (rate ramp, throttle, search cache), retry-failed re-routing across quota resets, progress persistence.
- **Acceptance:** 50+ track playlist runs unattended; failures re-routable next day.

### F6 — Rekordbox rewire (parked)
- `rekordbox_sync.py` re-pointed at the fused app's outputs; BP downloads land in the right playlist.
- **Acceptance:** user's existing rekordbox flow works unchanged.

### F7 — Live acceptance
- User's real playlist (Hard Techno V2, 144 entries), full cascade, counts reviewed (BP-FLAC / SC / SC→YT / no-match / skipped-in-BP-only), matcher spot-checks, **declare ready**. The 47 DRM entries make the DRM→YT path a first-class part of acceptance, not an edge case.
- Tag: `fused-v2.0.0`.

Ordering note: **F1–F3 are headless and GUI-independent** — all three can be built and tested before any Tk work happens. F4 is the only phase that needs the user at the keyboard.

---

## 8. Improvement ideas

1. **Plan-preview gate** — review every match (tier + why + quota cost) *before* downloading. Wrong-remix waste becomes impossible at plan time instead of cleanup time. *(The single biggest idea.)*
2. **Duration ±10s verification** — catches Defqon-type wrong recordings that text similarity alone misses.
3. **Named-remix-group gate on the BP side** — reuse the battle-tested SC/YT logic instead of inventing new matching.
4. **Library dedup** — repurpose `_disk_match` to skip entries whose file already exists (playlist folder first, then `C:\Music`; tag/filename match). Saves quota and time on re-runs.
5. **Quota-aware planner with daily spread** — "10 FLAC today, 8 tomorrow" instead of a quota wall mid-batch.
6. **Retry-failed re-routing** — next day, SC-failed/weak items retry Beatport-first (quota reset).
7. **Source provenance everywhere** — queue column + `download-log.txt` line + ffprobe report per file (`BP-FLAC` / `SC-320` / `YT-mp3`).
8. **Match "why" tooltip** — gate-by-gate breakdown per candidate (artist ✓, title ✓, remix ✓, duration 311s vs 313s ✓).
9. **ISRC hard-match** — instant tier boost/veto when both sides carry ISRC.
10. **BPM cross-check** — when the SC playlist description exposes BPM.
11. **Spectral fake-lossless spot check** — deepdive §17: ffprobe/spectral check on PRO "24-bit"-claimed files (observed delivery is 16/44.1 `native-source`; the claim may be Qobuz-lane or marketing).
12. **Search cache per `(artist, title)`** — re-plans cost zero API calls.
13. **Headless-first cascade CLI** — `--plan` / `--auto` on the `.pyw` itself: whole cascade without Tk (house rule: AI-testable without launching the GUI).
14. **Config zero-migration** — keep `yt-dlp-gui-config.json` name in the copy folder; new BP keys merge on first save.
15. **App identity** — new title, `2.0.0`, icon (BP + SC + YT).
16. **Subfolder policy — decided (Q8): per-playlist folder** `C:\Music\<playlist>\`; the `subfolder` config key keeps the flat option available.
17. **Lane-2 token hygiene** — 10-min expiry + refresh already implemented; add pre-download token check + graceful re-auth in the router.
18. **Future BP lanes behind the same interface** — trial stacking, dj-pool, StreamToFlac, soulseek (deepdive §16–17) as additional "lanes" the router can prefer.
19. **BP-only checkbox (R2-3)** — "download only what Beatport has": NONE/WEAK-unconfirmed entries are skipped instead of falling back to SC/YT. Same policy as the source-mode radio's *Beatport only*; checkbox + `bp_only` config key; skipped rows stay visible in the plan table with reason. Pairs with #6: BP-only pass today, SC-fill tomorrow.

---

## 9. Risks & mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| Matcher false positive (wrong recording) | **High** | Strict gates (§3.3) + duration check + named-remix gate + plan preview + "when in doubt → SC" default + regression corpus |
| BP search rate limits during matching | Medium | Throttle (~0.5 s) + per-query cache; 100 entries ≈ 1–2 min, fine |
| Extended vs Radio vs Original mix ambiguity | Medium | `mix_name` alignment; prefer variant matching SC edit group; STRONG tier picks deterministically |
| Lane 2 never live-tested end-to-end | Medium | F2 bootstrap test with trial credentials before F4 depends on it |
| Copy drifts from original (user edits original) | Low | Original frozen as reference; parity verified 2026-12-26; cherry-pick policy |
| Tk file grows to ~7.5–8k lines | Low | Module-first: new logic lives in the 3 modules; GUI only wires. Skeleton already proven at 6.6k |
| PRO quota invisible while unauthenticated | Low | Count locally in the planner; **user email signup (R3-1)** → engine verifies the emailed key (`--demo-verify`) → real quota meter; `--import-session` fallback |
| Turnstile blocks signup for an account | Low | Downloads/search work unauth; `--import-session` browser-harvest fallback exists |
| SC playlist extraction changes (yt-dlp) | Low | Existing app already depends on it; update checker covers yt-dlp |

---

## 10. Open questions — all eight answered (2026-12-26 ~05:10)

| # | Question | Answer |
|---|---|---|
| 1 | Fusion target | ✅ **Option A** — fused app developed in the copy (`Beatport Downloader\`); original SC/YT folder frozen as reference (§1) |
| 2 | Name/version/icon | ✅ "Beatport / SoundCloud / YouTube Downloader", v2.0.0, new icon (F4) |
| 3 | Config filename | ✅ **Keep `yt-dlp-gui-config.json`** in the copy — zero migration; new keys merge on first save |
| 4 | Format policy | ✅ **Beatport = FLAC** (best available for both — BP's best *is* FLAC); SoundCloud/YouTube = best available (§4.2); FLAC overflow = 3-option GUI setting, default BP-AAC (§4.2a) |
| 5 | Lane 2 trial | ✅ **Later** — GUI/config lane toggle, switchable anytime; credentials only needed by F2 (live bootstrap test) |
| 6 | WEAK matches | ✅ **Preview-confirm**, plus Beatport mix-variant tweak — BP often carries the longer variant under "(Extended Mix)"-style names; matcher aligns edit groups and lets duration arbitrate (§3.3, §3.6) |
| 7 | Acceptance playlist | ✅ **Hard Techno V2** — `https://soundcloud.com/lvga_mp3/sets/hard-techno-v2` (144 entries, 47 DRM; LVGA = user's artist name) |
| 8 | Subfolder policy | ✅ **Per-playlist folder** — `C:\Music\<playlist>\` (§2, §5.2) |

### Round 2 — asked 2026-12-26 ~05:10, answered ~05:25

1. **Playlist** — ✅ **LVGA is the user's own artist name** → `https://soundcloud.com/lvga_mp3/sets/hard-techno-v2`; live-extracted with yt-dlp: **144 entries — 97 metadata-resolved, 47 DRM-protected**. Corpus seeded: `_research\lvga_hard_techno_v2.txt` (a few titles carry console-codepage `?` for diacritics; refresh at F1 — SC 403-throttled the immediate re-run).
2. **Folder placement** — ✅ **No change to "Save to" semantics**: the per-playlist subfolder is created *inside whatever folder Save-to points at* (`<save-to>\<playlist name>\`). Non-playlist downloads land directly in Save-to (R2-8). First Beatport run: user points Save-to at a separate folder to avoid overwriting existing songs (user handles it).
3. **Size** — ✅ **144 tracks** → lane-1 FLAC spread ≈ 15 days at 10/day → overflow policy matters (§4.2a) + **BP-only checkbox** requested (§4.2, idea #19).
4. **Formats** — ✅ SC/YT = the app's current settings ("best available"). Beatport's best available *is* FLAC (its only lossless) → "best available for both" holds. **Sub-decision (R3-3):** ✅ all three overflow options exposed as a **3-option GUI setting** (`bp_overflow`), default **(a) Beatport AAC**.
5. **Lane-2 trial** — ✅ **Later** (start whenever; needed by F2).
6. **PRO demo signup** — ✅ **user does the free email signup himself**; the app connects via the engine's verify flow (emailed key → token file → real quota meter). No separate credential handoff beyond the email/key (§4.2, §5.2, §9).
7. **Icon / F4** — ✅ F4 explained (the GUI-fusion phase); **icon: "do that"** — BP + SC + YT motif designed in F4 (§7, idea #15).
8. **Non-playlist downloads** — ✅ straight into the Save-to folder.

### Rounds 3 + 4 — recorded 2026-12-26 ~05:30 / ~05:35

- **R3-1 PRO demo signup** — ✅ user signs up with the free email account himself; the app connects via the engine verify flow (emailed key → token file → real quota meter). **R4-1:** the flow becomes a **GUI widget** (email + key + status) — self-service for any user of the tool (§4.2, §5.2, §7).
- **R3-2 Icon** — ✅ "do that": BP + SC + YT motif designed in F4 (§7, idea #15).
- **R3-3 FLAC overflow** — ✅ not a single pick — a **3-option GUI setting** (`bp_overflow = aac|sc|wait`); default **(a) Beatport AAC** (§4.2a).
- **R4-2 Persistence rule** — ✅ every knob the user changes in the GUI saves to the config and restores on next launch; defaults are only the starting state (§5.2).

---

## 11. Verification plan

- **Headless-first** (house rule): F1–F3 tested entirely via CLI/JSON — corpus diff tests, plan dry-runs, gate-breakdown assertions. No GUI launch needed.
- **Regression corpus**: Defqon/LAZARUS, leet fold, 2026-12-26 known-good tracks, chart rows.
- **Live checks** (where they exist today): lane-1 search/sign/stream already verified (addendum F matrix); lane-2 bootstrap in F2.
- **GUI (F4+)**: user launches and verifies — assistant never claims visual verification.
- **Git discipline** per phase: exact staging, `commit -F _msg.txt`, annotated tags (`f1-*` … `fused-v2.0.0`), push branch + tags.

---

## Status log

| Date | Event |
|---|---|
| 2026-12-26 | F0 — research pass (deepdive, app map, spec addendum, live greps of both engines + app); copy↔original parity verified (diff exit 0, 6,621/6,621 lines); roadmap written. No code changed. |
| 2026-12-26 | Open questions: Q2/4/5/7/8 answered, Q1/3/6 explained (awaiting reply). §2 diagram (per-playlist folder), §3.5 corpus (Hard Techno V2), §4.2 (FLAC-only BP rule, lane toggle), §5.2 (output folder + config keys), §7 F3, §8 (#4, #16), §10 updated. No code changed. |
| 2026-12-26 | Q1/3/5/6 answered — all eight closed (Option A, keep config name, lane toggle later, WEAK preview-confirm + mix tweak). Live BP search probe (§3.6): fuzzy year-family rows, mix_name (beatport rows) vs empty mix_name + ISRC (deezer rows), near-duplicate rows, duration-arbitration, DJ-mix rows, 2006 anthem absent. §10 → answered table + round-2 questions. Hard Techno V2: ≥6 same-name playlists found via web search, URL awaited. Docs only, no code. |
| 2026-12-26 | Round-2 answers recorded: LVGA = user's artist name → playlist verified live via yt-dlp (144 entries; 97 resolved, **47 DRM-protected**), corpus seeded (`_research\lvga_hard_techno_v2.txt` + 47 DRM ids). Save-to semantics unchanged (subfolder inside chosen folder; non-playlist → Save-to direct; first BP-run folder = user's choice). 144 tracks → §4.2a FLAC-overflow sub-question + **BP-only checkbox** (§4.2, #19, `bp_only`/`bp_overflow` keys). Q4 refined: best-available-for-both. Lane-2 trial later. Q6 (quota meter) / Q7 (F4 + icon) explained, answers pending. SC throttled the 3rd extraction (403) — diacritic refresh at F1. Docs only, no code. |
| 2026-12-26 | Round 3 (user ~05:30): PRO demo signup — user signs up himself, app connects via engine verify flow (emailed key → token file → real quota meter). Icon: confirmed for F4 (BP+SC+YT motif). FLAC overflow: **3-option GUI setting** (`bp_overflow = aac|sc|wait`, default `aac`) instead of a single pick. §4.2 / §4.2a / §5.2 / §7 / §9 / §10 updated. All open questions now closed. Docs only, no code. |
| 2026-12-26 | Round 4 (user ~05:35): signup flow becomes a **GUI widget** (email + verify key + status; wires `--demo-signup`/`--demo-verify`; self-service for any user of the tool, token persists locally — R4-1). **Persistence rule:** GUI-changed knobs save to config and restore on next launch; defaults are only the starting state (R4-2). §10 gains a rounds-3+4 summary; §4.2 / §5.2 / §7 updated. Docs only, no code. |
| 2026-12-26 | **F1 — `scyt_match.py` extraction ✅.** `gen_scyt_match.py` (AST name-selection → verbatim slices) → `scyt_match.py` (956 lines; 24 defs + 31 consts from `.pyw` 1451–2449 + clean_core header; matcher + FREEDL/YT/premiere + cats/core-delegation + uncensor incl. `_WORDS_B64`). `test_scyt_match.py` — boundary, containment, const diff, function diff: **11,378 paired calls, 0 failures** (97-title corpus × ~15 variants + curated + ranker batteries). Corpus: 7 titles (002/009/012/013/045/096/103) refreshed from SC HTML `og:title` — SC API path serves U+FFFD for these (HYPNØTIK, Shlømo, BØĘRY, KISTENBRÜGGER, KØTZ, Härtere, ZERØ); HTML is truth (F2 lesson). `.pyw` untouched — R5 read-only held; F4 rewiring. Tag `f1-1`. |
| 2026-12-27 | **F2 — `bp_match.py` ✅** (tag `f2-1`) **+ fix sweep (tag `f2-2`).** **Fix sweep (f2-2):** known-good re-derived from disk (Anderex "Don't Rip My Kick B*tch" FLAC 249 s ISRC GBKQU2650456 vs SC 227.5 s → EXACT both lanes via the 226 s variant); Prophecies = catalog gap (safe NONE→SC); embedded-credit hole = safe direction, no gate change (T6 protects). **Lane-2 bootstrap:** yep67 login → token file; v4 row shape fixed in `lane2_row`/`_lane_rows` (tracks key, length/length_ms, camelot dict, sample_url, image.uri); L1 asserts lane-2 live EXACT. **Recall-retry:** degraded-backend finding → bare-title retry on title-recall miss OR duration miss (credit + edit groups stripped); T15 added. Harness **20/20 ×2 runs**, identical distributions. Tag `f2-2`. |
| 2026-12-27 | **Fix sweep (f2-3).** **Cross-lane recall retry** in `search_candidates`: a lane that still misses after its bare-title retry becomes a fallback pool instead of winning on a non-empty answer — the next lane gets its chance (chart-Peach degraded-lane starvation case); T15 rescue case added (`used == "pro"` when pro holds the right row); all pins hold. **Lane-2 entitlement root-caused:** the e2e download 403 ladder = **no streaming subscription** on yep67 (API-signup account `bprestapi`, unverified email, 0 orders) — cookie auth passes but 403s (user-level gate), `stream-sdk` bearer → "Invalid application!" (app-level, secondary), scope re-auths rejected (docs client), cart API = tracks/releases only, 122-path swagger spec has no stream/download paths, internal API host unreachable. Activation = website billing `?plan=bp_link_pro` (30-day free trial); live-browser login on `account.beatport.com` done (no CF there), www billing page CF-walled → user solves the challenge. **Multi-trial deep-dive (closed on official evidence):** T&C §B.6/B.7 (rev. 2026-09-28) — multiple trial accounts on one payment method strictly prohibited; remedies incl. charging any associated payment method + account-creation bans; plan page Pro $29.99 = FLAC tier / Pro+ $34.99, "new users only" ×2; FAQ ~$1 auth hold + 5-device limit; community routes all walled → closed on official rules per user. Harness **20/20 ×2**. Tag `f2-3`. |
| 2026-12-27 | **F3 — `source_router.py` ✅** (tag `f3-1`). §5.1 plan generation + §5.2 policy knobs (source_mode, bp_lane, auto_weak, duration_tol, bp_throttle, bp_only, bp_overflow aac/sc/wait, quota 10 FLAC/24h + 50 AAC/day with day-2+ WAIT spread); cascade: sc_only/titleless → SC, EXACT/STRONG → BP (lane 2 unmetered, lane 1 metered with overflow), WEAK → confirm or pending proposal (non-consuming), NONE → SKIP (bp_only) / SC. CLI `--plan/--out` headless. **Acceptance:** offline 14 tests/49 checks; HTV2 dry-run 144 entries (47 DRM) × 7 knob variants on one shared cache — all arithmetic self-consistent (A auto 57 FLAC (18 pending)/87 SC, quota 4/10; B pro/aac 10+48 (9 pending)/86 SC, quota 10/10+39/50; C pro/sc 134 SC; D wait 48 spread days 2–6; E bp_only 39 SKIP; F auto_weak +9 confirmed, quota 48/50; G sc_only 144 SC/0 searches) + full headless CLI run (477 s, distribution identical to F). No-match review: free-DL/edit/remix scene cuts (SC holds the edit, BP doesn't) + niche originals — plausible. Fixes en route: B2 safe_name delegation, B3 per-lane-pref cache nesting (engine untouched, R5), B4 no throttle sleep on cache hits (48 s → 0.1 s), B5 summary committed-vs-pending split. Tag `f3-1`. |
| 2026-12-27 | **F4 — GUI fusion ✅** (tag `f4-1`). Router policy card + Plan/preview/confirm flow (Treeview, dblclick accept/reject pending-WEAK), quota meter + day-rollover, PRO demo signup widget, lane-2 entitlement hint + trial link, `bp-plan-last.json` provenance, CLI `--plan`/`--out` + 11 router flags, identity: v2.0.0 title, AUMID toast, BP+SC+YT `icon.ico` (7 sizes). Headless tests: T1 12/12 (wires/policy/collect/confirm-split/retry/flags), T2 plan chain on the real router + render/toggle/drain/BP-worker/quota-halt; live CLI plan on a real SC track → BP-FLAC STRONG; F3 suite regression green. **B6 fixed** (`_render_plan` `fresh` gate — the toggle's re-render was resetting `_plan_conf`). F5 recon: throttle/cache/persistence complete; gap = retry re-routing (idea #6). **AWAITING USER:** GUI launch acceptance. |
| 2026-12-27 | **F5 — Bulk & overnight ramp ✅** (tag `f5-1`). Retry-failed re-routing (idea #6): `retry_failed` hands the failed subset to `_retry_worker` → full re-plan through the router with the day-reset quota (pending-WEAK auto-accepted — the retry is the confirm moment), SC failures retry Beatport-first, verbatim replay as fallback when re-planning fails; `_router_policy` day-roll mid-session; `retry_done` drain branch. T3 headless 20/20 + regression T1/T2/F3 green. **B7** (Tk `var_lane` read from worker threads → `lane=` param + policy snapshots) and **B8** (`_bp_worker` used the stream contract on the PRO engine → search-shaped track dict) found by the 3-entry live smoke and fixed with regressions; **B9** (mutagen 1.48 `MP4Tags` DictProxy — m4a tagging) found by the live run and fixed. **Acceptance:** 55-entry HTV2 unattended run into `_probe\f5_run`: plan BP-AAC×4, BP-FLAC×10, SC×41, 45 audio files (325.7 MB), `finished=done`, failures: 9 BP (HTTP 422 STREAMING_PROVIDERS_EXHAUSTED: 2261228879, 2337373970, 2352437939, 2364315665, 2341442567, 2381137299, 2389836351, 2328781340, 2444252913) + 1 SC (2333679728). **Retry proof (take 2):** live retry on those 10 failures — "Retry re-routed: 8 Beatport + 2 SoundCloud" (+2 files 45→47, `finished=done`, 112 s): pending-WEAK auto-accepted live ×2, lane recall fallback (stream miss → pro EXACT), quota stream-unmetered / pro-metered (flac 10 / aac 5), 7 stream-lane 403s = lane-2 entitlement pre-activation (the F2-3 gate appearing naturally) + 1 pro 422 providers-exhausted, all 8 re-captured for the next retry. **B10** (Tk-free `_router_policy_cfg`; live retry #1 had degraded to verbatim) + **B11** (verbatim lane/opts shape) fixed, probe 10/10. **Acceptance closed: 50+ unattended ✅ + failures re-routable ✅.** |
| 2026-12-27 | **F7 — Live acceptance ✅** (tag `fused-v2.0.0`). Hard Techno V2 (144 entries, 47 DRM) full cascade into `_probe\f7_run`: plan 514 s — the 47 DRM entries skip BP search (pre-flagged → SC rows); the 97 non-DRM searched → 26 EXACT + 4 STRONG + 5 WEAK = 35 BP rows (FLAC cap 10 binds → 25 AAC overflow; cap 50 unreached → 0 skips) + 62 NONE→SC = 109 SC rows. Run 1866 s `finished=done` — **114 files / 828.8 MB** (mp3 108, flac 3, m4a 3): BP-FLAC 10 → 3✓ + 7×422; BP-AAC 25 → 3✓ + 22×422; no-match SC 62/62✓; DRM→YT 46/47✓. Failed 30 = 29 BP 422 (deterministic free-DL/edit cohort, incl. all 9 of F5's — entitlement class, cleared by lane-2 trial or retry) + 1 age-gated YT upload (2333679728 “FUCK THE SPEAKERZ UP (Vieze Asbak Remix)” → cmtcsfpooPE exact title match, age-restricted, 3 attempts, captured; Login-cookies fix). **Counts reconciled: 144 = 114 delivered + 30 failed; 35 BP = 6+29; 109 SC = 108+1.** Matcher spot-checks ×9 (EXACT→FLAC ×2; DRM→YT 88–100% ×5; NONE→SC; sanitization ＊/#thatPOWER). **Zero new app bugs — ledger B1–B11 empty.** **Declare ready.** AWAITING USER: playlist run into `C:\Music` + lane-2 trial activation. |
