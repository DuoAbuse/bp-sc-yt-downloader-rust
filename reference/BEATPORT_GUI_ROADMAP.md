# Beatport Downloader GUI — Project Roadmap

*Started: 2026-12-26 · Status: P0 done, P1/P2 intel mining in parallel*
*Parent research: `..\beatport-downloader-deepdive.md` (568 lines, §0–18)*

---

## 0. The decision

**Build a GUI — by COPYING the SoundCloud/YouTube Downloader, not from scratch.**

Why copy:

- The original is a proven skeleton: window layout with measured min-width floor, config persistence, queue/worker/retry engine, log pane, folder handling, headless CLI mode, ffmpeg self-management — debugged across 20+ versions (v1.19.x series). That's ~70 % of any downloader GUI.
- From scratch = rebuilding all of that for zero gain. The Beatport-specific work (the API engines) is new either way.
- Isolation is clean: new folder, new filenames, new config, new log. **The original is never touched.**

Why both lanes live in ONE GUI:

- Lane 1 (**PRO free demo**, beatport-downloader.com — €0, email-only, 10 lossless + 50 AAC per 24 h, ongoing forever) and Lane 2 (**own Beatport Streaming account** — 30-day Professional trial, €0 + card, the "download everything" lane via Beatport's own v4 API → FLAC 44.1/16) share everything except the fetch backend: search UI, queue, tagging, verification, log. One source switcher, one queue, two engines.

Isolation rules:

- Original folder, its history, and the `DuoAbuse/soundcloud-youtube-downloader` remote stay untouched. The copy rides in the same workspace repo (repo root = workspace) under `Beatport Downloader/`.
- `rekordbox_sync.py` is copied but **PARKED** (user decision 2026-12-26: "don't touch the rekordbox library yet") — call sites get cut in P3, rewired in P6.
- Copy source = current **working-tree** state of the original (it carries the 2026-12-26 same-song-gate fixes that are still uncommitted upstream).

---

## 1. File layout (new project)

```
Beatport Downloader\
  beatport-downloader.pyw        GUI — copied skeleton, adapted        (P0 ✓)
  rekordbox_sync.py              copied, PARKED                        (P0 ✓)
  icon.ico                       copied (new icon later)                (P0 ✓)
  BEATPORT_GUI_ROADMAP.md        this file                              (P0 ✓)
  HANDOFF.md                     adapted handoff for the copy           (P3)
  beatport_engine.py             Lane 2: Beatport v4 API client         (P1)
  pro_engine.py                  Lane 1: PRO web-app API client         (P2)
  beatport-gui-config.json       fresh config (git-ignored)             (P3)
  beatport-download-log.txt      fresh log (git-ignored)                (P3)
```

Supporting research (workspace, git-ignored `_` prefixes):

- `_research\PRO_API_SPEC.md` — Lane 1 integration spec (agent mining `..\_probe\pro-index.js`, 1.97 MB bundle)
- `_research\SCYT_APP_MAP.md` — structural map of the copied app + cut/keep/replace plan
- `_probe\pro-index.js`, `_probe\pro-billing-plans.json`, `_probe\beatport-tos.txt`

---

## 2. Architecture

| Piece | Responsibility |
|---|---|
| `beatport-downloader.pyw` | GUI + headless CLI. Imports the engines; source switcher PRO-demo / own-account; queue table; quota meter; log pane. Headless mode kept: `--lane`, `--url`/`--search`, `--format`, `--folder`, `--quality` |
| `beatport_engine.py` | Lane 2. Runtime client-ID scrape → OAuth port of beatportdl's auth.go → token cache + refresh (10-min expiry) → search → `/download/?quality=` → Bearer CDN fetch → `/stream/` HLS fallback via ffmpeg → retries/backoff/jitter, 2-worker default |
| `pro_engine.py` | Lane 1. Demo signup `{email}` → session → search → `/api/queue/add` → progress events → file fetch → quota meter → daily-cap downgrade handling (per `PRO_API_SPEC.md`) |
| Shared | stdlib-urllib HTTP helper, mutagen tagging (1.48.1 installed), ffprobe verification hook |

Design rule: **engines are companion modules** (the folder already proves companion imports work via rekordbox_sync.py) so they are testable **headless, without tkinter** — house rule: verify headless until it works or is impossible; the GUI Test button is the user's convenience, never the assistant's check.

### Lane 2 endpoint cheat-sheet (from deep-dive §4/§17.1, live-verified)

```
client-ID scrape: GET https://api.beatport.com/v4/docs/
                  → /static/btprt/<hash>.js → regex API_CLIENT_ID:\s*['"]([^'"]+)['"]
                  (hardcoded ryZ8… is STALE; scrape at runtime, hash changes per deploy)
POST https://api.beatport.com/v4/auth/login/   {username, password}      → sessionid cookie
GET  …/v4/auth/o/authorize/?client_id=…&response_type=code               → 302 Location ?code=…
POST …/v4/auth/o/token/   grant_type=authorization_code|password|refresh_token
                                                                    → access + refresh (10-min expiry)
GET /v4/catalog/tracks/{id}/                       → metadata (bpm, key, isrc, genre, artists…)
GET /v4/catalog/tracks/{id}/download/?quality=…   → {location, stream_quality}  (CDN URL, token-gated)
GET /v4/catalog/tracks/{id}/stream/               → {stream_url, sample_start_ms, sample_end_ms}  (HLS fallback)
quality ladder: medium-hls 128 AAC · medium 128 AAC · high 256 AAC · lossless FLAC 44.1/16 (Professional)
search / playlists / charts / labels / artists: paginated v4 endpoints — full docs: gist.github.com/kemo/506ca56e35b9506ee5233bc4d773c1c8
politeness: ~500 ms between requests, expect 429s, 2–4 workers default
```

### Lane 1 endpoint cheat-sheet (deep-dive §18; full spec pending from agent)

```
POST /api/checkout/demo        {email}  → demo session (no card)
GET  /api/billing/plans        → public; demo = 50/day + 10 FLAC/WAV lossless/day, 1 device
POST /api/queue/add            {track_id, title, artist, label, format:"FLAC", quality:"24-bit"}
GET  /api/tracks/{id}/preview  → in-app player preview (separate subsystem, NOT the download path)
events: bp_quota_update · bp_quality_change · bp_bonus_downloads_granted · bp_quota_exceeded
client state: localStorage 10_flac_used / 10_flac_remaining; "_isDailyCapErr" matcher
downgrade: "[Downloader] Daily FLAC quota reached; auto-downgrading to MP3_192" (HQ → MP3_320)
demo track id 18920114 · resolver backend: Qobuz→TIDAL→Deezer→Amazon→Spotify(meta)→Beatport(exclusives)
OPEN: auth mechanism, search endpoint, queue transport, file-delivery mechanism → PRO_API_SPEC.md
```

---

## 3. Phases

### P0 — Scaffold ✅ (2026-12-26)
- [x] Folder copy: app → `beatport-downloader.pyw`, `rekordbox_sync.py`, `icon.ico`
- [x] Roadmap + `.gitignore` additions (beatport config/log) + first commit (`bp-v0.1.0`)
- [x] Intel agents launched: PRO API spec + app structural map

### P1 — Lane 2 engine: `beatport_engine.py`
- [ ] Runtime client-ID scrape (regex above; verify against live `/v4/docs/`)
- [ ] OAuth chain port: login → authorize → token; token cache file + refresh-on-expiry + re-login on invalidation
- [ ] Search + track metadata (v4 catalog endpoints per kemo gist)
- [ ] `/download/?quality=lossless|high|medium` → Bearer fetch → file on disk
- [ ] `/stream/` HLS fallback (master playlist → best rendition → ffmpeg pipe → .m4a)
- [ ] Retries (403/429/5xx) with backoff + jitter; default 2 workers
- [ ] **Headless tests:** dummy-cred probes (exact 403/400 error shapes = proof the chain is reachable), live client-ID scrape, endpoint 401-vs-404 matrix; real-account login deferred to P7 (needs the user's trial)

### P2 — Lane 1 engine: `pro_engine.py` (built from `PRO_API_SPEC.md`)
- [ ] Demo signup `{email}` → session; account state; quota read
- [ ] Search (catalog, by name/artist/URL)
- [ ] Queue add (FLAC 24-bit / AAC) + progress transport (SSE/poll per spec) + completion
- [ ] File fetch (mechanism per spec — the critical unknown)
- [ ] Quota meter data (10 FLAC / 50 AAC per 24 h) + cap-downgrade handling
- [ ] **Headless tests:** unauthenticated probe matrix now; demo account + one real download + ffprobe in the test phase (email-only signup, no card — assistant can do this with a temp address)

### P3 — GUI integration
- [ ] Source switcher: PRO demo / own account (+ login form, token state display)
- [ ] Search panel (name / artist / Beatport URL), queue table with per-item progress + ETA
- [ ] Quota meter (lane 1) · quality selector (lane 2) · folder picker · format selection
- [ ] Log pane; headless CLI mode adaptation; measured min-width re-check (button row changes)
- [ ] CUT from the skeleton: yt-dlp wrappers, SoundCloud/YouTube extractors, title-cleaning engine (9 clean_cats + review window), archives/skip_seen, **rekordbox_sync call sites (parked)** — per `SCYT_APP_MAP.md`
- [ ] `HANDOFF.md` adapted for the copy

### P4 — Tagging + organisation + verification
- [ ] mutagen tags: title, artist, remixer, BPM, key (Camelot + OpenKey), ISRC, genre, label, release, date, track number + cover art
- [ ] Folder/file templates; collision handling; resume-by-existence
- [ ] ffprobe post-check per download: format, sample rate, bit depth → reported in the log
- [ ] Fake-lossless sanity: spectral-cutoff note/tooling (PRO's "24-bit" claim vs 16-bit reality — verify per delivery)

### P5 — Bulk + politeness
- [ ] Batch modes: v4 playlists/charts/labels/artists (lane 2) · PRO 1-click chart batches (lane 1)
- [ ] Overnight bulk runs: worker caps, jitter, resume; proxy hook
- [ ] Rate-limit discovery ramp (record first 403/429 thresholds — deep-dive §11 checklist)

### P6 — Rekordbox sync rewire (PARKED until user says go)
- [ ] Re-add call sites from the map; `rekordbox_sync{auto_apply, parent_folder}` config; one-switch pattern

### P7 — Live acceptance (user supplies a song name)
- [ ] Lane 1: demo account → search → queue → file → ffprobe evidence
- [ ] Lane 2: trial account → OAuth → lossless → ffprobe + tag check
- [ ] GUI launched by the user (golden rule: assistant never claims visual verification)

---

## 4. Verification plan (headless-first, per house rules)

| # | Check | Method | Phase |
|---|---|---|---|
| 1 | Auth chain reachable | dummy creds → expect `403 "Incorrect username or password."` / `400 invalid_grant` (exact shapes) | P1 |
| 2 | Client-ID scrape live | `/v4/docs/` → static JS → new ID extracted | P1 |
| 3 | Endpoint matrix | 401 vs 404 on tracks/stream/download/audio-files/my-downloads + bogus control | P1 |
| 4 | OAuth with real account | user's trial → token → metadata sanity | P7 |
| 5 | Lossless bytes | `/download/?quality=lossless` → ffprobe (FLAC, 44.1 kHz, bit depth) | P7 |
| 6 | PRO demo delivery | temp-email demo signup → queue → fetch → ffprobe (24-bit claim vs actual) | P2 test phase |
| 7 | Cap behavior | 11th FLAC request → downgrade event observed | P2 test phase |
| 8 | Quality gating | same request, lower-tier account → 403/downgrade (when possible) | P5/P7 |
| 9 | GUI smoke | `py_compile` + headless CLI run of the copied app + user launches GUI | P3 |
| 10 | Rate thresholds | ramp workers until first 403/429 | P5 |

## 5. Risks

| Risk | Level | Mitigation |
|---|---|---|
| Account flagging during bulk rip | Med-High | 2–4 workers, jitter, overnight runs, resume, single account per lane |
| API drift (403/404 waves, client-ID rotation) | Med | runtime client-ID scrape; kemo gist + beatportdl issues as drift watch |
| PRO free tier shrinks/vanishes | Med | Lane 2 is the durable lane; PRO is the ongoing workhorse — keep both |
| PRO "24-bit" is upscaled or Qobuz-lane | Known | ffprobe + spectral check on every delivery; log the truth per file |
| PRO file-delivery mechanism unknown | Open | agent spec (P2 input) — the one true unknown in lane 1 |
| Trial auto-renews | Low | cancel day 28 (period runs to end regardless — official article) |
| Offline locker deleted on cancel | Known | files on disk are yours; never rely on the locker |
| Copy drifts from original | Low | copy is frozen at P0 state; original continues independently |

## 6. Status log

- **2026-12-26** — P0 done. Decision: copy, not scratch. Folder copied (working-tree state incl. same-song-gate fixes). Roadmap written. `.gitignore` extended. Commit `bp-v0.1.0`. Two intel agents running: `PRO_API_SPEC.md` (lane 1) + `SCYT_APP_MAP.md` (copy plan). Next: merge specs → P1/P2 engines → headless tests → declare ready for the song-name acceptance test.