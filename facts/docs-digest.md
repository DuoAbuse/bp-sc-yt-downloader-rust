# docs-digest.md — reference docs digested for the Rust rewrite

Five docs in `reference\` (source-level copy of the Tkinter app: `.pyw` GUI, `source_router.py`, `bp_match.py`, `scyt_match.py`, both engines, tests). Digest only — nothing in `reference\` edited.

**Doc map (newest content first):**

| Doc | Dated | Snapshot |
|---|---|---|
| `audit-compare-strip.md` | 2026-12-30 | `.pyw` at 13,888 lines, v2.2.12–2.3.4 era; read-only audit of the compare strip |
| `ROADMAP.md` | 2026-12-28 | app v2.2.8 — current GUI roadmap + archived engine-era discoveries |
| `MISSION_WORKLOG.md` | 2026-12-27 | fused-app mission F3→F7, rounds 1–9, tags `f3-1`→`bp-v0.3.0` |
| `FUSED_APP_ROADMAP.md` | 2026-12-26/27 | fusion plan F0–F7; status log shows all phases done, tag `fused-v2.0.0` |
| `BEATPORT_GUI_ROADMAP.md` | 2026-12-26 | Beatport-only era, P0–P7; P3's CUT list later inverted by the fusion [FUSED §1.3] |

Citation keys: `[FUSED §n]`, `[WORKLOG Rn]`, `[RMAP §n]`, `[GUI §n]`, `[AUDIT §n]`.

---

## 1. Product — what the app does end-to-end

- **Input:** a SoundCloud playlist URL (or pasted track list / single URL). yt-dlp flat extraction yields entries `{url, title, duration}`; api-v2 metadata adds title+duration for DRM entries and author for credits [FUSED §2, WORKLOG R4].
- **Plan (two-step flow):** Plan button routes every checked playlist track-by-track through the lanes (BP-FLAC / BP-AAC / SC / SKIP) honoring quota, renders a reviewable table; double-click a WEAK row to accept/reject; writes `bp-plan-last.json`. **Download plan** executes: BP* rows → Beatport worker (quota-checked), SC rows → SoundCloud downloader, SKIP dropped. Since 2.2.7 one Download button does both jobs [RMAP "two-step flow", "Shipped 2.2.7"].
- **Beatport lane:** search → match gate → tier → chosen variant → signed whole-file download → tag + artwork. Lane 2 (`beatport_engine.py`, own streaming account, v4 API) or lane 1 (`pro_engine.py`, PRO demo site) [RMAP "Architecture map", FUSED §4.1].
- **SC lane + fallback:** SC rows via the existing yt-dlp pipeline; DRM / Go+ preview-only errors → `_yt_retry` (7 search variants, scoring, localized-title recheck, archive) — untouched by fusion [FUSED §2].
- **Tag + organize:** mutagen tags — title, artist, remixer, BPM, key (Camelot + OpenKey), ISRC, genre, label, release, date, track number + cover art; output `<save-to>\<playlist name>\` per-playlist subfolder (checkbox on the Save-to row) or flat; per-playlist `archive.txt` skip-on-seen; "clean free-dl" title engine for SC items (BP files come server-named/clean) [GUI P4, FUSED §5.2/§6, WORKLOG post-close tweak].
- **Quota:** lane 1 = 10 FLAC/24h + 50 AAC/day; meter label + local fallback counter + day-rollover; countdown timer to next local midnight; overflow opt-in = two checkboxes ("Beatport AAC 256", "SoundCloud"); nothing checked → rest skips and returns next window [FUSED §4.1–4.2a, WORKLOG R8–R9].
- **Bulk:** retry-failed re-routing across quota resets; search cache (session + persistent `bp-search-cache.json`, 7-day TTL, 2000-key cap, per-lane); 3-worker plan-time search fan-out behind one rate bucket [RMAP 2.2.8, WORKLOG R6].
- **Rekordbox:** `rekordbox_sync.py` copied but PARKED by user decision; round 8 added `prune_replaced()` for the redo-as-FLAC flow [GUI §0, WORKLOG R8].
- **Headless CLI:** `--plan ENTRIES.json --out PLAN.json` + router-flag mirrors; whole cascade without Tk (house rule: AI-testable without GUI launch) [FUSED §5.2, WORKLOG R5].
- **Identity:** "Beatport / SoundCloud / YouTube Downloader", v2.0.0, BP+SC+YT icon; later versioned `bp-v0.2.x` → `bp-v0.3.0` → 2.1.x–2.2.8+ [FUSED §7/§10, WORKLOG R9, RMAP header].

## 2. Architecture vision [FUSED_APP_ROADMAP.md]

### Cascade [FUSED §2]

```
SC playlist URL → yt-dlp flat entries
  → SOURCE ROUTER (per entry): BP search (lane 2 if token, else lane 1)
     → match gate → tier EXACT/STRONG/WEAK/NONE
     → policy (tier + quota + format) → per-entry decision
  → BEATPORT: sign-download → FLAC 44.1/16 → tag → art
  → SOUNDCLLOUD: existing yt-dlp pipeline → DRM/preview-only → YT fallback
  → <save-to>\<playlist name>\
```

Key properties: DRM→YT fallback not rewritten; BP-matched tracks never touch SC; everything before download is headless-testable (entries JSON in, plan JSON out) [FUSED §2].

### Lanes [FUSED §4.1]

| | Lane 1 — PRO demo | Lane 2 — own Beatport Streaming (v4) |
|---|---|---|
| Auth | none for search+sign-download (live-verified); signup widget → real quota meter | OAuth2 password grant / LINK token, 10-min expiry + rotation |
| Quality | FLAC 16/44.1 (`native-source`), AAC 128 fallback | FLAC 44.1/16 |
| Quota | 10 FLAC/24h + 50 AAC/day (unmetered while unauthenticated) | no documented cap |
| Gotcha | signup via beatport-downloader.com email → engine verifies key → token file | needs an **activated streaming subscription** (yep67 API account 403s until website checkout `?plan=bp_link_pro`; trial `bp_link_pro_plus_2` active in_trial until 2027-01-24 [RMAP archive]) |

Lane choice toggle `auto | pro | stream`; auto prefers lane 2 when a valid token exists [FUSED §4.2].

### Matcher (the risky part) [FUSED §3]

- **Philosophy: when in doubt → SC.** BP matching spends quota; SC is free [FUSED §3.1].
- **Gate order:** normalize/leet-fold SC title → split edit group (named-remix vs edit-only words) → artist token check (stopword-filtered) → search (per_page=25, cached per artist+title) → candidate filter (`_same_song`, remix-group gate) → duration ±10s (mix-aligned) → ISRC veto/boost, BPM cross-check [FUSED §3.3].
- **Tiers:** EXACT/STRONG → Beatport; WEAK → plan-preview confirm (knob `auto_weak`); NONE → SC [FUSED §3.4].
- **Live probe findings:** BP search fuzzy by design (year tokens must all verify); mix lives in `mix_name` (beatport rows) vs empty + ISRC (deezer rows); near-duplicate rows common → pick variant by duration vs SC entry, duration is the arbiter never the edit name; DJ mixes appear as track rows; anthem-type tracks legitimately absent → NONE→SC is correct [FUSED §3.6].
- **Regression corpus:** Defqon.1 Anthem 2006 vs LAZARUS Remix (93% text match, wrong recording), `L4ZARUS` leet fold, Anderex "Don't Rip My Kick B*tch" known-good (EXACT via duration arbitration), chart pseudo-entries, Hard Techno V2 (144 entries, 97 metadata-resolved, 47 DRM) [FUSED §3.5].

### Policy knobs + config [FUSED §4.2, §5.2]

`source_mode` (auto/bp_first/sc_only/bp_only), `bp_lane`, `auto_weak`, `duration_tol`, `bp_throttle`, `bp_only` (skip instead of SC fallback), `bp_overflow` (aac/sc/wait → later rev-4.1: two opt-in checkboxes, list-valued [WORKLOG R9]), `subfolder`, `bp_quota` local counter. Persistence rule R4-2: every GUI-changed knob saves to config and restores on launch. Format rule: BP = FLAC (its best), SC/YT = best available. Planner reports per-plan `N BP-FLAC, M SC, K SC→YT, J no-match` + daily spread suggestion [FUSED §4.2].

### Modules + plan table [FUSED §5.1–5.2]

- `scyt_match.py` — matching core extracted verbatim from `.pyw` (clean_core optional-import pattern; in-file defs stay as fallback), `bp_match.py` — search + gate → `{tier, reason, chosen_variant, gates}`, `source_router.py` — `plan(entries, policy)` → plan rows `{entry, source, format, tier, reason, quota_cost}`. GUI imports all three lazily; Tk is wiring only [FUSED §5.1].
- **Plan table = the safety valve against wrong-remix waste:** Treeview, one row per entry (track, BP match + tier, durations, source, format, quota cost, gate breakdown), row tags BP-FLAC/BP-AAC/SC/SKIP/WAIT + amber pending-WEAK, dblclick toggles accept/reject on pending rows [FUSED §5.2, §8 idea 1, WORKLOG R4].

## 3. GUI features [BEATPORT_GUI_ROADMAP.md]

- **Decision:** copy the SC/YT downloader, not from scratch — the skeleton is ~70% of any downloader GUI (window layout with measured min-width floor, config persistence, queue/worker/retry engine, log pane, folder handling, headless CLI, ffmpeg self-management); original stays frozen [GUI §0].
- **One GUI, two engines:** source switcher PRO-demo / own-account, one queue, tagging/verification/log shared [GUI §0, §2].
- **P3 GUI integration:** source switcher + login form + token state display; search panel (name/artist/Beatport URL); queue table with per-item progress + ETA; quota meter; quality selector; folder picker; format selection; log pane; headless CLI adaptation; original CUT list (yt-dlp wrappers, SC/YT extractors, clean engine, archives, rekordbox call sites) — CUT list later inverted by fusion [GUI P3, FUSED §1.3].
- **P4 tagging/verification:** mutagen tag set (above); folder/file templates; collision handling; resume-by-existence; ffprobe post-check per download; fake-lossless spectral-cutoff check (PRO "24-bit" claim vs 16-bit reality) [GUI P4].
- **P5 bulk:** v4 playlists/charts/labels/artists batch modes; PRO 1-click chart batches; overnight runs (worker caps, jitter, resume, proxy hook); rate-limit discovery ramp [GUI P5].
- **P6 rekordbox rewire** (parked until user says go): call sites re-added, `rekordbox_sync{auto_apply, parent_folder}` config, one-switch pattern [GUI P6].
- **P7 live acceptance:** user supplies a song name; lane 1 + lane 2 live; GUI launched by user (assistant never claims visual verification) [GUI P7].
- **House rules worth keeping:** engines are headless companion modules; verification table of 10 checks (auth-chain shapes, endpoint matrix, cap behavior, quality gating, rate thresholds) [GUI §2, §4].

## 4. Compare strip [audit-compare-strip.md]

**What it is:** SC-vs-BP comparison strip rendered under the plan table. Select a plan row → two cards side by side: LEFT = source upload (SOUNDCLOUD or YOUTUBE header, cover 72px, title/credit/author·year/duration, "Open on …" button), RIGHT = the Beatport candidate (cover, title+mix, artist, label·year·BPM, duration, "Open on Beatport"); MID panel = verdict (`tier · rank · duration gap`, tier-colored) + accepted/rejected state; signal chips (up to 8, reason segments split on `;`, rank/Δdur/preview filtered) with tooltips between them; rev opt-out button ("✓ clean"/"— as-is"). Modes: `bp` = two cards, `sc`/`yt` = one card, derived from accepted/conf/yt_row state [AUDIT §2, header].

**How it works:**

- **Render + heal (2.2.59):** `_render_plan_compare(idx)` wraps `_cmp_build` — pythonw has no console, so a Tk-callback throw would leave a half-built strip silently. On error: destroy children, log, one retry `after(250)` (no idx → re-reads stash); second failure packs a visible error label. 180ms after each select-render a verify pass checks structure via `_cmp_strip_ok` (counts header labels + Open buttons; floor 2+2 bp mode, 1+1 sc/yt mode); one heal per selection (`_cmp_healed`), never a loop [AUDIT §1, §3].
- **Covers:** cache keyed `("sc", id)` / `("bp", tid)`; sentinels `_CMP_INFLIGHT` / `_CMP_RETRY`; cold key spawns one daemon thread per key (no cap); landing swaps the "?" placeholder Label's pixels **in place** (no rebuild/blink, 2.2.60); retry budget 3×2500ms; 30s stale window respawns dead workers; `_cmp_preload` warms every plan row's keys after render through a pool of 8 workers + one queue; pixmaps memoized in `_cmp_cover_mem` and reused on re-click (2.2.63) [AUDIT §5].
- **Layout:** `_size_cmp` ticks (idle, 120, 400, 1500ms — never cancelled, idempotent) + blocking geometry pass (`update_idletasks` around sizing, 2.2.68); `_relayout` re-wraps chips into rows within the mid-panel width budget on every `<Configure>`, with a dead-widget guard (2.2.48/2.2.49) [AUDIT §4].
- **State machine:** `_plan_cmp_idx` — None → hint strip (fresh payload / clear / empty selection); idx persists across same-doc re-renders (toggles) so the comparison survives table re-selection; call sites: render tail 8331 (no idx), `<<TreeviewSelect>>` 9487, exception retry 9858, heal 9905 [AUDIT §6].
- **Audit verdict:** no unbounded child accumulation; all traced races converge. Real (small) issues: `_cmp_cover_mem` never cleared (session growth, ~16MB worst case at 400 rows) [F6]; dead-worker "?" ghost persists until rebuild [F5]; `_cmp_mode` staleness window before the floor is set [F4]; stale out-of-range idx falls back to hint silently [F1]; double-failure verify/retry interleave double-builds [F3]; one stale comment [F7] [AUDIT §8].
- Bonus audit target: `_ov_steps`/`_ov_hint_text` — the overflow opt-in row's helpers; 2.2.52 makes the "sc" step ride the source-pair radios [AUDIT §7].

## 5. Recent history by theme [MISSION_WORKLOG.md]

Mission rules: loop phase → acceptance → fix-sweep → log; every bug gets a ledger row (symptom/root-cause/fix/verification); user gates logged `AWAITING USER`; the assistant never claims visual verification [WORKLOG "Mission rules"].

- **F3 — source router (rounds 1–3):** `plan_rows` + policy knobs + headless CLI; HTV2 144-entry dry-run matrix ×7 knob variants (auto/pro+overflow/pro+sc/wait/bp_only/auto_weak/sc_only) all arithmetically self-consistent; no-match cohort = free-DL/edit/remix scene cuts (SC holds the edit, BP doesn't) — exactly the cascade's purpose [WORKLOG R1–R3, bugs B1–B5].
- **F4 — GUI fusion (rounds 4–5):** router policy card, Plan/preview/confirm Treeview (dblclick WEAK), quota meter, PRO signup widget, lane-2 entitlement hint + trial link, `bp-plan-last.json` provenance, CLI passthrough, v2.0.0 identity + icon; headless T1/T2; one bug (B6, render re-init clobbering confirm toggles) [WORKLOG R4–R5].
- **F5 — bulk ramp (round 6):** retry-failed **re-routing** — failed subset re-planned through the router with day-reset quota, pending-WEAK auto-accepted ("the retry IS the confirm moment"), verbatim replay only as fallback; day-roll mid-session; 55-track unattended live run (45 files) + live retry proof (10 failures → 8 BP + 2 SC) [WORKLOG R6].
- **F7 — live acceptance (round 7):** HTV2 144 entries → plan 514s (47 DRM pre-flagged skip BP search; 26 EXACT + 4 STRONG + 5 WEAK = 35 BP rows; 62 NONE→SC) → run 1866s → **114 files / 828.8 MB**; 30 failed = 29× BP HTTP 422 `STREAMING_PROVIDERS_EXHAUSTED` (deterministic free-DL/edit cohort, entitlement class) + 1 age-gated YT upload (captured with cookies hint; user-side fix); DRM→YT 46/47; counts reconciled; tag `fused-v2.0.0`, ledger B1–B11 empty [WORKLOG R7].
- **FLAC-only stack (round 8):** rev-3 card (two source radios fold the old mode set; strict engine pins the FLAC chain; redo-as-FLAC flow — scan existing files, force re-download, old file → `_replaced\`, rekordbox prune); quota countdown timer; probes 38/38 [WORKLOG R8].
- **Overflow opt-ins (round 9):** rev-4.1 — four exclusive presets become **two independent checkboxes** (Beatport AAC 256, SoundCloud); legacy string migration; WAIT never emitted; plan rebuilds every run so skipped rows re-route with fresh quota; probes 57/57; tag `bp-v0.3.0`. Lesson: probes were clobbering the real config — all probes sandbox `CONFIG_FILE` [WORKLOG R9].
- **Bug-ledger themes (B1–B11):** Tk vars read from worker threads (`main thread is not in main loop` — B7/B10/B11, fix: policy snapshots from cfg); engine contract mismatches surfaced only by live runs (B8 stream-vs-pro signatures, B9 mutagen 1.48 `MP4Tags` DictProxy); lane-blind search cache + throttle-on-cache-hit (B3/B4); safe_name divergence (B2); render idempotence (B6); URL-shape join (B1). Pattern: **faked clients in headless tests hid real engine/threading bugs until live smoke.**
- **Post-2.2.8 GUI arc** (from RMAP "Shipped" + AUDIT version refs): 2.1.0–2.2.5 signup/Turnstile/in-app WebView2 signup window (own process, `signup_host.py`), cookie pick, redo-aware skips at every layer (2.2.6), single Download button + card rename (2.2.7), persistent cache + fan-out (2.2.8); then 2.2.12–2.3.4 era: compare strip, chip wrap, selection overlay, opt-in revamps [RMAP, AUDIT headers].

## 6. Open roadmap items — rewrite candidate list

**User-gated / verification pending:**

- F4 GUI launch acceptance + F7 playlist run into `C:\Music` + lane-2 trial activation [WORKLOG R7].
- GUI signup re-test (register 429 = server-side rate limit; wait, press Retry) [RMAP Open items].
- Redo verification on a copied playlist folder; quota meter verification; WEAK double-click confirm verification [RMAP Open items].
- Live FLAC-only upgrade run (SC-MP3 folder → FLAC with redo on) + quota timer observed live [WORKLOG R8]; overflow-checkbox GUI render + AAC-opt-in run [WORKLOG R9].

**Feature candidates (not built or explicitly parked):**

1. **Library dedup** — reuse `_disk_match` to skip entries already on disk (playlist folder first, then `C:\Music`) [FUSED §8 idea 4].
2. **BPM cross-check** when the SC playlist description exposes BPM [FUSED §8 idea 10].
3. **Spectral fake-lossless spot check** on PRO "24-bit"-claimed files [FUSED §8 idea 11, GUI P4].
4. **Future BP acquisition lanes** behind the router's lane interface: trial stacking, dj-pool packs, StreamToFlac, soulseek [FUSED §4.3, §8 idea 18].
5. **Rekordbox rewire (P6)** — parked by user decision; re-add call sites + `auto_apply`/`parent_folder` config (round 8's `prune_replaced` already landed) [GUI P6, WORKLOG R8].
6. **P5 bulk leftovers** — v4 playlist/chart/label/artist batch modes, PRO chart batches, overnight worker caps/jitter/proxy hook, rate-limit ramp discovery [GUI P5].
7. **Match "why" depth** — chips shipped in the compare strip, but the full gate-by-gate breakdown tooltip per candidate was an idea, chips show ≤8 reason segments [FUSED §8 idea 8, AUDIT §2].
8. **Engine-era housekeeping** — rekordbox re-link after token rotation, token watch, pick keeper of the duplicate `C:\Music` FLAC, remux tidy of the 256k test file [RMAP archive "Next phase"].
9. **Compare-strip fixes (rewrite targets)** — clear `_cmp_cover_mem` per plan change [AUDIT F6], dead-worker ghost cleanup [F5], silent stale-idx fallback [F1] [AUDIT §8].
10. **Credential policy** — decided, document and keep: save session (Bearer + cookie + license + email), never the password [RMAP Open items].

**Already shipped (don't rebuild):** plan-preview gate + WEAK confirm, duration arbitration, remix-group gate, retry re-routing, provenance, ISRC veto/boost, search cache (persistent + fan-out), headless CLI, signup widget/WebView2 window, bp_only, subfolder policy, overflow opt-ins, redo-as-FLAC, quota meter + timer [FUSED §8 vs WORKLOG R5–R9 + RMAP Shipped].

---

*Digest method: full reads of all five docs (398 + 235 + 224 + 181 + 580 lines). Truncated tool lines re-read where needed. No edits to `reference\`.*